//! `lusid preview <machine> --write-lock`: the preview that writes a
//! machine's lock into the project.
//!
//! The worker reads the lock off the machine and sends it in its stream,
//! as [`AppUpdate::LockWritten`]. It writes no file: the project is on
//! the operator's machine, and the worker may be on another. `lusid`
//! reads the event off the stream as it passes ([`tapped`]), and writes
//! the file the machine's entry names once the run has ended well
//! ([`write`]).
//!
//! Writing a lock chooses a version for every package of the machine,
//! and fetches apt's lists there. So it waits for a yes on a way in to a
//! real machine, and is free in a root and in the dev VM ([`Start`]).
//! `docs/reference/lock.md` has what the lock holds.

use std::{
    io::{BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Mutex, PoisonError},
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, ReadBuf};

use lusid_apply::Lock;
use lusid_apply_stdio::{AppUpdate, Sequenced, WrittenLock};

use crate::AppError;

/// How a preview that writes a lock is let start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Start {
    /// With no yes: the run is in a root or in the dev VM.
    Free,
    /// By the `--yes` of the command.
    Yes,
    /// Once the person at the terminal says yes.
    Ask,
    /// Not at all: the way in is to a real machine, the command has no
    /// `--yes`, and there is no terminal to ask in.
    Refused,
}

impl Start {
    /// How a preview that writes a lock starts. `free` is whether its way
    /// in is a root or the dev VM, `yes` whether the command holds
    /// `--yes`, and `terminal` whether a person can be asked.
    pub(crate) fn of(free: bool, yes: bool, terminal: bool) -> Self {
        match (free, yes, terminal) {
            (true, _, _) => Start::Free,
            (false, true, _) => Start::Yes,
            (false, false, true) => Start::Ask,
            (false, false, false) => Start::Refused,
        }
    }
}

/// Whether a person can be asked: they read stderr and type on stdin.
pub(crate) fn can_ask() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Whether `answer`, the line a person typed at the ask, is a yes: `y`
/// or `yes`, in either case. Anything else is a no, an empty line among
/// them.
fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Ask the person at the terminal whether to write the lock at `place`
/// for `machine`, before anything is started, and return whether they
/// said yes.
pub(crate) fn asked(machine: &str, place: &Path) -> Result<bool, AppError> {
    let mut stderr = std::io::stderr().lock();
    write!(
        stderr,
        "Write the lock of {machine} to {}?\n\
         It fetches apt's lists on the machine, and picks a version for every package the \
         machine holds and the plan names.\n\
         [y/N] ",
        place.display()
    )
    .and_then(|()| stderr.flush())
    .map_err(AppError::WriteStderr)?;
    let mut answer = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(AppError::ReadYes)?;
    Ok(is_yes(&answer))
}

/// The lock this command's worker sent, where the command expects one:
/// `None` in a command that writes no lock, so that its streams are
/// passed on unread.
///
/// It is the process's, and not a value handed down: a worker's stream
/// is rendered in one place for every way in ([`tapped`]), which a run
/// reaches by its own worker or by one that follows its record, and a
/// command writes one lock at most.
static SENT: Mutex<Sent> = Mutex::new(Sent::NotExpected);

/// What this command knows of the lock its worker sends.
#[derive(Debug)]
enum Sent {
    /// The command writes no lock, and reads no stream for one.
    NotExpected,
    /// The command writes a lock, and its worker has sent none yet.
    Awaited,
    /// The lock the worker sent.
    Lock(WrittenLock),
}

/// Expect a lock on the stream of the worker this command starts.
pub(crate) fn expect() {
    *SENT.lock().unwrap_or_else(PoisonError::into_inner) = Sent::Awaited;
}

/// The lock the worker sent since [`expect`], and expect none from here
/// on.
pub(crate) fn taken() -> Option<WrittenLock> {
    let mut sent = SENT.lock().unwrap_or_else(PoisonError::into_inner);
    match std::mem::replace(&mut *sent, Sent::NotExpected) {
        Sent::Lock(lock) => Some(lock),
        Sent::NotExpected | Sent::Awaited => None,
    }
}

