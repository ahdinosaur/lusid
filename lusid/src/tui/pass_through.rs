//! The stream as a program reads it, under `--json`: the worker's stdout is
//! passed on to `lusid`'s stdout line by line, and the worker's stderr to
//! `lusid`'s stderr. Nothing is drawn and nothing is folded, so `lusid`
//! adds no line of its own to either.
//!
//! A line of the stream is read before it is passed on, through the reader
//! the renderers use, [`StreamReader`]. So a stream of a version this
//! `lusid` does not know is refused before a line of it is written, and
//! stdout holds only lines that read as events. A line that does is passed
//! on as the bytes the worker wrote.

use std::future::Future;
use std::io;
use std::pin::Pin;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use lusid_apply::{Gone, reader_gone};
use lusid_apply_stdio::{RunEnding, StreamReader};

use super::TuiError;

/// Where a worker's stream is passed on to: a writer, which says when
/// whoever reads it has gone.
pub trait PassedTo: AsyncWrite + Unpin {
    /// Resolves once the reader of what is written here has gone, with the
    /// failure a write would then meet. A writer inside `lusid`, as a
    /// buffer, has no reader that goes, and says so with [`Gone::never`].
    fn reader_gone(&self) -> Gone;
}

impl PassedTo for tokio::io::Stdout {
    fn reader_gone(&self) -> Gone {
        reader_gone(io::stdout())
    }
}

impl PassedTo for tokio::io::Sink {
    fn reader_gone(&self) -> Gone {
        Gone::never()
    }
}

impl PassedTo for Vec<u8> {
    fn reader_gone(&self) -> Gone {
        Gone::never()
    }
}

impl<To: PassedTo + ?Sized> PassedTo for &mut To {
    fn reader_gone(&self) -> Gone {
        (**self).reader_gone()
    }
}

/// Pass a worker's streams through: each event of `stdout` to `out` and
/// each line of `stderr` to `err`, as it arrives. Returns once both streams
/// have ended and `wait` has resolved: with the failure `wait` gave, if
/// any, and else with the reader's refusal of a stream that ended with no
/// final event.
///
/// A worker that failed still has both streams passed on to their end, so a
/// reader gets the final event that says why. A line that is refused, or
/// that cannot be read or written, ends the run at once, without waiting
/// for the worker: with nowhere to write its stream, it may never end. So
/// does a reader of `out` that goes before the final event is passed on,
/// whether or not a line is there to write: a run may write none for as
/// long as a command takes.
///
/// `stdin` mirrors [`super::tui`]'s parameter. It is held open to the end
/// and never written, so a worker that asks for an answer waits. The CLI
/// starts no apply under `--json` without `--yes`.
pub async fn pass_through<Stdin, Stdout, Stderr, Wait, WaitError, Out, Err>(
    _stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
    out: Out,
    err: Err,
) -> Result<(), TuiError>
where
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Wait: Future<Output = Result<(), WaitError>>,
    WaitError: Into<TuiError>,
    Out: PassedTo,
    Err: AsyncWrite + Unpin,
{
    let streams = async {
        // The ending of a run that is watched live is not read from here.
        let mut shown = None;
        let events = pass_events(stdout, out, StreamReader::new(), &mut shown);
        let (reader, ()) = tokio::try_join!(events, async {
            pass_lines(stderr, err).await.map_err(TuiError::PassStderr)
        })?;
        Ok(reader)
    };
    to_the_end(streams, wait).await
}

