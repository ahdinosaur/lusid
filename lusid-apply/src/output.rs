//! What the stream holds of one of an operation's two outputs, its stdout
//! or its stderr: a bounded part, with a word of what was left out.
//!
//! A run's record is its stream, and a command may print without end. So
//! each output of each operation has a bound of its own:
//!
//! - At most [`OutputBound::chunk`] bytes are read into a chunk. A line
//!   with no end within that is cut there, so the worker holds a bounded
//!   part of it. A chunk can be longer: it opens with what the cut before
//!   it held back and with a line that waited for its end, and what is no
//!   UTF-8 is written as U+FFFD, three bytes for as little as one.
//! - The first chunks are written as they come, while what they count is
//!   within [`OutputBound::head`].
//! - Past that the stream says [`Written::Cut`], once, and takes no chunk
//!   as it comes. The newest chunks within [`OutputBound::tail`] are kept
//!   here, and each chunk dropped is counted.
//! - When the output ends, the stream says what was dropped,
//!   [`Written::LeftOut`], and then takes the kept chunks: the output's
//!   end, which is where a failed command says why.
//!
//! So the lines the stream holds of one output are at most 4/3 of the
//! head and the tail together, and two lines more.

use std::collections::VecDeque;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader};

use lusid_secrets::Redactor;

use crate::ApplyError;

/// What a chunk counts against a bound beside its bytes. A chunk is one
/// line of the stream, and the line holds more than the chunk: its number,
/// its time, the event's name and the operation's index, some 100 bytes.
/// So a great many short chunks count as what they cost, and a line is
/// never longer than 4/3 of what its chunk counts: the chunk is written
/// as base64, and the rest of the line is under 4/3 of this, whatever
/// the numbers in it.
const CHUNK_CHARGE: usize = 128;

/// The bound on what the stream holds of one output.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutputBound {
    /// The most bytes read into one chunk with no `\r` and no `\n`.
    pub(crate) chunk: usize,

    /// What the chunks written as they come may count together.
    pub(crate) head: usize,

    /// What the chunks kept of the output's end may count together.
    pub(crate) tail: usize,
}

/// The bound of every run. `lusid-apply/README.md`, "What the stream holds
/// of an output", says what the numbers were measured against.
pub(crate) const OUTPUT_BOUND: OutputBound = OutputBound {
    chunk: 8 * 1024,
    head: 1024 * 1024,
    tail: 256 * 1024,
};

/// One thing the stream is to write of an output, in the order given.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Written {
    /// One chunk of the output, redacted.
    Chunk(Vec<u8>),

    /// The stream takes no more of the output as it comes.
    Cut,

    /// How much of the output the stream does not hold. The chunks after
    /// it are the output's end.
    LeftOut { chunks: u64, bytes: u64 },
}

