//! A run that carries on is its worker's whole: the worker makes itself a
//! session of its own as it starts, and a new session has no terminal. So
//! no signal a terminal sends reaches the run or what it starts, and a
//! command in it that reads the terminal fails by its own error. The run is
//! then the same thing watched or not, and by every way in, since a worker
//! over SSH has no terminal either.
//!
//! Such a run waits on nobody who reads it either: no write to the worker's
//! stdout or to its log waits where that is a pipe or a socket
//! ([`never_wait_on`]).

#[cfg(unix)]
use std::{fs::OpenOptions, os::fd::AsFd};

#[cfg(unix)]
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, OFlag, fcntl},
    sys::stat::{SFlag, fstat},
    unistd::setsid,
};

#[cfg(windows)]
use lusid_system::NoWindowsCase;

/// Why a worker told to carry on does not begin.
#[cfg(unix)]
#[derive(Debug, thiserror::Error)]
#[error(
    "--carry-on is given to a worker that leads a process group and has a terminal, so it cannot leave the terminal for a session of its own, and no run begins: start it through `lusid`, or under the program `setsid` ({errno})"
)]
pub struct OwnSessionError {
    /// What the system said of the new session.
    #[source]
    errno: Errno,
}

/// Make this process a session of its own, with no terminal, before
/// anything of a run is begun.
///
/// The system refuses a new session to a process that leads a process
/// group, as a shell's job does (Linux man-pages 6.9.1, `setsid(2)`). Such
/// a process with a terminal is refused. One with none goes on: it has no
/// terminal to leave, as a worker an SSH session starts may lead a session
/// with none already.
#[cfg(unix)]
pub fn own_session() -> Result<(), OwnSessionError> {
    match setsid() {
        Ok(_) => Ok(()),
        Err(errno) if has_a_terminal() => Err(OwnSessionError { errno }),
        Err(_) => Ok(()),
    }
}

/// Whether this process has a terminal. `/dev/tty` is the terminal of the
/// process that opens it, "if any" (Linux man-pages 6.9.1, `tty(4)`), and
/// on Linux 6.12 its open is refused with `ENXIO` in a session with none,
/// as `setsid -w cat /dev/tty` shows. Any other answer is taken for a
/// terminal, so that a worker that cannot tell is refused, and never left
/// on a terminal.
#[cfg(unix)]
fn has_a_terminal() -> bool {
    match OpenOptions::new().read(true).open("/dev/tty") {
        Ok(_) => true,
        Err(error) => error.raw_os_error() != Some(Errno::ENXIO as i32),
    }
}

/// Have no write to `stream` wait, where it is a pipe or a socket: one that
/// its reader does not take now fails, and is not waited on. A worker told
/// to carry on asks this of its stdout and of its stderr as it starts, so
/// that a starter that lives and does not read holds no run: a line of the
/// log that is not taken is dropped, and a stdout that takes no line is a
/// watcher that has gone.
///
/// The flag is `O_NONBLOCK`, which is set on the open file and so for every
/// process that holds it (Linux man-pages 6.9.1, `fcntl(2)`, "File status
/// flags"). A pipe's two ends are two open files, so the reader's own end
/// is not changed. A write of at most `PIPE_BUF` bytes, 4096 on Linux and
/// 512 on macOS, to such a
/// pipe is whole or fails, and a longer one may be written in part
/// (`pipe(7)`, "PIPE_BUF"): a line of the log longer than that may be cut.
/// On a socket a write that does not wait may be cut at any length
/// (`send(2)`, "EAGAIN").
///
/// A terminal and a file are left as they are.
//
// Note(cc): a terminal that is stopped, as by Ctrl-S, still has a write to
// it wait, and a worker a person started under `setsid` with its log on a
// terminal waits there. The flag on a terminal would change it for the
// shell that shares it. Trigger: a run that is started so by more than a
// person's hand.
#[cfg(unix)]
pub fn never_wait_on(stream: impl AsFd) -> nix::Result<()> {
    let kind = SFlag::from_bits_truncate(fstat(&stream)?.st_mode) & SFlag::S_IFMT;
    if kind != SFlag::S_IFIFO && kind != SFlag::S_IFSOCK {
        return Ok(());
    }
    let flags = OFlag::from_bits_retain(fcntl(&stream, FcntlArg::F_GETFL)?);
    fcntl(&stream, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

/// Windows's case of why a worker told to carry on does not begin: the
/// refusal, by name.
#[cfg(windows)]
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct OwnSessionError(#[from] NoWindowsCase);

/// Windows's case: refused, by name. A run there has no session of its
/// own to make yet.
#[cfg(windows)]
pub fn own_session() -> Result<(), OwnSessionError> {
    Err(NoWindowsCase {
        piece: "a run that carries on in a session of its own",
    }
    .into())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub fn never_wait_on<Stream>(_stream: Stream) -> Result<(), NoWindowsCase> {
    Err(NoWindowsCase {
        piece: "a write that never waits on its reader",
    })
}

// Rests on a pipe's `O_NONBLOCK`, which Unix alone has.
#[cfg(all(test, unix))]
mod tests {
    use std::io::{ErrorKind, Write};

    use super::*;

    #[test]
    fn a_write_to_a_pipe_that_is_full_fails_where_it_was_told_never_to_wait_and_a_file_is_left_as_it_is()
     {
        let (_reader, mut writer) = std::io::pipe().expect("make a pipe");
        never_wait_on(&writer).expect("set the pipe's flag");

        // Nobody reads, so without the flag the write that fills the pipe
        // would wait, and this test with it: the flag is held first.
        let flags = fcntl(&writer, FcntlArg::F_GETFL).expect("read the pipe's flags");
        assert!(OFlag::from_bits_retain(flags).contains(OFlag::O_NONBLOCK));
        let failed = loop {
            if let Err(error) = writer.write(&[0; 4096]) {
                break error;
            }
        };
        assert_eq!(failed.kind(), ErrorKind::WouldBlock);

        let file = tempfile::tempfile().expect("make a file");
        let before = fcntl(&file, FcntlArg::F_GETFL).expect("read the file's flags");
        never_wait_on(&file).expect("leave the file");
        assert_eq!(fcntl(&file, FcntlArg::F_GETFL), Ok(before));
    }
}
