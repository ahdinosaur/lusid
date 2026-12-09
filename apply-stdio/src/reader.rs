//! The consumer's reader of the stream: one line in, one event out. It
//! holds a stream to three rules: it opens with the version this crate
//! knows, its lines carry their numbers in order with none missing, and it
//! ends with the final event.
//!
//! Every consumer in `lusid` reads through [`StreamReader`]: the TUI, the
//! plain log, the pass-through of `--json`, and the reader of a run an MCP
//! tool starts.
//!
//! A reader may start at a point: a sequence number, for one that has the
//! lines before it ([`StreamReader::from_point`]). It is still given the
//! version first.

use serde::Deserialize;
use thiserror::Error;

use crate::{AppUpdate, RunEnding, STREAM_VERSION, Sequenced};

/// How much of a first line that is no version a [`StreamError::NoVersion`]
/// quotes. A line can hold a whole plan tree.
const QUOTED_LINE_MAX: usize = 80;

/// Why a stream was refused.
#[derive(Debug, Error)]
pub enum StreamError {
    /// The stream opens with a version this reader does not know: its
    /// writer and this reader are of two builds. Read it with the `lusid`
    /// that embeds the worker that wrote it.
    #[error("the worker's stream is version {read}, and this lusid reads version {known}")]
    UnknownVersion { read: u32, known: u32 },

    /// The stream's first line is not a version. `first` is the start of
    /// that line, with anything that is not printable escaped.
    #[error(
        "the worker's stream does not open with a version, and this lusid reads version {known}: \
         its first line starts {first}"
    )]
    NoVersion { known: u32, first: String },

    /// A line is not an event of this version: a line after the version,
    /// or a first line that holds the known version in an envelope that
    /// does not read.
    #[error("a line of the worker's stream is no event: {0}")]
    NotAnEvent(#[source] serde_json::Error),

    /// A line does not carry the number that comes next: one is missing
    /// before it, or it is a line the reader has had. `expected` is the
    /// number that comes next, and `read` the one the line carries.
    #[error(
        "a line of the worker's stream is out of sequence: it carries the number {read}, where \
         the number {expected} comes next"
    )]
    OutOfSequence { expected: u64, read: u64 },

    /// The stream ended before its final event: the worker could not write
    /// one, as when it panics or is killed. An empty stream is one of these.
    #[error("the worker's stream ended with no final event")]
    NoFinalEvent,
}

/// The first line of a stream, read for its version alone, so that a
/// version this reader does not know is named even where the rest of its
/// line has changed shape.
#[derive(Deserialize)]
struct Opening {
    event: OpeningEvent,
}

#[derive(Deserialize)]
enum OpeningEvent {
    StreamVersion { version: u32 },
}

/// Reads one run's stream, a line at a time, in order.
///
/// It holds the lines to their sequence numbers: each carries the number
/// after the one before it, so a reader that has read to a line has every
/// line up to it, and none twice. A reader [of a part](Self::of_a_part)
/// holds them only to rise.
#[derive(Debug)]
pub struct StreamReader {
    opened: bool,

    /// Whether the stream is a part of a record: lines may be missing
    /// between two of its lines.
    part: bool,

    /// The number the line after the version carries: 1 for a stream read
    /// from its start.
    after_the_version: u64,

    /// The number the next line carries.
    next: u64,

    /// How the run ended, once the final event was read.
    ending: Option<RunEnding>,
}

impl Default for StreamReader {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamReader {
    /// A reader for one stream, before its first line.
    pub fn new() -> Self {
        Self::from_point(0)
    }

    /// A reader for one stream from the line that carries the number
    /// `point` on, for a consumer that has the lines before it.
    ///
    /// Such a stream still opens with the version, which is line 0: the
    /// line a reader checks before it reads any other. The line at `point`
    /// follows it, and every line after that. So a stream from the point 0
    /// or 1 is the stream from its start.
    pub fn from_point(point: u64) -> Self {
        Self {
            opened: false,
            part: false,
            after_the_version: point.max(1),
            next: 0,
            ending: None,
        }
    }