/// Read one of an operation's pipes to its end, and hand `write` what the
/// stream is to hold of it, in order. What one call hands over is written
/// together, with no other line of the stream between: a chunk as it
/// comes, and the output's end as one block, behind the word of what was
/// left out. An operation's two outputs end together, and their ends
/// written a line each in turn would read as the order they were printed
/// in.
///
/// Why bytes and not `lines()`: ANSI escape sequences, such as color and
/// cursor moves, must reach the consumer as they were printed, so that it
/// can render them through a terminal emulator.
///
/// What is read is cut at a `\r` or a `\n`, whichever comes first, which
/// the chunk holds. A `\r\n` pair is two chunks, `b"...\r"` then `b"\n"`,
/// which a terminal emulator draws the same. The `\r` is what lets a
/// progress bar that redraws its line reach a watcher as it moves.
///
/// Each chunk is redacted as text: a byte that is no UTF-8 is written as
/// U+FFFD. No cut hides a secret: at each one, a line end as a cut by
/// length, the reader holds back what may be the start of a secret, see
/// [`cut`]. A secret with no line end in it holds nothing back at a line
/// end. So only the last bytes of a line that may be the start of a
/// secret of two lines or more are held back.
///
/// A line is one chunk all the same. The start of such a line waits with
/// its end, redacted, and both are written together: at the first line
/// end or cut by length that lets any of what was held back through, or
/// at the output's end. So a chunk holds a line end only as its last byte, and a
/// chunk with none is written only at a cut by length or at the output's
/// end. A line that waits is cut by length too, once it is as long as
/// [`OutputBound::chunk`]: where every line end is within a secret, the
/// output redacted is one line with no end.
///
/// The pipe is read to its end whatever the bound, so the command never
/// waits on a pipe nobody reads.
pub(crate) async fn read_output<R, W>(
    reader: R,
    redactor: &Redactor,
    bound: OutputBound,
    mut write: W,
) -> Result<(), ApplyError>
where
    R: AsyncRead + Unpin,
    W: AsyncFnMut(Vec<Written>) -> Result<(), ApplyError>,
{
    let mut reader = BufReader::new(reader);
    let mut kept = Kept::new(bound);
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    // How many bytes `buf` opens with that are within a secret already,
    // of what the cut before held back.
    let mut within = 0;
    // The start of a line that waits for its end, redacted: what a cut at
    // a line end let through of a line whose last bytes it held back. It
    // is never read by the redactor again.
    let mut line: Vec<u8> = Vec::new();
    loop {
        let end = read_chunk(&mut reader, &mut buf, bound.chunk)
            .await
            .map_err(ApplyError::ReadOperationStdio)?;
        let through = if end == ChunkEnd::Output {
            redactor
                .redact_the_rest(&String::from_utf8_lossy(&buf), within)
                .into_bytes()
        } else {
            cut(&mut buf, &mut within, redactor)
        };
        line.extend_from_slice(&through);
        // The lines that are whole are written at every cut. The line
        // after them waits for its end. It is written without one at the
        // output's end, at a cut by length that let some of it through,
        // and once it is as long as a chunk may be read.
        let whole = line.iter().rposition(is_line_end).map_or(0, |at| at + 1);
        let waits_on = match end {
            ChunkEnd::Output => false,
            ChunkEnd::Length if !through.is_empty() => false,
            ChunkEnd::Line | ChunkEnd::Length => line.len() - whole < bound.chunk,
        };
        let ready = if waits_on { whole } else { line.len() };
        let waits = line.split_off(ready);
        for chunk in line.split_inclusive(is_line_end) {
            if let Some(written) = kept.take(chunk.to_vec()) {
                write(vec![written]).await?;
            }
        }
        line = waits;
        debug_assert!(
            line.len() < bound.chunk && !line.iter().any(is_line_end),
            "{} bytes of a line wait, under a bound of {}",
            line.len(),
            bound.chunk
        );
        if end == ChunkEnd::Output {
            break;
        }
    }
    let end = kept.end();
    if !end.is_empty() {
        write(end).await?;
    }
    Ok(())
}

/// Read one of an operation's pipes to its end and keep none of it, for
/// an operation whose output the stream does not hold
/// ([`Printed::Withheld`](lusid_operation::Printed::Withheld)). The pipe
/// is read all the same, so the command never waits on a pipe nobody
/// reads.
pub(crate) async fn read_and_drop<R>(mut reader: R) -> Result<(), ApplyError>
where
    R: AsyncRead + Unpin,
{
    tokio::io::copy(&mut reader, &mut tokio::io::sink())
        .await
        .map(|_| ())
        .map_err(ApplyError::ReadOperationStdio)
}

/// Whether `byte` ends a line of an output: a `\r` or a `\n`.
fn is_line_end(byte: &u8) -> bool {
    matches!(byte, b'\r' | b'\n')
}

/// Where a read of one chunk ended.
#[derive(Debug, PartialEq, Eq)]
enum ChunkEnd {
    /// At a `\r` or a `\n`, which the chunk holds.
    Line,

    /// At the most bytes a read takes, with no `\r` and no `\n`.
    Length,

    /// At the output's end. The chunk holds what came before it, which
    /// may be nothing.
    Output,
}

/// Read bytes from `reader` onto the end of `buf` until the first `\r` or
/// `\n`, which is read too, the output's end, or `most` bytes, whichever
/// comes first. So `buf` grows by `most` at most, however long a line is.
async fn read_chunk<R>(reader: &mut R, buf: &mut Vec<u8>, most: usize) -> std::io::Result<ChunkEnd>
where
    R: AsyncBufRead + Unpin,
{
    let mut room = most;
    while room > 0 {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(ChunkEnd::Output);
        }
        let available = &available[..available.len().min(room)];
        match available.iter().position(is_line_end) {
            None => {
                let n = available.len();
                buf.extend_from_slice(available);
                reader.consume(n);
                room -= n;
            }
            Some(i) => {
                buf.extend_from_slice(&available[..=i]);
                reader.consume(i + 1);
                return Ok(ChunkEnd::Line);
            }
        }
    }
    Ok(ChunkEnd::Length)
}

