//! The consumer's reader of the stream: one line in, one event out. It
//! holds a stream to two rules: it opens with the version this crate knows,
//! and it ends with the final event.
//!
//! Every consumer in `lusid` reads through [`StreamReader`]: the TUI, the
//! plain log, the pass-through of `--json`, and the reader of a run an MCP
//! tool starts.

use serde::Deserialize;
use thiserror::Error;

use crate::{AppUpdate, STREAM_VERSION, Sequenced};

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
/// It does not hold the sequence numbers to their rule: a line is read
/// whatever its number.
#[derive(Debug, Default)]
pub struct StreamReader {
    opened: bool,
    ended: bool,
}

impl StreamReader {
    /// A reader for one stream, before its first line.
    pub fn new() -> Self {
        Self::default()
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
            self.opened = true;
        }
        let sequenced: Sequenced = serde_json::from_slice(line).map_err(StreamError::NotAnEvent)?;
        if matches!(sequenced.event, AppUpdate::RunEnded(_)) {
            self.ended = true;
        }
        Ok(Some(sequenced))
    }

    /// Call once the stream has ended: `Ok` when the final event was read,
    /// and else the refusal. A stream that ended without one is a failed
    /// run, whatever its worker's exit status says.
    pub fn end(&self) -> Result<(), StreamError> {
        if self.ended {
            Ok(())
        } else {
            Err(StreamError::NoFinalEvent)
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
    use crate::RunEnding;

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
}
