//! A reader that has gone, known with nothing written to it.
//!
//! A write to a pipe nobody reads fails, and that is how a process learns
//! that whoever read what it writes went away: `lusid`, of the program
//! that reads its `--json` or its plain log, and a worker that follows a
//! run, of the front end that reads its stdout. A run can go a long time
//! with nothing to write, at a command that takes an hour, and a reader
//! that goes then would be missed until the next line. So the pipe itself
//! is watched: the kernel says of its write end once its last reader has
//! closed, each system its own way.
//!
//! - Linux: the write end is in error (Linux man-pages 6.9.1,
//!   `epoll_ctl(2)`, `EPOLLERR`).
//! - macOS: the filter for writing sets `EV_EOF` (kqueue(2) there,
//!   `EVFILT_WRITE`: "The filter will set EV_EOF when the reader
//!   disconnects").
//! - Windows: no documented wait on a pipe's write end was found, so no
//!   pipe is watched there, and a reader that went is known by the next
//!   write that fails ([`reader_gone`]'s Windows case says what was
//!   read).
//!
//! `mio` reads the first two as the write side being closed (`mio` 1.2.0,
//! `is_write_closed` in `src/sys/unix/selector/epoll.rs` and `kqueue.rs`),
//! so that is what the watch waits for, under an interest in writing.
//!
//! Only a pipe is watched. A file and a terminal have no reader that goes,
//! and a socket says it another way, which a write to it still finds.
//!
//! It is here, in the worker's library, since `lusid` and the worker both
//! watch, and `lusid` is built on this library.

#[cfg(unix)]
use std::fs::File;
use std::future::{Future, pending};
use std::io;
#[cfg(unix)]
use std::os::fd::{AsFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
use std::pin::Pin;
use std::task::{Context, Poll};

#[cfg(unix)]
use tokio::io::Interest;
#[cfg(unix)]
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
///
/// A pipe with room is ready for a write, which the watch is told too and
/// writes nothing on: it forgets that and waits for the kernel's next
/// word of the pipe, until that word is that the reader has gone. A
/// reader that goes between the look and the forgetting is not lost:
/// tokio never clears a closed state, and clears nothing the kernel said
/// after the look (`tokio` 1.52.3, `clear_readiness` in
/// `src/runtime/io/scheduled_io.rs`).
#[cfg(unix)]
pub fn reader_gone(writer: impl AsFd) -> Gone {
    let pipe = pipe_of(writer);
    Gone::once(async move {
        let watched = pipe.and_then(|pipe| {
            pipe.map(|pipe| AsyncFd::with_interest(pipe, Interest::WRITABLE))
                .transpose()
        });
        match watched {
            Ok(Some(watched)) => loop {
                match watched.writable().await {
                    Ok(told) if told.ready().is_write_closed() => {
                        return io::ErrorKind::BrokenPipe.into();
                    }
                    Ok(mut told) => told.clear_ready(),
                    Err(error) => {
                        not_watched(&error);
                        break;
                    }
                }
            },
            Ok(None) => {}
            Err(error) => not_watched(&error),
        }
        pending().await
    })
}

/// Windows's case: no writer is watched, so this never resolves, and a
/// reader that has gone is known once a write fails, as where a watch
/// cannot be made on Unix. A write to a pipe whose reader closed fails
/// there with the system's error 232, which Rust reads as a broken pipe
/// (read on Windows 11 26H2 on 2026-12-23).
///
/// No documented call was found that waits on a pipe's write end for
/// its reader's leaving: the wait for many handles lists no pipe, and
/// `PeekNamedPipe` wants the read end. So a worker that follows a run
/// that stands still stays until that run's next line, or its end.
///
/// Note(cc): two readings could give a watch, and nothing rests on
/// either. A write of no bytes to such a pipe failed with 232 too, in
/// the same reading, which a watch on a clock could ask: Microsoft's
/// page says what such a write does "depends on the underlying file
/// system or communications technology". And `NtQueryInformationFile`
/// gives a pipe's local end a state, `FILE_PIPE_CLOSING_STATE` among
/// them, which nobody has read of a write end whose reader closed.
/// Trigger: a follower left behind for longer than its run's next line
/// that costs something.
#[cfg(windows)]
pub fn reader_gone<Writer>(_writer: Writer) -> Gone {
    Gone::never()
}

#[cfg(unix)]
fn not_watched(error: &io::Error) {
    tracing::warn!(%error, "a stream this process writes to could not be watched for a reader that goes: its reader is known to have gone only once a write fails");
}

/// A duplicate of `writer` where it is a pipe, and `None` where it is
/// anything else.
#[cfg(unix)]
fn pipe_of(writer: impl AsFd) -> io::Result<Option<OwnedFd>> {
    let duplicate = File::from(writer.as_fd().try_clone_to_owned()?);
    let is_a_pipe = duplicate.metadata()?.file_type().is_fifo();
    Ok(is_a_pipe.then(|| duplicate.into()))
}

// Rests on a pipe whose reader's going the system tells a watch of, each
// test here: Unix's case.
#[cfg(all(test, unix))]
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

    /// A pipe with no room is not ready for a write, so the first word the
    /// kernel has of it is that its reader has gone.
    #[tokio::test]
    async fn a_pipe_with_no_room_whose_reader_goes_is_known_too() {
        use std::io::Write;

        let (reader, mut writer) = io::pipe().expect("make a pipe");
        crate::session::never_wait_on(&writer).expect("have no write to the pipe wait");
        loop {
            match writer.write(&[0; 4096]) {
                Ok(_) => {}
                Err(full) if full.kind() == io::ErrorKind::WouldBlock => break,
                Err(other) => panic!("fill the pipe: {other}"),
            }
        }
        let mut gone = reader_gone(&writer);

        assert!(waits(&mut gone).await, "the reader is there");
        drop(reader);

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

// Rests on Windows's case of the watch, which watches no pipe.
#[cfg(all(test, windows))]
mod windows_tests {
    use std::io::Write;

    use super::*;

    /// A reader that went is not told by the watch there: the write that
    /// follows tells, as a broken pipe.
    #[tokio::test]
    async fn a_pipe_whose_reader_closed_is_not_told_by_the_watch_and_a_write_to_it_fails_as_a_broken_pipe()
     {
        let (reader, mut writer) = io::pipe().expect("make a pipe");
        drop(reader);
        let mut gone = reader_gone(&writer);

        let resolved = tokio::select! {
            biased;
            _ = &mut gone => true,
            () = std::future::ready(()) => false,
        };

        assert!(
            !resolved,
            "the watch resolved, and Windows's case watches no pipe"
        );
        let error = writer
            .write_all(b"a line")
            .expect_err("nobody reads the pipe");
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe, "{error:?}");
    }
}
