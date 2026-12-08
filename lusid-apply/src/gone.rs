//! A reader that has gone, known with nothing written to it.
//!
//! A write to a pipe nobody reads fails, and that is how a process learns
//! that whoever read what it writes went away: `lusid`, of the program
//! that reads its `--json` or its plain log, and a worker that follows a
//! run, of the front end that reads its stdout. A run can go a long time
//! with nothing to write, at a command that takes an hour, and a reader
//! that goes then would be missed until the next line. So the pipe itself
//! is watched: its write end is in error once its last reader has closed
//! (Linux man-pages 6.9.1, `epoll_ctl(2)`, `EPOLLERR`).
//!
//! Only a pipe is watched. A file and a terminal have no reader that goes,
//! and a socket says it another way, which a write to it still finds.
//!
//! It is here, in the worker's library, since `lusid` and the worker both
//! watch, and `lusid` is built on this library.

use std::fs::File;
use std::future::{Future, pending};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::FileTypeExt;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

/// Resolves once a reader has gone, with the failure a write to it would
/// then meet.
#[must_use = "a watch does nothing unless it is awaited"]
pub struct Gone(Pin<Box<dyn Future<Output = io::Error> + Send>>);

impl Gone {
    /// A reader that has gone once `gone` resolves, with what it resolves
    /// to: for whoever knows of its reader another way than
    /// [`reader_gone`] does.
    pub fn once(gone: impl Future<Output = io::Error> + Send + 'static) -> Self {
        Self(Box::pin(gone))
    }

    /// A reader that never goes: of a writer inside the process, as a
    /// buffer.
    pub fn never() -> Self {
        Self::once(pending())
    }
}

impl Future for Gone {
    type Output = io::Error;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Error> {
        self.0.as_mut().poll(context)
    }
}

/// Resolves once the last reader of the pipe `writer` writes to has closed
/// its end, with what a write would then fail with. Never resolves where
/// `writer` is no pipe.
///
/// The watch is on a duplicate of `writer`, which it owns and closes, so
/// two watches of one pipe do not meet. It only reads the pipe's state:
/// set no flag on the duplicate, since a flag such as `O_NONBLOCK` is the
/// pipe's own and `writer` would have it too. A
/// writer that cannot be watched is said in the log, and is then known to
/// have lost its reader by a failed write alone.
pub fn reader_gone(writer: impl AsFd) -> Gone {
    let pipe = pipe_of(writer);
    Gone::once(async move {
        let watched = pipe.and_then(|pipe| {
            pipe.map(|pipe| AsyncFd::with_interest(pipe, Interest::ERROR))
                .transpose()
        });
        match watched {
            Ok(Some(watched)) => match watched.ready(Interest::ERROR).await {
                Ok(_) => return io::ErrorKind::BrokenPipe.into(),
                Err(error) => not_watched(&error),
            },
            Ok(None) => {}
            Err(error) => not_watched(&error),
        }
        pending().await
    })
}

fn not_watched(error: &io::Error) {
    tracing::warn!(%error, "a stream this process writes to could not be watched for a reader that goes: its reader is known to have gone only once a write fails");
}

/// A duplicate of `writer` where it is a pipe, and `None` where it is
/// anything else.
fn pipe_of(writer: impl AsFd) -> io::Result<Option<OwnedFd>> {
    let duplicate = File::from(writer.as_fd().try_clone_to_owned()?);
    let is_a_pipe = duplicate.metadata()?.file_type().is_fifo();
    Ok(is_a_pipe.then(|| duplicate.into()))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// How long a watch may take to see a reader go. It sees it as the
    /// last copy of the reader closes, so only one that hangs meets this.
    const BUDGET: Duration = Duration::from_secs(300);

    /// Whether `gone` is still waiting, once the runtime has read what
    /// the kernel has to say of its pipe: the first poll starts the watch,
    /// the runtime reads the kernel's events as the test yields, and the
    /// second poll finds what it read.
    ///
    /// Only a watch that should wait is asked this. A test does not hold
    /// every copy of a pipe it makes: a child that another test of this
    /// binary starts holds a copy of each descriptor until it execs, so a
    /// reader the test closed may still be open. A watch that should
    /// resolve is awaited.
    async fn waits(gone: &mut Gone) -> bool {
        for _ in 0..2 {
            let resolved = tokio::select! {
                biased;
                _ = &mut *gone => true,
                () = std::future::ready(()) => false,
            };
            if resolved {
                return false;
            }
            tokio::task::yield_now().await;
        }
        true
    }

    #[tokio::test]
    async fn a_pipe_whose_reader_closed_before_the_watch_is_known_with_nothing_written() {
        let (reader, writer) = io::pipe().expect("make a pipe");
        drop(reader);

        let error = tokio::time::timeout(BUDGET, reader_gone(&writer))
            .await
            .expect("the watch saw the reader gone");

        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    /// The reader is held twice, as by a process and a child it started,
    /// and is gone only once both have closed it.
    #[tokio::test]
    async fn a_reader_is_gone_once_its_last_holder_closes_it() {
        let (reader, writer) = io::pipe().expect("make a pipe");
        let second = reader.try_clone().expect("hold the reader twice");
        let mut gone = reader_gone(&writer);

        assert!(waits(&mut gone).await, "both holders are there");
        drop(reader);
        assert!(waits(&mut gone).await, "one holder is there");
        drop(second);

        let error = tokio::time::timeout(BUDGET, gone)
            .await
            .expect("the watch saw the reader gone");
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[tokio::test]
    async fn what_is_no_pipe_has_no_reader_to_go() {
        let file = File::options()
            .write(true)
            .open("/dev/null")
            .expect("open /dev/null");

        let pipe = pipe_of(&file).expect("read what /dev/null is");
        assert!(pipe.is_none(), "{pipe:?}");
        assert!(waits(&mut reader_gone(&file)).await);
    }

    #[test]
    fn a_pipe_is_watched_on_a_descriptor_of_its_own() {
        use std::os::fd::AsRawFd;

        let (_reader, writer) = io::pipe().expect("make a pipe");

        let pipe = pipe_of(&writer)
            .expect("read what the pipe is")
            .expect("a pipe is watched");

        assert_ne!(pipe.as_raw_fd(), writer.as_raw_fd());
    }
}