/// As [`pass_through`], over the record of a run, which a worker in its
/// reading mode writes on `stdout`, each line read by `reader`: from a
/// point, with the version ahead of it, or a part of the record, and where
/// the worker follows the run, each line as the run writes it. `shown` is
/// set to how the run ended, which the final event says, as soon as that
/// event is passed on: whatever comes after, the reader of `out` was told
/// the run's end.
///
/// A record that ends with no final event is no failed read: where the
/// worker that read it ended cleanly, this returns `Ok` with `shown` left
/// as `None`, and its caller knows what a run with no final event is.
/// Where that worker failed, its failure is returned.
// One more than `pass_through` takes: where the run's ending is put as
// soon as it is shown, for a caller that drops this future before its end,
// as on a signal.
#[allow(clippy::too_many_arguments)]
pub async fn pass_record_through<Stdin, Stdout, Stderr, Wait, WaitError, Out, Err>(
    _stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
    out: Out,
    err: Err,
    reader: StreamReader,
    shown: &mut Option<RunEnding>,
) -> Result<(), TuiError>
where
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Wait: Future<Output = Result<(), WaitError>>,
    WaitError: Into<TuiError>,
    Out: PassedTo,
    Err: AsyncWrite + Unpin,
{
    let streams = async {
        let events = pass_events(stdout, out, reader, shown);
        let (reader, ()) = tokio::try_join!(events, async {
            pass_lines(stderr, err).await.map_err(TuiError::PassStderr)
        })?;
        Ok(reader)
    };
    to_the_worker_s_end(streams, wait).await?;
    Ok(())
}

/// Drive `streams`, which reads a worker's two streams to their end, and
/// `wait`, which resolves with how the worker ended, until both are done.
/// Returns the failure `wait` gave, if any, and else the refusal of the
/// reader `streams` returned, for a stream that ended with no final event.
/// A `streams` that fails ends the run at once, without waiting for the
/// worker.
pub(super) async fn to_the_end<Streams, Wait, WaitError>(
    streams: Streams,
    wait: Pin<Box<Wait>>,
) -> Result<(), TuiError>
where
    Streams: Future<Output = Result<StreamReader, TuiError>>,
    Wait: Future<Output = Result<(), WaitError>>,
    WaitError: Into<TuiError>,
{
    to_the_worker_s_end(streams, wait).await?.end()?;
    Ok(())
}

/// As [`to_the_end`], but that it returns the reader once the worker has
/// ended cleanly, whatever the stream's last line was: for a caller that
/// says itself what a stream with no final event is.
async fn to_the_worker_s_end<Streams, Wait, WaitError>(
    streams: Streams,
    mut wait: Pin<Box<Wait>>,
) -> Result<StreamReader, TuiError>
where
    Streams: Future<Output = Result<StreamReader, TuiError>>,
    Wait: Future<Output = Result<(), WaitError>>,
    WaitError: Into<TuiError>,
{
    tokio::pin!(streams);

    // unbiased: either order gives the same result. A stream that fails
    // ends the run in both arms, and otherwise each arm goes on to await
    // the other future.
    let (reader, waited) = tokio::select! {
        read = &mut streams => (read?, wait.await),
        waited = &mut wait => (streams.await?, waited),
    };
    // The worker's own failure comes first: it holds the exit code, and a
    // worker that failed is why its stream has no final event.
    waited.map_err(Into::into)?;
    Ok(reader)
}

/// Pass the worker's stream on from `from` to `to`, a line at a time, to
/// the end of `from`. Each line is read by `reader` first, and refused
/// there or written whole, as the bytes it came as, and flushed before the
/// next is read, so a reader of `to` waits on no buffer of ours. A blank
/// line holds no event and is not passed on. Returns the reader, which
/// knows whether the stream ended as it should. `shown` is set to how the
/// run ended once the final event's line is written and flushed.
///
/// A reader of `to` that goes before then ends the pass as a line that
/// cannot be written does, with no line read. One that goes after it was
/// told the run's end is no failure.
async fn pass_events<From, To>(
    from: From,
    mut to: To,
    mut reader: StreamReader,
    shown: &mut Option<RunEnding>,
) -> Result<StreamReader, TuiError>
where
    From: AsyncRead + Unpin,
    To: PassedTo,
{
    let mut from = BufReader::new(from);
    let mut gone = to.reader_gone();
    let mut line = Vec::new();
    loop {
        line.clear();
        // biased: a line that is there is passed on first, so the final
        // event, once read, is what the reader is told.
        let read = tokio::select! {
            biased;
            read = from.read_until(b'\n', &mut line) => read,
            error = &mut gone, if reader.ending().is_none() => {
                return Err(TuiError::PassStdout(error));
            }
        };
        if read.map_err(TuiError::PassStdout)? == 0 {
            return Ok(reader);
        }
        if reader.read(&line)?.is_some() {
            to.write_all(&line).await.map_err(TuiError::PassStdout)?;
            to.flush().await.map_err(TuiError::PassStdout)?;
            if let Some(ending) = reader.ending() {
                *shown = Some(ending.clone());
            }
        }
    }
}