/// Take the chunk to write out of `buf`, which was cut at a line end or
/// by length, and leave in `buf` what is held back to open the next chunk.
///
/// A cut by length falls anywhere, and a line end falls inside a secret
/// of two lines. So an unfinished UTF-8 character at the end is held
/// back, and of the text before it what may be the start of a secret, or
/// is a secret the cut would hide ([`Redactor::redact_to_a_cut`]). The
/// next chunk opens with what was held back, so a secret that lies across
/// the cut is whole there, and the cut writes no U+FFFD of its own.
///
/// `within` counts the bytes `buf` opens with that are within a secret
/// which started before the last cut, and is set for this one.
///
/// What is held back is shorter than the longest secret and three bytes
/// of a character, so `buf` stays under that and one read, however long
/// the line. Where all of `buf` is held back, the chunk is empty and the
/// next read goes on from it.
//
// Note(cc): a cut by length may fall inside an escape sequence, whose
// rest a terminal emulator then draws as text. A line of 8 KiB that
// holds one is rare, and holding the sequence back needs a parser of
// every kind of sequence here. The trigger is a real command whose
// output is drawn wrong.
fn cut(buf: &mut Vec<u8>, within: &mut usize, redactor: &Redactor) -> Vec<u8> {
    let unfinished = buf.split_off(buf.len() - unfinished_char(buf));
    let text = String::from_utf8_lossy(buf);
    let (chunk, held_back, still_within) = redactor.redact_to_a_cut(&text, *within);
    *within = still_within;
    let mut next = held_back.as_bytes().to_vec();
    next.extend_from_slice(&unfinished);
    *buf = next;
    chunk.into_bytes()
}

/// How many bytes at the end of `bytes` are the start of a UTF-8
/// character whose rest is not there.
fn unfinished_char(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let byte = bytes[bytes.len() - back];
        let needs = match byte {
            0x80..=0xBF => continue,
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xFF => 4,
            _ => 1,
        };
        return if needs > back { back } else { 0 };
    }
    0
}

/// What is kept of one output: how much of the head is left, and the
/// chunks of its end.
struct Kept {
    bound: OutputBound,

    /// What the chunks written as they come may still count.
    head_left: usize,

    /// Whether a chunk has come that the head had no room for. Every chunk
    /// from that one on is kept in `tail` or dropped, so that the stream
    /// holds the output's chunks in the order they came.
    cut: bool,

    /// The newest chunks past the head, oldest first.
    tail: VecDeque<Vec<u8>>,

    /// What the chunks of `tail` count together.
    tail_counts: usize,

    dropped_chunks: u64,
    dropped_bytes: u64,
}

impl Kept {
    fn new(bound: OutputBound) -> Self {
        Self {
            bound,
            head_left: bound.head,
            cut: false,
            tail: VecDeque::new(),
            tail_counts: 0,
            dropped_chunks: 0,
            dropped_bytes: 0,
        }
    }

    /// Take the next chunk of the output, and return what the stream is to
    /// write now: the chunk itself while the head has room, and the word
    /// of the cut at the first chunk it has none for.
    fn take(&mut self, chunk: Vec<u8>) -> Option<Written> {
        let counts = chunk.len() + CHUNK_CHARGE;
        if !self.cut && counts <= self.head_left {
            self.head_left -= counts;
            return Some(Written::Chunk(chunk));
        }
        let first = !self.cut;
        self.cut = true;
        self.tail.push_back(chunk);
        self.tail_counts += counts;
        while self.tail_counts > self.bound.tail {
            let Some(oldest) = self.tail.pop_front() else {
                break;
            };
            self.tail_counts -= oldest.len() + CHUNK_CHARGE;
            self.dropped_chunks += 1;
            self.dropped_bytes += oldest.len() as u64;
        }
        first.then_some(Written::Cut)
    }

