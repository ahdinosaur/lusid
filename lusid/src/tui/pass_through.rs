//! The stream as a program reads it, under `--json`: the worker's stdout is
//! passed on to `lusid`'s stdout line by line, and the worker's stderr to
//! `lusid`'s stderr. Nothing is drawn and nothing is folded, so `lusid`
//! adds no line of its own to either.
//!
//! A line is passed on as the bytes the worker wrote. It is not parsed: the
//! worker is the one writer of the stream, and what it wrote is what a
//! reader gets.

use std::future::Future;
use std::io;
use std::pin::Pin;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use super::TuiError;

/// Pass a worker's streams through: each line of `stdout` to `out` and each
/// line of `stderr` to `err`, as it arrives. Returns once both streams have
/// ended and `wait` has resolved, with the failure `wait` gave, if any.
///
/// A worker that failed still has both streams passed on to their end, so a
/// reader gets the final event that says why. A line that cannot be read or
/// written ends the run at once, without waiting for the worker: with
/// nowhere to write its stream, it may never end.
///
/// `stdin` mirrors [`super::tui`]'s parameter. It is held open to the end
/// and never written, so a worker that asks for an answer waits. The CLI
/// starts no apply under `--json` without `--yes`.
pub async fn pass_through<Stdin, Stdout, Stderr, Wait, WaitError, Out, Err>(
    _stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    mut wait: Pin<Box<Wait>>,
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
        tokio::try_join!(
            async { pass_lines(stdout, out).await.map_err(TuiError::PassStdout) },
            async { pass_lines(stderr, err).await.map_err(TuiError::PassStderr) },
        )
    };
    tokio::pin!(streams);

    // unbiased: either order gives the same result. A stream that fails
    // ends the run in both arms, and otherwise each arm goes on to await
    // the other future.
    let waited = tokio::select! {
        passed = &mut streams => {
            passed?;
            wait.await
        }
        waited = &mut wait => {
            streams.await?;
            waited
        }
    };
    waited.map_err(Into::into)
}

/// Copy `from` to `to` a line at a time, to the end of `from`. Each line is
/// written whole, with its newline, and flushed before the next is read, so
/// a reader of `to` waits on no buffer of ours. The bytes are not read as
/// text, and a last line with no newline is passed on without one.
async fn pass_lines<From, To>(from: From, mut to: To) -> io::Result<()>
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

    use super::*;
    use crate::worker::WorkerFailure;

    /// How long a pass may take. Each ends at once, so only one that hangs
    /// meets it.
    const BUDGET: Duration = Duration::from_secs(300);

    /// Lines as a worker might write them, and as it should not: an event,
    /// a blank line, text that is no JSON, bytes that are no UTF-8, and a
    /// last line with no newline.
    const WORKER_STDOUT: &[u8] =
        b"{\"ResourcesStart\":{}}\n\n  not json \r\n\xff\xfe\n{\"RunEnded\":null}";

    fn ended(
        result: Result<(), WorkerFailure>,
    ) -> Pin<Box<impl Future<Output = Result<(), WorkerFailure>>>> {
        Box::pin(async move { result })
    }

    #[tokio::test]
    async fn each_stream_is_passed_on_unchanged_to_its_own_writer() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let worker_stderr: &[u8] = b"a log line\n\nanother\n";

        let pass = pass_through(
            tokio::io::sink(),
            WORKER_STDOUT,
            worker_stderr,
            ended(Ok(())),
            &mut out,
            &mut err,
        );
        tokio::time::timeout(BUDGET, pass)
            .await
            .expect("the pass ended")
            .expect("the worker ended cleanly");

        assert_eq!(out, WORKER_STDOUT);
        assert_eq!(err, worker_stderr);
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
            worker_end.write_all(WORKER_STDOUT).await.unwrap();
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
        assert_eq!(out, WORKER_STDOUT);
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

        let pass = pass_through(
            tokio::io::sink(),
            WORKER_STDOUT,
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
