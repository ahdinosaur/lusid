//! What the stream holds of what one operation prints: a bounded part of
//! each of its two outputs, with a word of what was left out.
//!
//! The bound is the worker's own, and these tests hold it by its numbers
//! as `lusid-apply/README.md` gives them: a chunk counts as its bytes and
//! 128 more, the chunks written as they come count 1 MiB at most, the
//! chunks kept of the output's end 256 KiB, and a chunk is 8 KiB at most.

use lusid_apply_stdio::{AppUpdate, OutputStream, Sequenced};

use crate::harness::{Scratch, records};

/// A plan of one command that is never installed, so that an apply runs
/// `install`.
fn printing_plan(install: &str) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "noisy"
    params:
      status: "install"
      is_installed: "false"
      install: "{install}"
"#
    )
}

/// One thing the stream says of an operation's output.
#[derive(Debug, PartialEq, Eq)]
enum Said {
    Chunk(String),
    Cut,
    LeftOut { chunks: u64, bytes: u64 },
}

/// The record of one apply of a plan that runs `install`: the record's
/// text, and what its lines say of the operation's stdout and of its
/// stderr, in order.
fn applied(install: &str) -> (String, Vec<Said>, Vec<Said>) {
    let scratch = Scratch::new();
    let run = scratch.run(&printing_plan(install), &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");
    let mut kept = records(scratch.dir.path());
    assert_eq!(kept.len(), 1, "one run leaves one record");
    let (_, record) = kept.remove(0);

    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    for line in record.lines() {
        let line: Sequenced = serde_json::from_str(line).expect("a line of the record");
        let chunk = |bytes: Vec<u8>| Said::Chunk(String::from_utf8(bytes).expect("text"));
        let (stream, said) = match line.event {
            AppUpdate::OperationApplyStdout { stdout, .. } => (OutputStream::Stdout, chunk(stdout)),
            AppUpdate::OperationApplyStderr { stderr, .. } => (OutputStream::Stderr, chunk(stderr)),
            AppUpdate::OperationApplyOutputCut { stream, .. } => (stream, Said::Cut),
            AppUpdate::OperationApplyOutputLeftOut {
                stream,
                chunks,
                bytes,
                ..
            } => (stream, Said::LeftOut { chunks, bytes }),
            _ => continue,
        };
        match stream {
            OutputStream::Stdout => stdout.push(said),
            OutputStream::Stderr => stderr.push(said),
        }
    }
    (record, stdout, stderr)
}

/// The numbers `from` to `to`, each as the chunk `seq` prints it.
fn numbers(from: u32, to: u32) -> Vec<Said> {
    (from..=to)
        .map(|number| Said::Chunk(format!("{number}\n")))
        .collect()
}

/// What the stream holds of `seq 1 100000`, worked out by hand. A line of
/// `n` bytes counts `n + 128`:
///
/// - The head of 1,048,576 takes the 999 lines under 1000, which count
///   131,760, and 6,893 lines of five bytes at 133 each: through 7892.
/// - The tail of 262,144 takes the last line, which counts 135, and 1,955
///   lines of six bytes at 134 each: from 98045.
/// - So 90,152 lines are left out, of 538,805 bytes: the 588,895 that
///   `seq` prints, less 38,353 in the head and 11,737 in the tail.
fn what_is_held_of_seq_1_100000() -> Vec<Said> {
    let mut held = numbers(1, 7892);
    held.push(Said::Cut);
    held.push(Said::LeftOut {
        chunks: 90_152,
        bytes: 538_805,
    });
    held.extend(numbers(98_045, 100_000));
    held
}

/// The most bytes the record's lines hold of one output's chunks: the
/// head and the tail together, as base64 writes them. What a chunk counts
/// beside its bytes is over what its line costs beside the chunk.
const MOST_OF_ONE_OUTPUT: usize = (1024 * 1024 + 256 * 1024) * 4 / 3;

#[test]
fn the_record_of_a_command_that_prints_past_the_bound_is_bounded_and_says_how_much_was_left_out() {
    let (record, stdout, stderr) = applied("seq 1 100000");

    assert!(stdout == what_is_held_of_seq_1_100000(), "the stdout held");
    assert_eq!(stderr, vec![]);

    // The lines that are no chunk are the same few for a command that
    // prints nothing, and are under 16 KiB together.
    assert!(
        record.len() <= MOST_OF_ONE_OUTPUT + 16 * 1024,
        "a record of {} bytes",
        record.len()
    );
}

#[test]
fn an_output_within_the_bound_is_in_the_stream_whole_with_no_word_of_a_cut() {
    let (_, stdout, stderr) = applied("seq 1 1000");

    assert!(stdout == numbers(1, 1000), "the stdout held");
    assert_eq!(stderr, vec![]);
}

/// Each of an operation's two outputs has a bound of its own.
#[test]
fn an_output_past_the_bound_takes_nothing_from_the_operation_s_other_output() {
    let (_, stdout, stderr) = applied("seq 1 100000 >&2; echo done");

    assert_eq!(stdout, vec![Said::Chunk("done\n".to_owned())]);
    assert!(stderr == what_is_held_of_seq_1_100000(), "the stderr held");
}

/// Both outputs end as the command does, so both ends are written then.
/// Each is written as one block, its word of what was left out first: a
/// line of one output among the last lines of the other would read as the
/// order the command printed them in.
#[test]
fn the_end_of_each_output_is_one_block_of_the_record_where_both_were_cut() {
    let scratch = Scratch::new();
    let run = scratch.run(&printing_plan("seq 1 100000; seq 1 100000 >&2"), &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");

    let names: Vec<&str> = run
        .events
        .iter()
        .map(|event| {
            let event = event.as_object().expect("an event is an object");
            event.keys().next().expect("an event has a name").as_str()
        })
        .collect();
    for (stream, chunk) in [
        ("Stdout", "OperationApplyStdout"),
        ("Stderr", "OperationApplyStderr"),
    ] {
        let left_out = run
            .events
            .iter()
            .position(|event| event["OperationApplyOutputLeftOut"]["stream"] == stream)
            .unwrap_or_else(|| panic!("no word of what was left out of {stream}"));
        let end = &names[left_out + 1..left_out + 1 + 1956];
        assert!(
            end.iter().all(|name| *name == chunk),
            "the 1,956 lines after the word are the end of {stream}"
        );
    }
}

/// 3,000,000 bytes with no line end are 366 chunks of 8,192 bytes and one
/// of 1,728. The head takes 126 of them and the tail the last 32, so 209
/// are left out, and no line of the record holds more than one chunk:
/// 10,923 bytes of base64, and under 128 more.
#[test]
fn an_output_with_no_line_end_is_cut_into_chunks_and_no_line_of_the_record_holds_more_than_one() {
    let (record, stdout, _) = applied("head -c 3000000 /dev/zero | tr -c x x");

    let longest = record.lines().map(str::len).max().expect("a line");
    assert!(longest <= 10_923 + 128, "a line of {longest} bytes");
    assert_eq!(
        stdout[126..128],
        [
            Said::Cut,
            Said::LeftOut {
                chunks: 209,
                bytes: 1_712_128
            }
        ]
    );
    assert_eq!(stdout.len(), 126 + 2 + 32);
    assert!(record.len() <= MOST_OF_ONE_OUTPUT + 16 * 1024);
}