    /// The output has ended: what the stream is to write of what was kept
    /// past the head. Nothing, for an output the head held whole.
    fn end(self) -> Vec<Written> {
        if !self.cut {
            return Vec::new();
        }
        let left_out = Written::LeftOut {
            chunks: self.dropped_chunks,
            bytes: self.dropped_bytes,
        };
        std::iter::once(left_out)
            .chain(self.tail.into_iter().map(Written::Chunk))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::redactor_of;

    /// Everything [`read_output`] writes of `input`, in order.
    async fn written(input: &[u8], redactor: &Redactor, bound: OutputBound) -> Vec<Written> {
        let mut all = Vec::new();
        read_output(input, redactor, bound, async |written| {
            all.extend(written);
            Ok(())
        })
        .await
        .expect("read the output");
        all
    }

    fn chunk(text: &str) -> Written {
        Written::Chunk(text.as_bytes().to_vec())
    }

    /// A bound under which a chunk of two bytes counts 130, so the head
    /// has room for two such chunks and the tail for two.
    const SMALL: OutputBound = OutputBound {
        chunk: 16,
        head: 300,
        tail: 300,
    };

    #[tokio::test]
    async fn an_output_within_the_bound_is_written_whole_with_no_word_of_a_cut() {
        let all = written(b"a\nb\r", &Redactor::empty(), SMALL).await;
        assert_eq!(all, vec![chunk("a\n"), chunk("b\r")]);
    }

    #[tokio::test]
    async fn an_output_past_the_bound_keeps_its_start_and_its_end_and_says_how_much_was_left_out() {
        let all = written(b"a\nb\nc\nd\ne\nf\n", &Redactor::empty(), SMALL).await;
        assert_eq!(
            all,
            vec![
                chunk("a\n"),
                chunk("b\n"),
                Written::Cut,
                Written::LeftOut {
                    chunks: 2,
                    bytes: 4
                },
                chunk("e\n"),
                chunk("f\n"),
            ]
        );
    }

    /// The stream writes what one call hands over with no other line
    /// between. A chunk of the start and the word of the cut are each a
    /// call of their own, as they come, and the output's end is one call:
    /// the word of what was left out, then every chunk kept.
    #[tokio::test]
    async fn the_end_of_a_cut_output_is_handed_over_in_one_call() {
        let mut calls = Vec::new();
        read_output(
            b"a\nb\nc\nd\ne\nf\n".as_slice(),
            &Redactor::empty(),
            SMALL,
            async |written| {
                calls.push(written);
                Ok(())
            },
        )
        .await
        .expect("read the output");
        assert_eq!(
            calls,
            vec![
                vec![chunk("a\n")],
                vec![chunk("b\n")],
                vec![Written::Cut],
                vec![
                    Written::LeftOut {
                        chunks: 2,
                        bytes: 4
                    },
                    chunk("e\n"),
                    chunk("f\n"),
                ],
            ]
        );
    }

    /// The word of the cut is written at the first chunk the head has no
    /// room for, before the stream knows how the output ends. So an output
    /// whose rest the tail holds whole is cut, and nothing of it left out.
    #[tokio::test]
    async fn an_output_whose_end_the_tail_holds_whole_is_cut_with_nothing_left_out() {
        let all = written(b"a\nb\nc\n", &Redactor::empty(), SMALL).await;
        assert_eq!(
            all,
            vec![
                chunk("a\n"),
                chunk("b\n"),
                Written::Cut,
                Written::LeftOut {
                    chunks: 0,
                    bytes: 0
                },
                chunk("c\n"),
            ]
        );
    }

    /// 3,000,000 bytes with no line end, under the bound of every run. A
    /// chunk of 8,192 bytes counts 8,320, so the head of 1 MiB takes 126
    /// chunks. 367 chunks come in all, the last of 1,728 bytes, and the
    /// tail of 256 KiB keeps that one and the 31 before it. So 209 whole
    /// chunks are left out.
    #[tokio::test]
    async fn an_output_with_no_line_end_is_cut_into_chunks_and_bounded_as_any_other() {
        let input = vec![b'x'; 3_000_000];
        let all = written(&input, &Redactor::empty(), OUTPUT_BOUND).await;

        let lengths = |written: &[Written]| -> Vec<usize> {
            written
                .iter()
                .map(|written| match written {
                    Written::Chunk(chunk) => chunk.len(),
                    other => panic!("{other:?} among the chunks"),
                })
                .collect()
        };
        assert_eq!(lengths(&all[..126]), vec![8192; 126]);
        assert_eq!(all[126], Written::Cut);
        assert_eq!(
            all[127],
            Written::LeftOut {
                chunks: 209,
                bytes: 1_712_128
            }
        );
        let mut end = vec![8192; 31];
        end.push(1728);
        assert_eq!(lengths(&all[128..]), end);
    }

    /// A line with no end that is a run of one secret, which overlaps
    /// itself: a secret lies across every place in it. What each cut by
    /// length holds back stays under the secret, so the buffer is that
    /// and one read, however long the line.
    #[test]
    fn what_a_cut_by_length_holds_back_stays_bounded_however_long_the_line() {
        let redactor = redactor_of(&["xxxxxxxx"]);
        let mut buf = Vec::new();
        let mut within = 0;
        for _ in 0..100 {
            buf.extend_from_slice(&[b'x'; 8192]);
            cut(&mut buf, &mut within, &redactor);
            assert!(buf.len() < 8, "{} bytes held back", buf.len());
        }
    }

    #[tokio::test]
    async fn a_read_of_one_chunk_takes_no_more_than_its_bound_of_a_line_with_no_end() {
        let input = vec![b'x'; 3_000_000];
        let mut reader = BufReader::new(input.as_slice());
        let mut buf = Vec::new();
        let mut read = 0;
        loop {
            buf.clear();
            let end = read_chunk(&mut reader, &mut buf, OUTPUT_BOUND.chunk)
                .await
                .expect("read a chunk");
            assert!(buf.len() <= 8192, "a buffer of {} bytes", buf.len());
            read += buf.len();
            if end == ChunkEnd::Output {
                break;
            }
            assert_eq!(end, ChunkEnd::Length);
        }
        assert_eq!(read, 3_000_000);
    }

    /// The cut by length falls after `supers`, inside the secret. That end
    /// is held back, and the secret is whole in the next chunk.
    #[tokio::test]
    async fn a_secret_that_lies_across_a_cut_by_length_is_redacted() {
        let redactor = redactor_of(&["supersecretvalue"]);
        let all = written(b"0123456789supersecretvaluetail", &redactor, SMALL).await;
        assert_eq!(all, vec![chunk("0123456789"), chunk("<redacted>tail")]);
    }

    /// A secret of 40 bytes under a chunk of 16: the second read holds
    /// nothing but the secret's start, so it writes no chunk, and the
    /// third holds the secret whole.
    #[tokio::test]
    async fn a_secret_longer_than_a_chunk_is_redacted() {
        let secret = "0123456789abcdefghijklmnopqrstuvwxyzABCD";
        let redactor = redactor_of(&[secret]);
        let all = written(format!("xy{secret}z").as_bytes(), &redactor, SMALL).await;
        assert_eq!(all, vec![chunk("xy"), chunk("<redacted>z")]);
    }

    /// Two secrets, the first of which holds the second: a key's id, and
    /// the id with its key. The cut by length falls after the id and
    /// inside the key. Replacing the id there would leave nothing that
    /// starts the longer secret, and the key would follow in the clear.
    #[tokio::test]
    async fn a_secret_that_holds_another_and_lies_across_a_cut_by_length_is_redacted() {
        let id = "AKIAIOSFODNN7EXAMPLE";
        let both = format!("{id}:wJalrXUtnFEMIK7MDENGbPxRfiCYKEY");
        let redactor = redactor_of(&[id, &both]);
        let all = written(format!("xxxxxx{both}\n").as_bytes(), &redactor, SMALL).await;
        assert_eq!(all, vec![chunk("xxxxxx"), chunk("<redacted>\n")]);
    }

    /// The end of `abcdefghij12` may begin `j12zzzzz`, and the cut by
    /// length falls right after the first. Holding back its last three
    /// bytes alone would write the first without them.
    #[tokio::test]
    async fn a_secret_whose_end_may_begin_another_is_redacted_at_a_cut_by_length() {
        let redactor = redactor_of(&["abcdefghij12", "j12zzzzz"]);
        let all = written(b"xxxxabcdefghij12 and more", &redactor, SMALL).await;
        let text: Vec<u8> = all
            .into_iter()
            .flat_map(|written| match written {
                Written::Chunk(chunk) => chunk,
                other => panic!("{other:?} in an output within the bound"),
            })
            .collect();
        assert_eq!(String::from_utf8_lossy(&text), "xxxx<redacted> and more");
    }

    #[tokio::test]
    async fn what_a_cut_held_back_is_written_where_it_was_no_secret() {
        let redactor = redactor_of(&["supersecretvalue"]);
        let all = written(b"0123456789supersonic", &redactor, SMALL).await;
        assert_eq!(all, vec![chunk("0123456789"), chunk("supersonic")]);
    }

    /// The cut by length falls between the two bytes of `é`.
    #[tokio::test]
    async fn a_character_that_lies_across_a_cut_by_length_is_written_whole() {
        let all = written("aaaaaaaaaaaaaaaéb".as_bytes(), &Redactor::empty(), SMALL).await;
        assert_eq!(all, vec![chunk("aaaaaaaaaaaaaaa"), chunk("éb")]);
    }

    /// The first line of the secret ends a chunk, and is held back until
    /// the second has come.
    #[tokio::test]
    async fn a_secret_of_two_lines_is_in_no_chunk() {
        let redactor = redactor_of(&["first-half\nsecond-half"]);
        let all = written(
            b"key:\nfirst-half\nsecond-half\nend\n",
            &redactor,
            OUTPUT_BOUND,
        )
        .await;
        assert_eq!(
            all,
            vec![chunk("key:\n"), chunk("<redacted>\n"), chunk("end\n")]
        );
    }

    #[tokio::test]
    async fn a_line_held_back_as_the_start_of_a_secret_is_written_where_it_was_none() {
        let redactor = redactor_of(&["first-half\nsecond-half"]);
        let all = written(b"first-half\nsecond\rfirst-half\n", &redactor, OUTPUT_BOUND).await;
        assert_eq!(
            all,
            vec![
                chunk("first-half\n"),
                chunk("second\r"),
                chunk("first-half\n")
            ]
        );
    }

    /// A JSON credential starts with `{` and a line end, so every line
    /// that ends in `{` may be its start. The line waits whole for the
    /// bytes that say which it was, and is one chunk either way.
    #[tokio::test]
    async fn a_line_whose_end_may_start_a_secret_of_two_lines_is_one_chunk() {
        let redactor = redactor_of(&["{\n\"k\": 1\n}"]);

        let none = written(b"fn main() {\n    body\n}\n", &redactor, OUTPUT_BOUND).await;
        assert_eq!(
            none,
            vec![chunk("fn main() {\n"), chunk("    body\n"), chunk("}\n")]
        );

        let came = written(b"key = {\n\"k\": 1\n}\nend\n", &redactor, OUTPUT_BOUND).await;
        assert_eq!(came, vec![chunk("key = <redacted>\n"), chunk("end\n")]);
    }

    /// Each part with how many chunks the stream holds before it is
    /// read. The line that ends in `{` is written with the line after it,
    /// and no part of it before.
    #[tokio::test]
    async fn a_line_that_waits_for_its_end_is_written_with_the_next_line() {
        let redactor = redactor_of(&["{\n\"k\": 1\n}"]);
        let parts: &[(&[u8], usize)] = &[
            (b"start\n", 0),
            (b"fn main() {\n", 1),
            (b"    body\n", 1),
            (b"}", 3),
        ];
        let seen = std::cell::Cell::new(0);
        let mut all = Vec::new();
        let reader = InParts {
            parts: parts.iter(),
            seen: &seen,
        };
        read_output(reader, &redactor, OUTPUT_BOUND, async |written| {
            seen.set(seen.get() + written.len());
            all.extend(written);
            Ok(())
        })
        .await
        .expect("read the output");
        assert_eq!(
            all,
            vec![
                chunk("start\n"),
                chunk("fn main() {\n"),
                chunk("    body\n"),
                chunk("}"),
            ]
        );
    }

    /// Each line ends inside the secret `a\na`, so the output redacted
    /// whole is one line with no end: `x <redacted> x <redacted> ...`.
    /// The line that waits is cut by length as any other, so what the
    /// worker holds of it stays under a chunk's bound.
    #[tokio::test]
    async fn a_line_that_waits_for_an_end_that_never_comes_is_cut_by_length() {
        let redactor = redactor_of(&["a\na"]);
        let input = format!("x a\n{}", "a x a\n".repeat(50));
        let bound = OutputBound {
            chunk: 16,
            ..OUTPUT_BOUND
        };
        let all = written(input.as_bytes(), &redactor, bound).await;

        let chunks = chunks_of(all);
        let (last, cut_by_length) = chunks.split_last().expect("a chunk");
        assert!(cut_by_length.len() > 1, "{cut_by_length:?}");
        for chunk in cut_by_length {
            // The bound, and under it what one cut adds: a held-back part
            // and a line, redacted.
            assert!((16..32).contains(&chunk.len()), "{} bytes", chunk.len());
        }
        assert!(last.len() < 32, "{} bytes", last.len());
        let text = String::from_utf8(chunks.concat()).expect("text");
        assert_eq!(text, format!("x {}a\n", "<redacted> x ".repeat(50)));
    }

    /// A secret longer than a chunk may be read: the cut by length falls
    /// inside it and lets nothing through, so the line that waits goes on
    /// waiting, where the secret did follow and where it did not.
    #[tokio::test]
    async fn a_line_that_waits_is_not_written_by_a_cut_by_length_that_lets_nothing_through() {
        let secret = format!("{{\n{}", "S".repeat(40));
        let redactor = redactor_of(&[&secret]);
        let bound = OutputBound {
            chunk: 16,
            ..OUTPUT_BOUND
        };

        let came = written(format!("key = {secret}\n").as_bytes(), &redactor, bound).await;
        assert_eq!(came, vec![chunk("key = <redacted>\n")]);

        let none = format!("key = {{\n{}T\n", "S".repeat(30));
        let none = written(none.as_bytes(), &redactor, bound).await;
        assert_eq!(
            none,
            vec![
                chunk("key = {\n"),
                chunk("SSSSSSSSSSSSSSSSSSSSSSSSSSSSSST\n")
            ]
        );
    }

    /// The chunks of an output within the bound.
    fn chunks_of(all: Vec<Written>) -> Vec<Vec<u8>> {
        all.into_iter()
            .map(|written| match written {
                Written::Chunk(chunk) => chunk,
                other => panic!("{other:?} in an output within the bound"),
            })
            .collect()
    }

    /// Numbers that look random and are the same in every run, so a red
    /// run is red again.
    struct Xorshift(u64);

    impl Xorshift {
        /// A number under `n`.
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }

        /// Up to `most` bytes of an alphabet in which secrets are found
        /// often, and overlap, hold one another and lie across line ends.
        fn text(&mut self, most: usize) -> String {
            let len = self.below(most + 1);
            (0..len)
                .map(|_| ['x', 'y', '\n', '\r'][self.below(4)])
                .collect()
        }
    }