    /// A reader for a part of a record, as a worker writes one that reads
    /// a record within a bound: the version, line 0, and then some of the
    /// record's lines in their order, with lines left out between them. So
    /// a line carries a higher number than the one before it, and the
    /// reader cannot say that it has every line: what reads the part says
    /// which lines it was given.
    pub fn of_a_part() -> Self {
        Self {
            part: true,
            ..Self::from_point(0)
        }
    }

    /// Read `line`, with or without its newline. Returns the event it
    /// holds, the version event included, or `None` for a blank line, which
    /// is skipped wherever it falls.
    ///
    /// The first line that is not blank must be the version this crate
    /// writes, [`STREAM_VERSION`]. A caller stops at a refusal: the reader
    /// does not hold it, and would read the next line as it comes.
    pub fn read(&mut self, line: &[u8]) -> Result<Option<Sequenced>, StreamError> {
        if line.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        if !self.opened {
            let Ok(Opening {
                event: OpeningEvent::StreamVersion { version },
            }) = serde_json::from_slice(line)
            else {
                return Err(StreamError::NoVersion {
                    known: STREAM_VERSION,
                    first: quoted(line),
                });
            };
            if version != STREAM_VERSION {
                return Err(StreamError::UnknownVersion {
                    read: version,
                    known: STREAM_VERSION,
                });
            }
        }
        let sequenced: Sequenced = serde_json::from_slice(line).map_err(StreamError::NotAnEvent)?;
        let in_sequence = if self.part && self.opened {
            sequenced.seq >= self.next
        } else {
            sequenced.seq == self.next
        };
        if !in_sequence {
            return Err(StreamError::OutOfSequence {
                expected: self.next,
                read: sequenced.seq,
            });
        }
        self.next = if self.opened {
            sequenced.seq + 1
        } else {
            self.after_the_version
        };
        self.opened = true;
        if let AppUpdate::RunEnded(ending) = &sequenced.event {
            self.ending = Some(ending.clone());
        }
        Ok(Some(sequenced))
    }

    /// How the run ended, once the final event was read, and `None` until
    /// then.
    pub fn ending(&self) -> Option<&RunEnding> {
        self.ending.as_ref()
    }

