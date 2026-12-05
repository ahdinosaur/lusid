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

use lusid_apply_stdio::StreamReader;

use super::TuiError;

/// Pass a worker's streams through: each event of `stdout` to `out` and
/// each line of `stderr` to `err`, as it arrives. Returns once both streams
/// have ended and `wait` has resolved: with the failure `wait` gave, if
/// any, and else with the reader's refusal of a stream that ended with no
/// final event.
///
/// A worker that failed still has both streams passed on to their end, so a
/// reader gets the final event that says why. A line that is refused, or
/// that cannot be read or written, ends the run at once, without waiting
/// for the worker: with nowhere to write its stream, it may never end.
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
    Out: AsyncWrite + Unpin,
    Err: AsyncWrite + Unpin,
{
    let streams = async {
        let (reader, ()) = tokio::try_join!(pass_events(stdout, out), async {
            pass_lines(stderr, err).await.map_err(TuiError::PassStderr)
        })?;
        Ok(reader)
    };
    to_the_end(streams, wait).await
}

/// Drive `streams`, which reads a worker's two streams to their end, and
/// `wait`, which resolves with how the worker ended, until both are done.
/// Returns the failure `wait` gave, if any, and else the refusal of the
/// reader `streams` returned, for a stream that ended with no final event.
/// A `streams` that fails ends the run at once, without waiting for the
/// worker.
pub(super) async fn to_the_end<Streams, Wait, WaitError>(
    streams: Streams,
    mut wait: Pin<Box<Wait>>,
) -> Result<(), TuiError>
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
    reader.end()?;
    Ok(())
}

/// Pass the worker's stream on from `from` to `to`, a line at a time, to
/// the end of `from`. Each line is read by a [`StreamReader`] first, and
/// refused there or written whole, as the bytes it came as, and flushed
/// before the next is read, so a reader of `to` waits on no buffer of
/// ours. A blank line holds no event and is not passed on. Returns the
/// reader, which knows whether the stream ended as it should.
async fn pass_events<From, To>(from: From, mut to: To) -> Result<StreamReader, TuiError>
where
    From: AsyncRead + Unpin,
    To: AsyncWrite + Unpin,
{
    let mut from = BufReader::new(from);
    let mut reader = StreamReader::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = from.read_until(b'\n', &mut line).await;
        if read.map_err(TuiError::PassStdout)? == 0 {
            return Ok(reader);
        }
        if reader.read(&line)?.is_some() {
            to.write_all(&line).await.map_err(TuiError::PassStdout)?;
            to.flush().await.map_err(TuiError::PassStdout)?;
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
    use crate::test_stream::{SUCCEEDED_LINE, version_line};
    use crate::worker::WorkerFailure;

    /// How long a pass may take. Each ends at once, so only one that hangs
    /// meets it.
    const BUDGET: Duration = Duration::from_secs(300);

    /// A stream as a worker writes it: the version, an event and the final
    /// event, whose line has no newline here.
    fn worker_stdout() -> Vec<u8> {
        format!(
            "{}\n{{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"ResourcesStart\":{{}}}}}}\r\n{SUCCEEDED_LINE}",
            version_line(STREAM_VERSION)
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
}