/// `stdout`, a worker's stream, read for the lock it holds as it passes,
/// where this command expects one. Every byte is passed on as it was.
pub(crate) fn tapped(stdout: Pin<Box<dyn AsyncRead + Send>>) -> Pin<Box<dyn AsyncRead + Send>> {
    let sent = SENT.lock().unwrap_or_else(PoisonError::into_inner);
    let expected = !matches!(*sent, Sent::NotExpected);
    drop(sent);
    match expected {
        true => Box::pin(Tapped {
            stream: stdout,
            lines: Lines::default(),
        }),
        false => stdout,
    }
}

/// The lines of a stream, as its bytes arrive in any pieces.
#[derive(Debug, Default)]
struct Lines {
    /// The bytes of the line that has not ended yet.
    pending: Vec<u8>,
}

impl Lines {
    /// Take `bytes`, the next of the stream, and return the lock of each
    /// line they end that holds one.
    fn take(&mut self, bytes: &[u8]) -> Vec<WrittenLock> {
        let mut locks = Vec::new();
        for byte in bytes {
            if *byte != b'\n' {
                self.pending.push(*byte);
                continue;
            }
            locks.extend(lock_of(&self.pending));
            self.pending.clear();
        }
        locks
    }
}

/// The lock `line`, one line of a worker's stream, holds, and `None` for
/// every other line.
fn lock_of(line: &[u8]) -> Option<WrittenLock> {
    // Read as JSON only where the event's name stands in the line: a
    // stream holds a line for each atom, and one lock.
    const NAME: &[u8] = b"\"LockWritten\"";
    if !line.windows(NAME.len()).any(|window| window == NAME) {
        return None;
    }
    match serde_json::from_slice::<Sequenced>(line).ok()?.event {
        AppUpdate::LockWritten(written) => Some(written),
        _ => None,
    }
}

/// A worker's stream that is read for its lock as it passes.
struct Tapped {
    stream: Pin<Box<dyn AsyncRead + Send>>,
    lines: Lines,
}

impl AsyncRead for Tapped {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let read = self.stream.as_mut().poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &read {
            let locks = self.lines.take(&buf.filled()[before..]);
            if let Some(lock) = locks.into_iter().next_back() {
                let mut sent = SENT.lock().unwrap_or_else(PoisonError::into_inner);
                if !matches!(*sent, Sent::NotExpected) {
                    *sent = Sent::Lock(lock);
                }
            }
        }
        read
    }
}

/// What `lusid` says once it has written a lock: the file, how much it
/// holds, each source it holds at no instant and each package it does
/// not hold. A line each.
fn said(place: &Path, lock: &Lock, written: &WrittenLock) -> Vec<String> {
    let mut lines = vec![format!(
        "lock: wrote {}: {} package(s) of {} source(s)",
        place.display(),
        lock.packages.len(),
        lock.sources.len()
    )];
    for source in &written.no_instant {
        lines.push(format!(
            "lock: the source {source} is pinned to no instant: its entry on the machine names \
             no instant as its `Snapshot`. Its packages are held by version and SHA-256 all the same, until \
             the source drops a version"
        ));
    }
    for package in &written.in_no_index {
        lines.push(format!(
            "lock: {package} is not held: no source of the machine has its file, so the lock \
             leaves it alone"
        ));
    }
    lines
}

