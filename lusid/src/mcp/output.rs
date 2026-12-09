//! What the output tool returns: what a run's record holds of one
//! operation's stdout and stderr, as text, from a place in the record on.
//!
//! - **The record's bytes, and nothing redacted again.** A text is what
//!   the stream wrote, after the worker's own redaction, so it holds
//!   `<redacted>` wherever the stream does. The server looks for no secret
//!   in it: it is handed none for a read.
//! - **In the order written.** Both outputs are one list, each part under
//!   its `stream`, since what a command wrote on its stderr reads best
//!   beside what it wrote on its stdout just before.
//! - **A place is a line of the record**, as the events tool's cursor is,
//!   so the `seq` of an `OperationOutput` entry there is where to read
//!   that output from here.
//!
//! A read is of a part of the record, within a bound, folded as its lines
//! arrive by [`Output`], as the events tool's is ([`super::runs`]).

use serde::Serialize;
use serde_json::{Value, json};

use lusid_apply_stdio::{AppUpdate, OutputStream, RunName, Sequenced};

use super::bound;
use super::runs::{EventsError, More, PartFold, next_line, operation_name};

/// One entry of the output tool's list: what the record holds of the
/// operation's output from the line `seq` on.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "part", rename_all = "snake_case")]
enum Part {
    /// The chunks one of the two outputs wrote from the line `seq` through
    /// the line `through` with none of the other output between them, as
    /// one text. A byte that is no UTF-8 reads as U+FFFD.
    Text {
        seq: u64,
        through: u64,
        stream: &'static str,
        text: String,

        /// The whole text's length, where it is one chunk that was cut to
        /// [`bound::MAX_CHUNK_BYTES`].
        shortened: Option<usize>,
    },

    /// The stream takes no more of this output as it comes: only its end
    /// is still to come, once the operation has ended.
    Cut { seq: u64, stream: &'static str },

    /// How much of this output the record does not hold, between the text
    /// before this entry and the text after it, which is the output's end.
    LeftOut {
        seq: u64,
        stream: &'static str,
        chunks: u64,
        bytes: u64,
    },
}

fn stream_word(stream: OutputStream) -> &'static str {
    match stream {
        OutputStream::Stdout => "stdout",
        OutputStream::Stderr => "stderr",
    }
}

/// The operation `name` names, where it is a name as the events tool
/// gives one, `0.1`.
pub(super) fn operation_named(name: &str) -> Option<(usize, usize)> {
    let (epoch, place) = name.split_once('.')?;
    let index = (epoch.parse().ok()?, place.parse().ok()?);
    (operation_name(index) == name).then_some(index)
}

/// How many bytes `text` takes inside a JSON string.
fn json_bytes(text: &str) -> usize {
    // The two quotes around it.
    Value::String(text.to_owned()).to_string().len() - 2
}

fn digits(number: u64) -> usize {
    number.to_string().len()
}

/// The fold of one read of a run's record for one operation's output: it
/// is written a part of the record, as [`super::runs::Events`] is, and
/// keeps of it what the output tool returns.
///
/// The window is each line from the cursor that comes with none missing
/// before it, and it ends where the list is full, or at the operation's
/// `OperationApplyComplete`, after which the operation printed nothing.
/// A line of the window that is not of the operation's output is passed
/// over, so `next` is a line of the record and no count of chunks.
#[derive(Debug)]
pub(super) struct Output {
    run: RunName,
    operation: (usize, usize),
    from: u64,

    /// The text a chunk must hold to be returned, in ASCII lower case, and
    /// `None` for every chunk.
    matching: Option<String>,

    /// The bytes of a line whose end has not been written yet.
    pending: Vec<u8>,

    /// The number of the first line the result does not cover: the cursor
    /// to ask from next.
    next: u64,

    /// Whether the window goes on: no line was missing, the list is not
    /// full and the operation has not ended.
    open: bool,

    kept: Vec<Part>,