    /// Call once the stream has ended: `Ok` when the final event was read,
    /// and else the refusal. A stream that ended without one is a failed
    /// run, whatever its worker's exit status says.
    pub fn end(&self) -> Result<(), StreamError> {
        match self.ending {
            Some(_) => Ok(()),
            None => Err(StreamError::NoFinalEvent),
        }
    }
}

/// The start of `line` for an error message: at most [`QUOTED_LINE_MAX`]
/// characters, quoted, with control characters escaped and bytes that are
/// no UTF-8 replaced, so that what a worker wrote cannot draw on a terminal.
fn quoted(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end();
    let start: String = text.chars().take(QUOTED_LINE_MAX).collect();
    if start.len() < text.len() {
        format!("{start:?}...")
    } else {
        format!("{start:?}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A version line as this crate's worker writes it.
    fn version_line(version: u32) -> String {
        format!(
            r#"{{"seq":0,"at":"2026-12-06T02:36:43Z","event":{{"StreamVersion":{{"version":{version}}}}}}}"#
        )
    }

    const SUCCEEDED: &str = r#"{"seq":2,"at":"2026-12-06T02:36:44Z","event":{"RunEnded":{"Succeeded":{"had_changes":false}}}}"#;

    #[test]
    fn a_stream_of_the_known_version_is_read_event_by_event_to_its_final_event() {
        let mut reader = StreamReader::new();

        let version = reader
            .read(version_line(STREAM_VERSION).as_bytes())
            .unwrap()
            .expect("the version is an event");
        assert_eq!(version.seq, 0);
        assert!(matches!(
            version.event,
            AppUpdate::StreamVersion {
                version: STREAM_VERSION
            }
        ));
        // The stream has opened, and has not ended.
        assert!(matches!(reader.end(), Err(StreamError::NoFinalEvent)));

        // A line is read with its newline too, and a blank line is none.
        let started = reader
            .read(
                b"{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{\"ResourcesStart\":{}}}\r\n",
            )
            .unwrap()
            .expect("an event");
        assert_eq!(started.seq, 1);
        assert!(matches!(started.event, AppUpdate::ResourcesStart {}));
        assert!(reader.read(b" \r\n").unwrap().is_none());

        let ended = reader
            .read(SUCCEEDED.as_bytes())
            .unwrap()
            .expect("an event");
        assert_eq!(ended.seq, 2);
        assert!(matches!(
            ended.event,
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false })
        ));
        reader.end().expect("the final event was read");
    }

    #[test]
    fn a_stream_that_opens_with_a_version_it_does_not_know_is_refused_naming_both() {
        let other = STREAM_VERSION + 1;
        // The version as this crate writes it, and as a later version might:
        // with a field more beside it, in the envelope and in the event.
        let lines = [
            version_line(other),
            format!(
                r#"{{"seq":"0","at":"noon","event":{{"StreamVersion":{{"version":{other},"of":"lusid"}}}}}}"#
            ),
        ];
        for line in lines {
            let mut reader = StreamReader::new();
            let error = reader.read(line.as_bytes()).unwrap_err();

            assert!(
                matches!(
                    error,
                    StreamError::UnknownVersion { read, known }
                        if read == other && known == STREAM_VERSION
                ),
                "{line}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "the worker's stream is version {other}, and this lusid reads version {STREAM_VERSION}"
                ),
            );
            // The refused line opened nothing: the next is held to the
            // same rule.
            assert!(
                matches!(
                    reader.read(SUCCEEDED.as_bytes()),
                    Err(StreamError::NoVersion { .. })
                ),
                "{line}"
            );
        }
    }

    /// Version 29 holds an operation's output and an error's message with
    /// a secret under eight bytes, one that a line end cuts and one
    /// printed without its own last newline in the clear. No line of
    /// either version says which redaction wrote it, so the two are told
    /// apart by the version: a reader of this one takes no line of a
    /// stream redacted the older way.
    #[test]
    fn a_stream_from_before_every_staged_secret_was_redacted_is_refused_by_its_version() {
        const BEFORE: u32 = 29;
        const { assert!(STREAM_VERSION > BEFORE) };

        let error = StreamReader::new()
            .read(version_line(BEFORE).as_bytes())
            .unwrap_err();
        assert!(
            matches!(
                error,
                StreamError::UnknownVersion { read, known }
                    if read == BEFORE && known == STREAM_VERSION
            ),
            "{error:?}"
        );
    }

    /// A stream of version 34 holds a secret file's content as its length
    /// and the SHA-256 of its bytes, which checks a guess at a short
    /// secret. A reader of this version takes no line of one, so nothing
    /// it shows or returns of a record holds such a digest.
    #[test]
    fn a_stream_that_holds_the_digest_of_a_secret_file_s_content_is_refused_by_its_version() {
        const BEFORE: u32 = 34;
        const { assert!(STREAM_VERSION > BEFORE) };

        let error = StreamReader::new()
            .read(version_line(BEFORE).as_bytes())
            .unwrap_err();
        assert!(
            matches!(
                error,
                StreamError::UnknownVersion { read, known }
                    if read == BEFORE && known == STREAM_VERSION
            ),
            "{error:?}"
        );
    }