/// Write `written`, the lock a worker sent, to `place` in the project at
/// `root`, and return what to say of it. The text is read as a lock
/// first, so no file is written that the next run would refuse. The
/// file is written whole: beside its place, then moved over it.
pub(crate) fn write(
    root: &Path,
    place: &Path,
    written: &WrittenLock,
) -> Result<Vec<String>, AppError> {
    let path = root.join(place);
    let lock = Lock::parse(&written.lock).map_err(|reason| AppError::LockSentIsNone {
        reason: reason.to_string(),
    })?;
    let not_written = |path: &Path| {
        let path = path.to_path_buf();
        move |source| AppError::LockNotWritten { path, source }
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(not_written(dir))?;
    }
    let mut new = path.clone().into_os_string();
    new.push(".new");
    let new = PathBuf::from(new);
    let moved = std::fs::write(&new, &written.lock)
        .map_err(not_written(&new))
        .and_then(|()| std::fs::rename(&new, &path).map_err(not_written(&path)));
    if moved.is_err() {
        // Nothing of a write that failed stays in the project.
        let _ = std::fs::remove_file(&new);
    }
    moved?;
    Ok(said(place, &lock, written))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "version = 1\n\n[[source]]\nuri = \"http://deb.debian.org/debian\"\nsuite = \"trixie\"\n\n[[package]]\nname = \"curl\"\nversion = \"8.14.1-2\"\narch = \"amd64\"\nsha256 = \"9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08\"\n";

    fn written() -> WrittenLock {
        WrittenLock {
            lock: LOCK.to_owned(),
            no_instant: vec!["http://deb.debian.org/debian trixie".to_owned()],
            in_no_index: vec!["by-hand (amd64) at 0.1".to_owned()],
        }
    }

    #[test]
    fn a_lock_is_written_freely_in_a_root_and_the_dev_vm_and_waits_for_a_yes_on_any_other_way_in() {
        for (yes, terminal) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(Start::of(true, yes, terminal), Start::Free);
        }
        assert_eq!(Start::of(false, true, false), Start::Yes);
        assert_eq!(Start::of(false, true, true), Start::Yes);
        assert_eq!(Start::of(false, false, true), Start::Ask);
        assert_eq!(Start::of(false, false, false), Start::Refused);
    }

    #[test]
    fn only_a_y_or_a_yes_at_the_ask_is_a_yes() {
        for yes in ["y\n", "Y\n", "yes\n", " YES \n"] {
            assert!(is_yes(yes), "{yes:?}");
        }
        for no in ["", "\n", "n\n", "no\n", "yep\n", "apply\n"] {
            assert!(!is_yes(no), "{no:?}");
        }
    }

    #[test]
    fn the_lock_is_read_off_a_stream_whose_bytes_arrive_in_any_pieces() {
        let event = AppUpdate::LockWritten(written());
        let line = |event: &AppUpdate| {
            let event = serde_json::to_string(event).expect("an event is JSON");
            format!("{{\"seq\":3,\"at\":\"2026-12-11T02:36:43.123Z\",\"event\":{event}}}\n")
        };
        let ended =
            AppUpdate::RunEnded(lusid_apply_stdio::RunEnding::Succeeded { had_changes: false });
        let stream = format!("{}{}", line(&event), line(&ended));

        for size in [1, 7, stream.len()] {
            let mut lines = Lines::default();
            let mut locks = Vec::new();
            for piece in stream.as_bytes().chunks(size) {
                locks.extend(lines.take(piece));
            }
            assert_eq!(locks, [written()], "in pieces of {size}");
        }
        // A line that only holds the name is no lock.
        assert_eq!(lock_of(b"{\"seq\":1,\"said\":\"LockWritten\"}"), None);
    }

    #[test]
    fn the_lock_is_written_where_the_entry_names_it_and_each_source_at_no_instant_is_named() {
        let project = tempfile::tempdir().expect("a scratch project");
        let place = Path::new("locks/web.lock");

        let said = write(project.path(), place, &written()).expect("the lock is written");

        let path = project.path().join(place);
        assert_eq!(std::fs::read_to_string(&path).expect("the file"), LOCK);
        Lock::read(&path).expect("the lock's own parse reads it back");
        let left: Vec<_> = std::fs::read_dir(project.path().join("locks"))
            .expect("the directory")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(left, ["web.lock"], "no file is left beside it");
        assert_eq!(
            said[0],
            "lock: wrote locks/web.lock: 1 package(s) of 1 source(s)"
        );
        assert!(
            said[1].starts_with(
                "lock: the source http://deb.debian.org/debian trixie is pinned to no instant"
            ),
            "{said:?}"
        );
        assert!(
            said[2].starts_with("lock: by-hand (amd64) at 0.1 is not held"),
            "{said:?}"
        );

        // A text that is no lock is never written over one.
        let none = WrittenLock {
            lock: "version = 2\n".to_owned(),
            ..written()
        };
        let refused = write(project.path(), place, &none).expect_err("no lock");
        assert!(
            matches!(refused, AppError::LockSentIsNone { .. }),
            "{refused}"
        );
        assert_eq!(std::fs::read_to_string(&path).expect("the file"), LOCK);
    }
}