/// Copy `from` to `to` a line at a time, to the end of `from`. Each line is
/// written whole, with its newline, and flushed before the next is read, so
/// a reader of `to` waits on no buffer of ours. The bytes are not read as
/// text, and a last line with no newline is passed on without one.
pub(super) async fn pass_lines<From, To>(from: From, mut to: To) -> io::Result<()>
where
    From: AsyncRead + Unpin,
    To: AsyncWrite + Unpin,
{
    let mut from = BufReader::new(from);
    let mut line = Vec::new();
    loop {
        line.clear();
        if from.read_until(b'\n', &mut line).await? == 0 {
            return Ok(());
        }
        to.write_all(&line).await?;
        to.flush().await?;
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::task::{Context, Poll};
    use std::time::Duration;

    use lusid_apply_stdio::{STREAM_VERSION, StreamError};

    use super::*;
    use crate::test_stream::{SUCCEEDED_LINE, succeeded_line, version_line};
    use crate::worker::WorkerFailure;

    /// How long a pass may take. Each ends at once, so only one that hangs
    /// meets it.
    const BUDGET: Duration = Duration::from_secs(300);

    /// A stream as a worker writes it: the version, an event and the final
    /// event, whose line has no newline here.
    fn worker_stdout() -> Vec<u8> {
        format!(
            "{}\n{{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"ResourcesStart\":{{}}}}}}\r\n{}",
            version_line(STREAM_VERSION),
            succeeded_line(2)
        )
        .into_bytes()
    }

    fn ended(
        result: Result<(), WorkerFailure>,
    ) -> Pin<Box<impl Future<Output = Result<(), WorkerFailure>>>> {
        Box::pin(async move { result })
    }

    #[tokio::test]
    async fn each_stream_is_passed_on_unchanged_to_its_own_writer() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let worker_stdout = worker_stdout();
        let worker_stderr: &[u8] = b"a log line\n\nanother\n";

        let pass = pass_through(
            tokio::io::sink(),
            worker_stdout.as_slice(),
            worker_stderr,
            ended(Ok(())),
            &mut out,
            &mut err,
        );
        tokio::time::timeout(BUDGET, pass)
            .await
            .expect("the pass ended")
            .expect("the worker ended cleanly");

        assert_eq!(out, worker_stdout);
        assert_eq!(err, worker_stderr);
    }

    /// Stdout is the stream's events and nothing else, so a blank line,
    /// which holds none, is read and not passed on.
    #[tokio::test]
    async fn a_blank_line_of_the_stream_is_not_passed_on() {
        let mut out = Vec::new();
        let stream = format!(
            "\n{}\n \r\n{SUCCEEDED_LINE}\n\n",
            version_line(STREAM_VERSION)
        );

        let pass = pass_through(
            tokio::io::sink(),
            stream.as_bytes(),
            tokio::io::empty(),
            ended(Ok(())),
            &mut out,
            tokio::io::sink(),
        );
        tokio::time::timeout(BUDGET, pass)
            .await
            .expect("the pass ended")
            .expect("the worker ended cleanly");

        assert_eq!(
            String::from_utf8_lossy(&out),
            format!("{}\n{SUCCEEDED_LINE}\n", version_line(STREAM_VERSION))
        );
    }

    /// A line that is no event is refused where it is read: the lines
    /// before it were passed on, and it and the lines after it are not.
    #[tokio::test]
    async fn a_line_that_is_no_event_ends_the_run_and_is_not_passed_on() {
        // The worker never ends: the refusal does not wait on it.
        let never = Box::pin(pending::<Result<(), WorkerFailure>>());
        let mut out = Vec::new();
        let version = version_line(STREAM_VERSION);
        let stream = format!("{version}\n  not json \r\n{SUCCEEDED_LINE}\n");

        let pass = pass_through(
            tokio::io::sink(),
            stream.as_bytes(),
            tokio::io::empty(),
            never,
            &mut out,
            tokio::io::sink(),
        );
        let result = tokio::time::timeout(BUDGET, pass)
            .await
            .expect("the pass ended");

        assert!(
            matches!(result, Err(TuiError::Stream(StreamError::NotAnEvent(_)))),
            "{result:?}"
        );
        assert_eq!(String::from_utf8_lossy(&out), format!("{version}\n"));
    }

    /// The worker's end can be known before its stream is read to the end,
    /// and a failed worker's last line is the one that says why.
    #[tokio::test]
    async fn a_failed_worker_still_has_its_whole_stream_passed_on() {
        // A duplex holds the worker's lines back until the wait future has
        // resolved, which the writer below only does after it.
        let (mut worker_end, lusid_end) = tokio::io::duplex(64);
        let mut out = Vec::new();

        let pass = pass_through(
            tokio::io::sink(),
            lusid_end,
            tokio::io::empty(),
            ended(Err(WorkerFailure::Exited { code: 1 })),
            &mut out,
            tokio::io::sink(),
        );
        let write = async {
            tokio::task::yield_now().await;
            worker_end.write_all(&worker_stdout()).await.unwrap();
            drop(worker_end);
        };
        let (result, ()) = tokio::time::timeout(BUDGET, async { tokio::join!(pass, write) })
            .await
            .expect("the pass ended");

        assert!(
            matches!(
                result,
                Err(TuiError::Worker(WorkerFailure::Exited { code: 1 }))
            ),
            "{result:?}"
        );
        assert_eq!(out, worker_stdout());
    }

    /// A writer that refuses every write, as a pipe whose reader has gone.
    struct Closed;

    /// Its reader is known to have gone by a write alone.
    impl PassedTo for Closed {
        fn reader_gone(&self) -> Gone {
            Gone::never()
        }
    }

    impl AsyncWrite for Closed {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn a_stdout_that_cannot_be_written_fails_the_run_without_waiting_on_the_worker() {
        // The worker never ends: it is blocked on the stream nobody reads.
        let never = Box::pin(pending::<Result<(), WorkerFailure>>());

        let worker_stdout = worker_stdout();
        let pass = pass_through(
            tokio::io::sink(),
            worker_stdout.as_slice(),
            tokio::io::empty(),
            never,
            Closed,
            tokio::io::sink(),
        );
        let result = tokio::time::timeout(BUDGET, pass)
            .await
            .expect("the pass ended");

        assert!(
            matches!(&result, Err(TuiError::PassStdout(error)) if error.kind() == io::ErrorKind::BrokenPipe),
            "{result:?}"
        );
    }

    /// A writer that takes every line, and whose reader has gone: a pipe
    /// that another process held open for a while, as one a reader's
    /// child was handed.
    #[derive(Default)]
    struct Unread(Vec<u8>);

    impl AsyncWrite for Unread {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, buf)
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl PassedTo for Unread {
        fn reader_gone(&self) -> Gone {
            Gone::once(async { io::ErrorKind::BrokenPipe.into() })
        }
    }

    /// The run's lines were all written, and it has none to write for as
    /// long as its command takes: no write is left to fail.
    #[tokio::test]
    async fn a_reader_that_goes_while_the_run_writes_nothing_ends_the_pass_without_waiting_on_the_worker()
     {
        let never = Box::pin(pending::<Result<(), WorkerFailure>>());
        // The worker's end stays open, with every line it wrote read.
        let (mut worker_end, lusid_end) = tokio::io::duplex(1024);
        let lines = format!("{}\n{}\n", version_line(STREAM_VERSION), numbered(1));
        worker_end.write_all(lines.as_bytes()).await.unwrap();
        let mut out = Unread::default();

        let pass = pass_through(
            tokio::io::sink(),
            lusid_end,
            tokio::io::empty(),
            never,
            &mut out,
            tokio::io::sink(),
        );
        let result = tokio::time::timeout(BUDGET, pass)
            .await
            .expect("the pass ended");

        assert!(
            matches!(&result, Err(TuiError::PassStdout(error)) if error.kind() == io::ErrorKind::BrokenPipe),
            "{result:?}"
        );
        // A line that was there was passed on before the pass ended.
        assert_eq!(String::from_utf8_lossy(&out.0), lines);
    }

    /// A reader that read the final event and went was told the run's
    /// end, and the run's end is then the worker's.
    #[tokio::test]
    async fn a_reader_that_goes_after_the_final_event_is_no_failure() {
        let (mut worker_end, lusid_end) = tokio::io::duplex(1024);
        worker_end.write_all(&worker_stdout()).await.unwrap();
        worker_end.write_all(b"\n").await.unwrap();
        let mut out = Unread::default();

        let pass = pass_through(
            tokio::io::sink(),
            lusid_end,
            tokio::io::empty(),
            ended(Ok(())),
            &mut out,
            tokio::io::sink(),
        );
        // The worker's stream ends only once the pass has waited on it
        // with the final event passed on.
        let close = async {
            tokio::task::yield_now().await;
            drop(worker_end);
        };
        let (result, ()) = tokio::time::timeout(BUDGET, async { tokio::join!(pass, close) })
            .await
            .expect("the pass ended");

        result.expect("the worker ended cleanly");
    }

    /// The line of `ResourcesStart` that carries the number `seq`.
    fn numbered(seq: u64) -> String {
        format!(r#"{{"seq":{seq},"at":"2026-12-06T02:36:43Z","event":{{"ResourcesStart":{{}}}}}}"#)
    }

    /// Pass `record` through as a worker's read of a record from the line
    /// `from`, by a worker that ended cleanly: what came of it, and what
    /// was passed on.
    async fn passed_from(from: u64, record: &str) -> (Result<Option<RunEnding>, TuiError>, String) {
        let mut out = Vec::new();
        let mut shown = None;
        let pass = pass_record_through(
            tokio::io::sink(),
            record.as_bytes(),
            tokio::io::empty(),
            ended(Ok(())),
            &mut out,
            tokio::io::sink(),
            StreamReader::from_point(from),
            &mut shown,
        );
        let result = tokio::time::timeout(BUDGET, pass)
            .await
            .expect("the pass ended");
        (result.map(|()| shown), String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn a_record_from_a_point_is_passed_on_with_its_version_and_says_how_its_run_ended() {
        let record = format!(
            "{}\n{}\n{}\n{}\n",
            version_line(STREAM_VERSION),
            numbered(7),
            numbered(8),
            succeeded_line(9)
        );

        let (result, out) = passed_from(7, &record).await;

        assert_eq!(
            result.expect("the record reads"),
            Some(RunEnding::Succeeded { had_changes: false })
        );
        assert_eq!(out, record);
    }

    #[tokio::test]
    async fn a_record_with_no_final_event_is_passed_on_as_far_as_it_goes_and_says_no_ending() {
        let record = format!("{}\n{}\n", version_line(STREAM_VERSION), numbered(1));

        let (result, out) = passed_from(0, &record).await;

        assert_eq!(result.expect("the read went well"), None);
        assert_eq!(out, record);
    }

    /// A line that is not the next is refused where it is read: a record
    /// from a point that starts past it, and one with a line missing.
    #[tokio::test]
    async fn a_record_whose_lines_are_not_in_sequence_is_refused_at_the_line_that_is_not_the_next()
    {
        let version = version_line(STREAM_VERSION);
        let cases = [
            (7, format!("{version}\n{}\n", numbered(8)), 7, 8),
            (
                0,
                format!("{version}\n{}\n{}\n", numbered(1), numbered(3)),
                2,
                3,
            ),
        ];
        for (from, record, expected, read) in cases {
            let (result, out) = passed_from(from, &record).await;

            assert!(
                matches!(
                    result,
                    Err(TuiError::Stream(StreamError::OutOfSequence { expected: e, read: r }))
                        if e == expected && r == read
                ),
                "{result:?}"
            );
            // The lines before it were passed on, and it was not.
            assert!(!out.contains(&numbered(read)), "{out}");
            assert!(out.starts_with(&version), "{out}");
        }
    }
}