    /// A stream of version 37 may hold `OperationApplyOutputWithheld`, an
    /// event this version does not have, since no operation withholds what
    /// it prints. A reader of this version takes no line of one, and its
    /// refusal names both versions.
    #[test]
    fn a_stream_of_the_version_that_had_an_operation_s_output_withheld_is_refused_by_its_version() {
        const BEFORE: u32 = 37;
        const { assert!(STREAM_VERSION > BEFORE) };

        let error = StreamReader::new()
            .read(version_line(BEFORE).as_bytes())
            .unwrap_err();
        assert!(
            matches!(
                error,
                StreamError::UnknownVersion { read, known }
                    if read == BEFORE && known == STREAM_VERSION
            ),
            "{error:?}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "the worker's stream is version 37, and this lusid reads version {STREAM_VERSION}"
            )
        );
    }

    /// Version 39 holds no password's ask, and its worker reads a
    /// password's line as a no. So a front end is told by the version,
    /// at the stream's first line, whether its run can ask for a password
    /// and read one, before it shows an ask or writes a line.
    #[test]
    fn a_stream_of_the_version_before_the_password_s_ask_is_refused_by_its_version_and_this_one_reads_the_ask_and_an_ending_at_it()
     {
        const BEFORE: u32 = 39;
        const { assert!(STREAM_VERSION > BEFORE) };

        let error = StreamReader::new()
            .read(version_line(BEFORE).as_bytes())
            .unwrap_err();
        assert!(
            matches!(
                error,
                StreamError::UnknownVersion { read, known }
                    if read == BEFORE && known == STREAM_VERSION
            ),
            "{error:?}"
        );

        let mut reader = StreamReader::new();
        reader
            .read(version_line(STREAM_VERSION).as_bytes())
            .unwrap();
        let asks = reader
            .read(
                br#"{"seq":1,"at":"2026-12-06T02:36:43Z","event":{"SudoAsks":{"token":"a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5","prompt":"[sudo] password for me:","after_wrong_password":false}}}"#,
            )
            .unwrap()
            .expect("an event");
        assert!(matches!(
            asks.event,
            AppUpdate::SudoAsks { prompt, after_wrong_password: false, .. }
                if prompt == "[sudo] password for me:"
        ));
        // The ask `sudo` makes again says that it follows a wrong
        // password, and holds a token of its own.
        let again = reader
            .read(
                br#"{"seq":2,"at":"2026-12-06T02:36:43Z","event":{"SudoAsks":{"token":"5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a","prompt":"[sudo] password for me:","after_wrong_password":true}}}"#,
            )
            .unwrap()
            .expect("an event");
        assert!(matches!(
            again.event,
            AppUpdate::SudoAsks {
                after_wrong_password: true,
                ..
            }
        ));
        // An ask that does not say which it is, as version 40 wrote one,
        // is no event of this version.
        let mut another = StreamReader::new();
        another
            .read(version_line(STREAM_VERSION).as_bytes())
            .unwrap();
        another
            .read(
                br#"{"seq":1,"at":"2026-12-06T02:36:43Z","event":{"SudoAsks":{"token":"a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5","prompt":"[sudo] password for me:"}}}"#,
            )
            .unwrap_err();
        reader
            .read(
                br#"{"seq":3,"at":"2026-12-06T02:36:43Z","event":{"RunEnded":{"NeedsApproval":{"resource_epoch":0,"ask":"Sudo","differences":[]}}}}"#,
            )
            .unwrap()
            .expect("an event");
        assert_eq!(
            reader.ending(),
            Some(&RunEnding::NeedsApproval {
                resource_epoch: 0,
                ask: crate::EpochAsk::Sudo,
                differences: Vec::new(),
            })
        );
        assert!(
            serde_json::from_str::<RunEnding>(
                r#"{"Aborted":{"resource_epoch":0,"at":"SudoAsk","by":"No"}}"#
            )
            .is_ok()
        );
    }

    /// Version 27 holds nothing of what a run leaves on a machine that is
    /// not booted: the two events, the `left_offline` of a change set's
    /// answer and of its handler, and a unit's state with no `active`. A
    /// reader of it would refuse the events and misread the rest, so the
    /// two sides are told apart by the version, before any such line is
    /// read.
    #[test]
    fn a_stream_of_the_version_before_what_is_left_offline_is_refused_by_its_version_and_this_one_reads()
     {
        const BEFORE: u32 = 27;
        const { assert!(STREAM_VERSION > BEFORE) };

        // This reader, given the stream of a worker of the version before.
        let error = StreamReader::new()
            .read(version_line(BEFORE).as_bytes())
            .unwrap_err();
        assert!(
            matches!(
                error,
                StreamError::UnknownVersion { read, known }
                    if read == BEFORE && known == STREAM_VERSION
            ),
            "{error:?}"
        );

        // A reader of the version before holds this stream's first line
        // to the same rule, and so takes no line more. What it never
        // reaches reads here, under this version.
        let mut reader = StreamReader::new();
        reader
            .read(version_line(STREAM_VERSION).as_bytes())
            .unwrap();
        let left = reader
            .read(
                br#"{"seq":1,"at":"2026-12-06T02:36:43Z","event":{"ResourceLeftOffline":{"atom":"systemd:nginx.service","left":"Start"}}}"#,
            )
            .unwrap()
            .expect("an event");
        assert!(matches!(
            left.event,
            AppUpdate::ResourceLeftOffline {
                left: lusid_operation::Left::Start,
                ..
            }
        ));
        let nothing_to_do = reader
            .read(
                br#"{"seq":2,"at":"2026-12-06T02:36:43Z","event":{"OperationsLeftOffline":{"resource_epoch":0,"operations":[{"Systemd":{"Restart":{"name":"nginx.service","user":false}}}]}}}"#,
            )
            .unwrap()
            .expect("an event");
        assert!(matches!(
            nothing_to_do.event,
            AppUpdate::OperationsLeftOffline {
                resource_epoch: 0,
                ..
            }
        ));
    }

    #[test]
    fn a_stream_that_does_not_open_with_a_version_is_refused() {
        let long = format!(r#"{{"ResourceParams":"{}"}}"#, "x".repeat(500));
        // An event with no envelope, as a worker of an older build writes
        // it. An event of this version that is not the version. A
        // version that is no number. Text that is no JSON, with a control
        // character and a byte that is no UTF-8. A line too long to quote.
        let cases: [(&[u8], &str); 5] = [
            (br#"{"ResourcesStart":{}}"#, r#""{\"ResourcesStart\":{}}""#),
            (
                SUCCEEDED.as_bytes(),
                r#""{\"seq\":2,\"at\":\"2026-12-06T02:36:44Z\",\"event\":{\"RunEnded\":{\"Succeeded\":{\"had_chan"..."#,
            ),
            (
                br#"{"seq":0,"event":{"StreamVersion":{"version":"1"}}}"#,
                r#""{\"seq\":0,\"event\":{\"StreamVersion\":{\"version\":\"1\"}}}""#,
            ),
            (b"\x1b[2Jhello \xff\n", r#""\u{1b}[2Jhello �""#),
            (
                long.as_bytes(),
                &format!(r#""{{\"ResourceParams\":\"{}"..."#, "x".repeat(61)),
            ),
        ];
        for (line, first) in cases {
            let mut reader = StreamReader::new();
            let error = reader.read(line).unwrap_err();

            assert!(
                matches!(
                    &error,
                    StreamError::NoVersion { known, first: quoted }
                        if *known == STREAM_VERSION && quoted == first
                ),
                "{error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "the worker's stream does not open with a version, and this lusid reads \
                     version {STREAM_VERSION}: its first line starts {first}"
                ),
            );
        }
    }

    #[test]
    fn a_line_after_the_version_that_is_no_event_is_refused() {
        for line in [
            &b"not json"[..],
            br#"{"ResourcesStart":{}}"#,
            br#"{"seq":1,"at":"2026-12-06T02:36:43Z","event":{"NoSuchEvent":{}}}"#,
            br#"{"seq":1,"at":"2026-12-06T02:36:43Z"}"#,
            br#"{"at":"2026-12-06T02:36:43Z","event":{"ResourcesStart":{}}}"#,
            // A line with no time, and one whose time is none.
            br#"{"seq":1,"event":{"ResourcesStart":{}}}"#,
            br#"{"seq":1,"at":"noon","event":{"ResourcesStart":{}}}"#,
            b"{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{\"ResourcesStart\":{}}}\xff",
        ] {
            let mut reader = StreamReader::new();
            reader
                .read(version_line(STREAM_VERSION).as_bytes())
                .unwrap();

            let result = reader.read(line);

            assert!(
                matches!(result, Err(StreamError::NotAnEvent(_))),
                "{:?}: {result:?}",
                String::from_utf8_lossy(line)
            );
        }
    }

    #[test]
    fn a_stream_that_ends_with_no_final_event_is_refused_at_its_end() {
        // A stream with no line at all, as from a worker that could not
        // read its own command line.
        let empty = StreamReader::new();
        assert!(matches!(empty.end(), Err(StreamError::NoFinalEvent)));

        // A stream that stops after an event, as from a worker that was
        // killed.
        let mut cut = StreamReader::new();
        cut.read(version_line(STREAM_VERSION).as_bytes()).unwrap();
        cut.read(br#"{"seq":1,"at":"2026-12-06T02:36:43Z","event":{"ResourcesStart":{}}}"#)
            .unwrap();
        let error = cut.end().unwrap_err();
        assert!(matches!(error, StreamError::NoFinalEvent), "{error:?}");
        assert_eq!(
            error.to_string(),
            "the worker's stream ended with no final event"
        );
    }

    /// The line of `ResourcesStart` that carries the number `seq`.
    fn numbered(seq: u64) -> String {
        format!(r#"{{"seq":{seq},"at":"2026-12-06T02:36:43Z","event":{{"ResourcesStart":{{}}}}}}"#)
    }

    #[test]
    fn a_gap_and_a_repeat_are_refused_naming_the_number_expected_and_the_number_read() {
        // After lines 0 and 1: line 3, with line 2 missing, and line 1
        // once more.
        for (read, what) in [(3, "a gap"), (1, "a repeat"), (0, "the first line again")] {
            let mut reader = StreamReader::new();
            reader
                .read(version_line(STREAM_VERSION).as_bytes())
                .unwrap();
            reader.read(numbered(1).as_bytes()).unwrap();

            let error = reader.read(numbered(read).as_bytes()).unwrap_err();

            assert!(
                matches!(
                    error,
                    StreamError::OutOfSequence { expected: 2, read: found } if found == read
                ),
                "{what}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "a line of the worker's stream is out of sequence: it carries the number \
                     {read}, where the number 2 comes next"
                ),
                "{what}"
            );
            // The refused line moved nothing: the line that does come next
            // is read.
            assert_eq!(
                reader.read(SUCCEEDED.as_bytes()).unwrap().unwrap().seq,
                2,
                "{what}"
            );
            reader.end().expect("the final event was read");
        }

        // The version itself carries the number 0, and no other.
        let mut reader = StreamReader::new();
        let late_version = version_line(STREAM_VERSION).replace(r#""seq":0"#, r#""seq":4"#);
        let error = reader.read(late_version.as_bytes()).unwrap_err();
        assert!(
            matches!(
                error,
                StreamError::OutOfSequence {
                    expected: 0,
                    read: 4
                }
            ),
            "{error:?}"
        );
    }

    #[test]
    fn a_reader_that_starts_at_a_point_is_given_the_stream_s_version_and_refuses_one_it_does_not_know()
     {
        // The stream from line 7: the version, which is line 0, and then
        // line 7 and each line after it.
        let mut reader = StreamReader::from_point(7);
        let version = reader
            .read(version_line(STREAM_VERSION).as_bytes())
            .unwrap()
            .expect("the version is an event");
        assert!(matches!(
            version.event,
            AppUpdate::StreamVersion {
                version: STREAM_VERSION
            }
        ));
        assert_eq!(reader.read(numbered(7).as_bytes()).unwrap().unwrap().seq, 7);
        assert_eq!(reader.read(numbered(8).as_bytes()).unwrap().unwrap().seq, 8);
        // From there on it is held to its numbers as any reader is.
        let error = reader.read(numbered(10).as_bytes()).unwrap_err();
        assert!(
            matches!(
                error,
                StreamError::OutOfSequence {
                    expected: 9,
                    read: 10
                }
            ),
            "{error:?}"
        );

        // A version it does not know is refused, as from the start.
        let other = STREAM_VERSION + 1;
        let mut reader = StreamReader::from_point(7);
        let error = reader.read(version_line(other).as_bytes()).unwrap_err();
        assert!(
            matches!(
                error,
                StreamError::UnknownVersion { read, known }
                    if read == other && known == STREAM_VERSION
            ),
            "{error:?}"
        );

        // So is a stream that is given no version: its first line is the
        // one at the point.
        let mut reader = StreamReader::from_point(7);
        let error = reader.read(numbered(7).as_bytes()).unwrap_err();
        assert!(matches!(error, StreamError::NoVersion { .. }), "{error:?}");

        // And one whose line after the version is not the one at the
        // point: a line before it, or one past it.
        for read in [1, 6, 8] {
            let mut reader = StreamReader::from_point(7);
            reader
                .read(version_line(STREAM_VERSION).as_bytes())
                .unwrap();
            let error = reader.read(numbered(read).as_bytes()).unwrap_err();
            assert!(
                matches!(
                    error,
                    StreamError::OutOfSequence { expected: 7, read: found } if found == read
                ),
                "{error:?}"
            );
        }
    }

    #[test]
    fn a_reader_at_the_point_0_or_1_reads_the_stream_from_its_start() {
        for point in [0, 1] {
            let mut reader = StreamReader::from_point(point);
            reader
                .read(version_line(STREAM_VERSION).as_bytes())
                .unwrap();
            assert_eq!(
                reader.read(numbered(1).as_bytes()).unwrap().unwrap().seq,
                1,
                "from the point {point}"
            );
        }
    }

    #[test]
    fn a_reader_of_a_part_takes_lines_with_lines_missing_between_them_and_refuses_one_it_has_passed()
     {
        let mut reader = StreamReader::of_a_part();
        reader
            .read(version_line(STREAM_VERSION).as_bytes())
            .unwrap();
        for seq in [4, 5, 9] {
            let read = reader.read(numbered(seq).as_bytes()).unwrap().unwrap();
            assert_eq!(read.seq, seq);
        }

        for passed in [9, 4, 0] {
            let error = reader.read(numbered(passed).as_bytes()).unwrap_err();
            assert!(
                matches!(
                    error,
                    StreamError::OutOfSequence { expected: 10, read } if read == passed
                ),
                "{passed}: {error:?}"
            );
        }

        // A part opens with the version, as every stream does.
        let error = StreamReader::of_a_part()
            .read(numbered(4).as_bytes())
            .unwrap_err();
        assert!(matches!(error, StreamError::NoVersion { .. }), "{error:?}");
    }

    #[test]
    fn a_reader_says_how_the_run_ended_once_it_has_read_the_final_event() {
        let mut reader = StreamReader::new();
        reader
            .read(version_line(STREAM_VERSION).as_bytes())
            .unwrap();
        reader.read(numbered(1).as_bytes()).unwrap();
        assert_eq!(reader.ending(), None);

        reader.read(SUCCEEDED.as_bytes()).unwrap();

        assert_eq!(
            reader.ending(),
            Some(&RunEnding::Succeeded { had_changes: false })
        );
    }
}