    /// How many bytes of JSON `kept` takes as an array.
    kept_bytes: usize,

    /// The number of the last line read: the record's last, once the part
    /// is read.
    last: Option<u64>,

    /// Whether the window reached the operation's end.
    done: bool,

    /// Why a line could not be folded, the first that could not.
    fault: Option<serde_json::Error>,
}

impl Output {
    /// A fold of the record of `run` for what `operation` printed from the
    /// line `from` on: every chunk, or each that holds `matching`, with
    /// the case of an ASCII letter ignored.
    pub(super) fn of(
        run: RunName,
        operation: (usize, usize),
        from: u64,
        matching: Option<&str>,
    ) -> Self {
        Self {
            run,
            operation,
            from,
            matching: matching.map(str::to_ascii_lowercase),
            pending: Vec::new(),
            next: from,
            open: true,
            kept: Vec::new(),
            // The two brackets of the array.
            kept_bytes: 2,
            last: None,
            done: false,
            fault: None,
        }
    }

    fn fold_line(&mut self, line: &[u8]) {
        if line.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        match serde_json::from_slice::<Sequenced>(line) {
            Ok(line) => self.fold(line),
            Err(error) => {
                self.fault.get_or_insert(error);
            }
        }
    }

    /// Fold one line of the part.
    fn fold(&mut self, Sequenced { seq, event, .. }: Sequenced) {
        self.last = Some(seq);
        if seq < self.from || !self.open {
            return;
        }
        if seq != self.next {
            // A line was missing before this one, so the window is over.
            self.open = false;
            return;
        }
        match self.part_of(seq, &event).map(|part| self.keep(part)) {
            Some(Ok(false)) => {
                // The list is full: the window is over at this line.
                self.open = false;
                return;
            }
            Some(Err(error)) => {
                self.fault.get_or_insert(error);
            }
            Some(Ok(true)) | None => {}
        }
        self.next = seq + 1;
        if matches!(event, AppUpdate::OperationApplyComplete { index, .. } if index == self.operation)
        {
            self.done = true;
            self.open = false;
        }
    }

    /// The entry of the line `seq`, where its event is of the operation's
    /// output and the call asks for it.
    fn part_of(&self, seq: u64, event: &AppUpdate) -> Option<Part> {
        let (index, stream, chunk) = match event {
            AppUpdate::OperationApplyStdout { index, stdout } => {
                (index, OutputStream::Stdout, stdout)
            }
            AppUpdate::OperationApplyStderr { index, stderr } => {
                (index, OutputStream::Stderr, stderr)
            }
            AppUpdate::OperationApplyOutputCut { index, stream } => {
                let stream = stream_word(*stream);
                return (*index == self.operation).then_some(Part::Cut { seq, stream });
            }
            AppUpdate::OperationApplyOutputLeftOut {
                index,
                stream,
                chunks,
                bytes,
            } => {
                return (*index == self.operation).then_some(Part::LeftOut {
                    seq,
                    stream: stream_word(*stream),
                    chunks: *chunks,
                    bytes: *bytes,
                });
            }
            _ => return None,
        };
        if *index != self.operation {
            return None;
        }
        let text = String::from_utf8_lossy(chunk);
        let asked_for = match &self.matching {
            Some(matching) => text.to_ascii_lowercase().contains(matching),
            None => true,
        };
        if !asked_for {
            return None;
        }
        let (text, shortened) = bound::shorten(&text, bound::MAX_CHUNK_BYTES);
        Some(Part::Text {
            seq,
            through: seq,
            stream: stream_word(stream),
            text,
            shortened,
        })
    }

