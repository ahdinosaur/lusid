//! A run that carries on is its worker's whole: the worker makes itself a
//! session of its own as it starts, and a new session has no terminal. So
//! no signal a terminal sends reaches the run or what it starts, and a
//! command in it that reads the terminal fails by its own error. The run is
//! then the same thing watched or not, and by every way in, since a worker
//! over SSH has no terminal either.

use std::fs::OpenOptions;

use nix::{errno::Errno, unistd::setsid};

/// Why a worker told to carry on does not begin.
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
fn has_a_terminal() -> bool {
    match OpenOptions::new().read(true).open("/dev/tty") {
        Ok(_) => true,
        Err(error) => error.raw_os_error() != Some(Errno::ENXIO as i32),
    }
}
