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
//!
//! Windows has no session to make. What ends a program with its starter
//! there is the console they share, whose Ctrl-C and whose close reach
//! every program on it, and a job its starter is in. The worker leaves
//! the console itself ([`own_session`]). Only whoever starts a program
//! takes it out of a job, so that is `lusid`'s to do.

#[cfg(unix)]
use std::{
    fs::OpenOptions,
    os::fd::AsFd,
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(unix)]
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, OFlag, fcntl},
    sys::stat::{SFlag, fstat},
    unistd::setsid,
};

#[cfg(windows)]
use std::os::windows::io::{AsHandle, AsRawHandle};

#[cfg(windows)]
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
    System::{
        Console::FreeConsole,
        Pipes::{PIPE_NOWAIT, SetNamedPipeHandleState},
    },
};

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
        Ok(_) => {
            MADE_ITS_SESSION.store(true, Ordering::Relaxed);
            Ok(())
        }
        Err(errno) if has_a_terminal() => Err(OwnSessionError { errno }),
        Err(_) => Ok(()),
    }
}

/// Whether [`own_session`] made this process a session.
#[cfg(unix)]
static MADE_ITS_SESSION: AtomicBool = AtomicBool::new(false);

/// Whether this process leads a session it made itself, by
/// [`own_session`]. Such a session held this process alone as it was
/// made, so every other process in it was started by this one, or by one
/// this one started (`credentials(7)`, `setsid(2)`).
///
/// A session this process leads and did not make says less: whatever
/// made it, and then became this program, may have started others in it
/// first.
#[cfg(unix)]
pub(crate) fn made_its_session() -> bool {
    MADE_ITS_SESSION.load(Ordering::Relaxed)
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

/// Windows's case of why a worker told to carry on does not begin.
#[cfg(windows)]
#[derive(Debug, thiserror::Error)]
#[error(
    "--carry-on is given to a worker that cannot leave its console, where a Ctrl-C or the console's close would end the run, so no run begins ({source})"
)]
pub struct OwnSessionError {
    /// What the system said of leaving the console.
    #[source]
    source: std::io::Error,
}

/// Windows's case: leave this process's console, before anything of a
/// run is begun. Windows has no session, and a console is what stands
/// where Unix has a terminal: its Ctrl-C goes to every program on it, and
/// its close ends each of them. A worker with no console takes neither.
///
/// What the worker starts later finds no console to share, and Windows
/// makes a console program a new one of its own.
///
/// Read on Windows 11 26H2 on 2026-12-23, in a session over SSH, with a
/// terminal and with none: each had a console, the call left it, and a
/// second call, by a process with none, succeeded too.
#[cfg(windows)]
pub fn own_session() -> Result<(), OwnSessionError> {
    // SAFETY: the call takes no argument and touches no memory of this
    // process's.
    if unsafe { FreeConsole() } == 0 {
        return Err(OwnSessionError {
            source: std::io::Error::last_os_error(),
        });
    }
    Ok(())
}

/// Windows's case: have no write to `stream` wait, where it is a pipe.
/// `PIPE_NOWAIT` is the mode of the pipe's end that `stream` is a handle
/// to, so the reader's own end is not changed. A write the pipe has no
/// room for then returns at once, having written nothing: Rust gives it
/// as a write of zero bytes, where Unix gives an error.
///
/// The mode is set before the worker's first write. Read on Windows 11
/// 26H2 on 2026-12-23: the call was refused with the system's error
/// 231, "All pipe instances are busy", for a pipe that was full of
/// bytes nobody had read. So a worker that wrote first, to a starter
/// that read nothing, could fill the pipe and then never be told.
///
/// A console and a file are left as they are.
#[cfg(windows)]
pub fn never_wait_on(stream: impl AsHandle) -> std::io::Result<()> {
    let handle = stream.as_handle().as_raw_handle();
    // SAFETY: `handle` is open for as long as `stream` is borrowed, and
    // the call reads what kind of thing it is a handle to.
    if unsafe { GetFileType(handle) } != FILE_TYPE_PIPE {
        return Ok(());
    }
    // SAFETY: `handle` is open, the mode lives through the call, and the
    // two null pointers leave what a remote pipe collects as it is.
    let set = unsafe {
        SetNamedPipeHandleState(handle, &PIPE_NOWAIT, std::ptr::null(), std::ptr::null())
    };
    if set == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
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

// Rests on a pipe's `PIPE_NOWAIT`, which Windows alone has.
#[cfg(all(test, windows))]
mod windows_tests {
    use std::io::{Read, Write};

    use super::*;

    #[test]
    fn a_write_to_a_pipe_that_is_full_writes_nothing_and_returns_where_it_was_told_never_to_wait_and_a_file_is_left_as_it_is()
     {
        let (mut reader, mut writer) = std::io::pipe().expect("make a pipe");
        never_wait_on(&writer).expect("set the pipe's mode");

        // Nobody reads, so without the mode the write that fills the pipe
        // would wait for ever. It is made on a thread of its own, so a
        // write that waits fails this test in place of holding it.
        let (filled, was_filled) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut held = 0;
            loop {
                let wrote = writer.write(&[7; 4096]).expect("write to the pipe");
                if wrote == 0 {
                    break;
                }
                held += wrote;
            }
            // The test has gone where it gave the wait up.
            let _ = filled.send((writer, held));
        });
        let (_writer, held) = was_filled
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("a write to a pipe with no room returns");
        assert!(held > 0, "the pipe took what it had room for");

        // The reader's end still waits for what is written, and reads it.
        let mut read = vec![0; held];
        reader
            .read_exact(&mut read)
            .expect("read what the pipe held");
        assert!(read.iter().all(|byte| *byte == 7));

        let mut file = tempfile::tempfile().expect("make a file");
        never_wait_on(&file).expect("leave the file");
        file.write_all(&[7; 4096]).expect("write to the file");
    }
}