    /// Add `part` to the list, where the list has room for it: `false`
    /// where it has none. A text joins the text before it where both are
    /// of one output and whole, and the call asks for every chunk, so a
    /// run of lines is one entry. A chunk that matched stays an entry of
    /// its own, under its own `seq`.
    fn keep(&mut self, part: Part) -> Result<bool, serde_json::Error> {
        if let Part::Text {
            seq,
            stream,
            text,
            shortened: None,
            ..
        } = &part
            && self.matching.is_none()
            && let Some(Part::Text {
                through,
                stream: last_stream,
                text: last_text,
                shortened: None,
                ..
            }) = self.kept.last_mut()
            && last_stream == stream
        {
            let bytes = self.kept_bytes + json_bytes(text) + digits(*seq) - digits(*through);
            if bytes > bound::MAX_LIST_BYTES {
                return Ok(false);
            }
            self.kept_bytes = bytes;
            *through = *seq;
            last_text.push_str(text);
            return Ok(true);
        }
        // The comma before it, where it is not the first.
        let comma = usize::from(!self.kept.is_empty());
        let bytes = self.kept_bytes + comma + serde_json::to_string(&part)?.len();
        if bytes > bound::MAX_LIST_BYTES {
            return Ok(false);
        }
        self.kept_bytes = bytes;
        self.kept.push(part);
        Ok(true)
    }

    /// What the output tool returns of the read: the output from the
    /// cursor that fits the bound, the cursor to ask from next, whether
    /// the operation has ended by then, and what the record holds past it
    /// where it has not.
    pub(super) fn result(mut self) -> Result<Value, EventsError> {
        let last = std::mem::take(&mut self.pending);
        self.fold_line(&last);
        if let Some(fault) = self.fault {
            return Err(EventsError::Fault(fault));
        }
        // The cursor is one the record has where the record holds the
        // line before it, which its last line says.
        let holds_the_line_before = self.last.is_some_and(|last| last + 1 >= self.from);
        if self.from > 0 && !holds_the_line_before {
            return Err(EventsError::NoSuchCursor {
                run: self.run,
                from: self.from,
                before: self.from - 1,
            });
        }
        let lines_left = match self.last {
            Some(last) if !self.done => (last + 1).saturating_sub(self.next),
            _ => 0,
        };
        debug_assert!(
            lines_left == 0 || self.next > self.from,
            "the window holds its first line and the list has room for one chunk, so a cursor \
             moves on"
        );
        let cut = (lines_left > 0).then_some(More {
            returned: self.kept.len(),
            lines_left,
        });
        let output = serde_json::to_value(&self.kept).map_err(EventsError::Json)?;
        debug_assert_eq!(output.to_string().len(), self.kept_bytes);
        Ok(json!({ "output": output, "cut": cut, "next": self.next, "done": self.done }))
    }
}

impl PartFold for Output {
    fn run(&self) -> &RunName {
        &self.run
    }

    fn part(&self) -> (u64, u64) {
        (self.from, bound::MAX_READ_BYTES)
    }