    /// An output a part to a read, whatever was written of the parts
    /// before.
    struct Parts<'a>(std::vec::IntoIter<&'a [u8]>);

    impl AsyncRead for Parts<'_> {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if let Some(part) = self.0.next() {
                buf.put_slice(part);
            }
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// `text` with each run of placeholders as one. Two secrets side by
    /// side are one placeholder in a text redacted whole, and two where a
    /// cut fell between them.
    fn placeholders_as_one(mut text: String) -> String {
        while text.contains("<redacted><redacted>") {
            text = text.replace("<redacted><redacted>", "<redacted>");
        }
        text
    }

    /// 20,000 outputs of up to 48 bytes, each with one to four secrets of
    /// up to 6 bytes, handed to the reader in parts of 1 to 7 bytes. Half
    /// are read under a chunk's bound of 1 to 7 bytes, so cuts by length
    /// fall everywhere, and half under one no line reaches. There every
    /// chunk but the last ends at a line end. The reader reads on across
    /// the parts, so they are to change nothing.
    #[tokio::test]
    async fn random_outputs_read_in_parts_are_redacted_whole_and_cut_at_their_line_ends() {
        let mut random = Xorshift(0x9E37_79B9_7F4A_7C15);
        for case in 0..20_000 {
            let secrets: Vec<String> = (0..1 + random.below(4)).map(|_| random.text(6)).collect();
            let secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
            let redactor = redactor_of(&secrets);
            let output = random.text(48);
            let no_cut_by_length = case % 2 == 0;
            let bound = OutputBound {
                chunk: if no_cut_by_length {
                    1024
                } else {
                    1 + random.below(7)
                },
                ..OUTPUT_BOUND
            };

            let mut rest = output.as_bytes();
            let mut parts: Vec<&[u8]> = Vec::new();
            while !rest.is_empty() {
                let (part, after) = rest.split_at((1 + random.below(7)).min(rest.len()));
                parts.push(part);
                rest = after;
            }
            let mut all = Vec::new();
            read_output(
                Parts(parts.into_iter()),
                &redactor,
                bound,
                async |written| {
                    all.extend(written);
                    Ok(())
                },
            )
            .await
            .expect("read the output");
            let chunks = chunks_of(all);
            let told = || format!("case {case}: {output:?} with {secrets:?} gave {chunks:?}");

            for (n, chunk) in chunks.iter().enumerate() {
                let (last, before) = chunk.split_last().expect("no empty chunk");
                assert!(!before.iter().any(is_line_end), "{}", told());
                if no_cut_by_length && n + 1 < chunks.len() {
                    assert!(is_line_end(last), "{}", told());
                }
            }
            assert_eq!(
                placeholders_as_one(String::from_utf8(chunks.concat()).expect("text")),
                placeholders_as_one(redactor.redact(&output)),
                "{}",
                told()
            );
        }
    }

    #[tokio::test]
    async fn a_secret_under_eight_bytes_is_in_no_chunk() {
        let redactor = redactor_of(&["hunter2", "7"]);
        let all = written(b"pw=hunter2; port 8787\n", &redactor, OUTPUT_BOUND).await;
        assert_eq!(
            all,
            vec![chunk("pw=<redacted>; port 8<redacted>8<redacted>\n")]
        );
    }

    /// The secret as an editor leaves it, with a last newline, where a
    /// command prints it with something else after it.
    #[tokio::test]
    async fn a_secret_sealed_with_a_last_newline_is_redacted_in_the_middle_of_a_line() {
        let redactor = redactor_of(&["hunter2hunter2\n"]);
        let all = written(
            b"Authorization: Bearer hunter2hunter2\rpassword=hunter2hunter2;\nhunter2hunter2\n",
            &redactor,
            OUTPUT_BOUND,
        )
        .await;
        assert_eq!(
            all,
            vec![
                chunk("Authorization: Bearer <redacted>\r"),
                chunk("password=<redacted>;\n"),
                chunk("<redacted>\n"),
            ]
        );
    }

    /// An output as a pipe gives it: one part to a read, and the next
    /// only once `seen` says how many chunks were written of the parts
    /// before.
    struct InParts<'a> {
        parts: std::slice::Iter<'a, (&'a [u8], usize)>,
        seen: &'a std::cell::Cell<usize>,
    }

    impl AsyncRead for InParts<'_> {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if let Some((part, written_before)) = self.parts.next() {
                assert_eq!(self.seen.get(), *written_before, "before {part:?}");
                buf.put_slice(part);
            }
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// Each part with how many chunks the stream holds before it is
    /// read. A progress bar's `\r` ends no secret's start, so each of its
    /// chunks is written before the next is read. The one line that is
    /// late is the one that may be the start of the secret of two lines,
    /// until the bytes after it say it was none.
    #[tokio::test]
    async fn an_output_with_no_secret_passes_byte_for_byte_and_a_progress_bar_reaches_the_stream_as_it_moves()
     {
        let redactor = redactor_of(&["first-half\nsecond-half", "hunter2\n"]);
        let parts: &[(&[u8], usize)] = &[
            (b"\x1b[32m 10%\r", 0),
            (b" 50% \xc3\xa9\r", 1),
            (b"100% hunter\r", 2),
            (b"\n", 3),
            (b"first-half\n", 4),
            (b"second\n", 4),
            (b"done", 6),
        ];
        let seen = std::cell::Cell::new(0);
        let mut all = Vec::new();
        let reader = InParts {
            parts: parts.iter(),
            seen: &seen,
        };
        read_output(reader, &redactor, OUTPUT_BOUND, async |written| {
            seen.set(seen.get() + written.len());
            all.extend(written);
            Ok(())
        })
        .await
        .expect("read the output");

        assert_eq!(seen.get(), 7);
        let input: Vec<u8> = parts.iter().flat_map(|(part, _)| part.to_vec()).collect();
        let output: Vec<u8> = all
            .into_iter()
            .flat_map(|written| match written {
                Written::Chunk(chunk) => chunk,
                other => panic!("{other:?} in an output within the bound"),
            })
            .collect();
        assert_eq!(output, input);
    }

    /// Every chunk [`read_chunk`] gives of `input`, with no bound on a
    /// chunk's length. The output's end gives what came after the last
    /// terminator as a chunk of its own, and nothing where nothing did.
    async fn drain_chunks(input: &[u8]) -> Vec<Vec<u8>> {
        let mut reader = BufReader::new(input);
        let mut chunks = Vec::new();
        loop {
            let mut buf = Vec::new();
            let end = read_chunk(&mut reader, &mut buf, usize::MAX).await.unwrap();
            if !buf.is_empty() {
                chunks.push(buf);
            }
            if end == ChunkEnd::Output {
                break;
            }
        }
        chunks
    }

    #[tokio::test]
    async fn read_chunk_splits_on_lf() {
        let chunks = drain_chunks(b"hello\nworld\n").await;
        assert_eq!(chunks, vec![b"hello\n".to_vec(), b"world\n".to_vec()]);
    }

    #[tokio::test]
    async fn read_chunk_splits_on_bare_cr() {
        let chunks = drain_chunks(b"hello\rworld\r").await;
        assert_eq!(chunks, vec![b"hello\r".to_vec(), b"world\r".to_vec()]);
    }

    #[tokio::test]
    async fn read_chunk_treats_crlf_as_two_chunks() {
        // CR and LF are independent delimiters; CRLF input ships as
        // `b"...\r"` then `b"\n"`. vt100 on the consumer reconstructs
        // identical screen state.
        let chunks = drain_chunks(b"hello\r\nworld\r\n").await;
        assert_eq!(
            chunks,
            vec![
                b"hello\r".to_vec(),
                b"\n".to_vec(),
                b"world\r".to_vec(),
                b"\n".to_vec(),
            ],
        );
    }

    #[tokio::test]
    async fn read_chunk_mixed_delimiters() {
        let chunks = drain_chunks(b"a\rb\nc\r\nd").await;
        assert_eq!(
            chunks,
            vec![
                b"a\r".to_vec(),
                b"b\n".to_vec(),
                b"c\r".to_vec(),
                b"\n".to_vec(),
                b"d".to_vec(),
            ],
        );
    }

    #[tokio::test]
    async fn read_chunk_eof_tail_without_terminator() {
        let chunks = drain_chunks(b"hello").await;
        assert_eq!(chunks, vec![b"hello".to_vec()]);
    }

    #[tokio::test]
    async fn read_chunk_empty_input_yields_no_chunks() {
        let chunks = drain_chunks(b"").await;
        assert!(chunks.is_empty());
    }
}