    fn take(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        while let Some(line) = next_line(&mut self.pending) {
            self.fold_line(&line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = "20261206-023643-500-apply";

    fn chunk(index: (usize, usize), stream: OutputStream, text: &str) -> AppUpdate {
        let bytes = text.as_bytes().to_vec();
        match stream {
            OutputStream::Stdout => AppUpdate::OperationApplyStdout {
                index,
                stdout: bytes,
            },
            OutputStream::Stderr => AppUpdate::OperationApplyStderr {
                index,
                stderr: bytes,
            },
        }
    }

    fn complete(index: (usize, usize)) -> AppUpdate {
        AppUpdate::OperationApplyComplete {
            index,
            error: Some("command failed".to_owned()),
        }
    }

    /// What the tool returns for the operation `0.1` of a record of
    /// `events`, read whole from the cursor `from`.
    fn read(events: &[AppUpdate], from: u64, matching: Option<&str>) -> Value {
        let mut fold = Output::of(RUN.parse().expect("a name"), (0, 1), from, matching);
        for (seq, event) in events.iter().cloned().enumerate() {
            let at = "2026-12-06T02:36:43.5Z".parse().expect("a time");
            let seq = seq as u64;
            let line = serde_json::to_string(&Sequenced { seq, at, event }).expect("a line");
            fold.take(line.as_bytes());
            fold.take(b"\n");
        }
        fold.result().expect("a result")
    }

    use OutputStream::{Stderr, Stdout};

    /// Two operations that print in turn: the output of `0.1` is read
    /// with none of `0.0`'s, its two outputs in the order written.
    fn two_operations() -> Vec<AppUpdate> {
        vec![
            AppUpdate::StreamVersion { version: 44 },
            chunk((0, 0), Stdout, "not ours\n"),
            chunk((0, 1), Stdout, "one\n"),
            chunk((0, 1), Stdout, "two\n"),
            chunk((0, 0), Stderr, "not ours either\n"),
            chunk((0, 1), Stdout, "three\n"),
            chunk((0, 1), Stderr, "E: Failed\n"),
            chunk((0, 1), Stdout, "four\n"),
            complete((0, 1)),
            chunk((0, 0), Stdout, "after\n"),
        ]
    }

    #[test]
    fn the_output_of_one_operation_is_its_two_outputs_in_the_order_written_each_run_of_one_as_one_text()
     {
        let result = read(&two_operations(), 0, None);

        assert_eq!(
            result,
            json!({
                "output": [
                    { "part": "text", "seq": 2, "through": 5, "stream": "stdout",
                      "text": "one\ntwo\nthree\n", "shortened": null },
                    { "part": "text", "seq": 6, "through": 6, "stream": "stderr",
                      "text": "E: Failed\n", "shortened": null },
                    { "part": "text", "seq": 7, "through": 7, "stream": "stdout",
                      "text": "four\n", "shortened": null },
                ],
                "cut": null,
                // One past the operation's end, whatever the record holds
                // after it.
                "next": 9,
                "done": true,
            })
        );
    }

    #[test]
    fn a_read_from_a_place_gives_the_output_from_that_line_on_and_one_past_the_record_is_refused() {
        let result = read(&two_operations(), 5, None);

        assert_eq!(result["output"][0]["seq"], 5);
        assert_eq!(result["output"][0]["text"], "three\n");
        assert_eq!(result["done"], true);

        let mut fold = Output::of(RUN.parse().expect("a name"), (0, 1), 7, None);
        fold.take(b"{\"seq\":0,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{\"StreamVersion\":{\"version\":44}}}\n");
        let refused = fold.result().expect_err("the record holds no line 6");
        assert!(
            matches!(refused, EventsError::NoSuchCursor { from: 7, .. }),
            "{refused}"
        );
    }

    #[test]
    fn a_pattern_gives_each_chunk_that_holds_it_whatever_its_case_as_an_entry_of_its_own_and_none_where_none_does()
     {
        let events = two_operations();

        let matched = read(&events, 0, Some("t"));
        let texts: Vec<&Value> = matched["output"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|part| &part["text"])
            .collect();
        assert_eq!(texts, ["two\n", "three\n"]);
        assert_eq!(matched["output"][0]["through"], 3);

        let failed = read(&events, 0, Some("e: failed"));
        assert_eq!(failed["output"][0]["text"], "E: Failed\n");
        assert_eq!(failed["output"][0]["stream"], "stderr");

        let none = read(&events, 0, Some("no such text"));
        assert_eq!(
            none,
            json!({ "output": [], "cut": null, "next": 9, "done": true })
        );
    }

    #[test]
    fn what_the_stream_left_out_of_an_output_is_an_entry_where_it_was_left_out_under_a_pattern_too()
    {
        let events = vec![
            AppUpdate::StreamVersion { version: 44 },
            chunk((0, 1), Stderr, "first\n"),
            AppUpdate::OperationApplyOutputCut {
                index: (0, 1),
                stream: Stderr,
            },
            AppUpdate::OperationApplyOutputLeftOut {
                index: (0, 1),
                stream: Stderr,
                chunks: 209,
                bytes: 1_712_128,
            },
            chunk((0, 1), Stderr, "last\n"),
        ];
        let cut = json!({ "part": "cut", "seq": 2, "stream": "stderr" });
        let left_out = json!({
            "part": "left_out", "seq": 3, "stream": "stderr", "chunks": 209, "bytes": 1_712_128,
        });

        let result = read(&events, 0, None);
        assert_eq!(result["output"][1], cut);
        assert_eq!(result["output"][2], left_out);
        assert_eq!(result["output"][3]["text"], "last\n");
        // The record ends with no end of the operation: it has not ended,
        // or its run did not.
        assert_eq!(result["done"], false);
        assert_eq!(result["cut"], Value::Null);
        assert_eq!(result["next"], 5);

        let matched = read(&events, 0, Some("last"));
        assert_eq!(matched["output"][0], cut);
        assert_eq!(matched["output"][1], left_out);
        assert_eq!(matched["output"][2]["text"], "last\n");
    }

    #[test]
    fn a_list_is_within_its_bound_and_the_next_result_carries_the_output_on_from_its_cursor() {
        let line = format!("{}\n", "x".repeat(99));
        let mut events = vec![AppUpdate::StreamVersion { version: 44 }];
        events.extend((0..400).map(|_| chunk((0, 1), Stdout, &line)));
        events.push(complete((0, 1)));

        let first = read(&events, 0, None);
        let bytes = first["output"].to_string().len();
        assert!(bytes <= bound::MAX_LIST_BYTES, "{bytes}");
        assert!(bytes > bound::MAX_LIST_BYTES - 2 * line.len(), "{bytes}");
        let next = first["next"].as_u64().expect("a cursor");
        assert_eq!(first["output"][0]["through"], next - 1);
        assert_eq!(
            first["cut"],
            json!({ "returned": 1, "lines_left": 402 - next })
        );
        assert_eq!(first["done"], false);

        let second = read(&events, next, None);
        let text = |result: &Value| result["output"][0]["text"].as_str().map(str::len);
        assert_eq!(second["output"][0]["seq"], next);
        assert_eq!(
            text(&first).zip(text(&second)).map(|(one, two)| one + two),
            Some(400 * line.len())
        );
        assert_eq!(second["done"], true);
        assert_eq!(second["cut"], Value::Null);
    }

    #[test]
    fn a_chunk_over_its_bound_is_cut_and_says_its_whole_length_and_bytes_that_are_no_text_read_as_the_replacement_character()
     {
        // A control character is six bytes of JSON.
        let long = "\u{1}".repeat(8 * 1024);
        let events = vec![
            AppUpdate::StreamVersion { version: 44 },
            chunk((0, 1), Stdout, "before\n"),
            chunk((0, 1), Stdout, &long),
            AppUpdate::OperationApplyStdout {
                index: (0, 1),
                stdout: vec![b'a', 0xff, b'\n'],
            },
        ];

        let result = read(&events, 0, None);

        let parts = result["output"].as_array().expect("a list");
        assert_eq!(parts.len(), 3, "a cut chunk joins no other: {result}");
        assert_eq!(parts[1]["shortened"], long.len());
        let kept = parts[1]["text"].as_str().expect("a text");
        assert_eq!(json_bytes(kept), bound::MAX_CHUNK_BYTES);
        assert_eq!(parts[2]["text"], "a\u{fffd}\n");
    }

    #[test]
    fn an_operation_is_named_as_the_events_tool_names_one_and_by_nothing_else() {
        assert_eq!(operation_named("0.1"), Some((0, 1)));
        assert_eq!(operation_named("12.30"), Some((12, 30)));
        for no_name in ["", "0", "0.", ".1", "0.1.2", "+0.1", "00.1", "a.b", "0,1"] {
            assert_eq!(operation_named(no_name), None, "{no_name:?}");
        }
    }
}
