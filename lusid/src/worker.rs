//! How a `lusid-apply` worker ended, and the code `lusid` exits with for it.

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;

use thiserror::Error;

#[cfg(target_os = "linux")]
use lusid_ssh::ChannelExit;
use lusid_system::OsKind;

/// The exit code Windows gives a program that a Ctrl-C at its console
/// ended and that took no word of it itself. It is
/// `STATUS_CONTROL_C_EXIT`, `0xC000013A`, as a child's status holds it.
/// Read on Windows 11 26H2 on 2026-12-23: a reading worker that a
/// Ctrl-C ended, in a session over SSH with a terminal, ended with it.
/// A Ctrl-Break and the console's close were not read.
const ENDED_FROM_ITS_CONSOLE: i32 = 0xC000_013A_u32.cast_signed();

/// The number of the interrupt, which a Ctrl-C raises: `SIGINT` on Linux
/// and on macOS, and in Windows's own C runtime, which is all that
/// numbers one there.
const INTERRUPT: i32 = 2;

/// A worker that ended any way but cleanly: what a path that starts a worker
/// returns for the worker's exit, so that `lusid` exits non-zero over it.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum WorkerFailure {
    /// The worker exited with a code other than 0. It says why on its own
    /// stderr.
    #[error("lusid-apply exited with code {code}")]
    Exited { code: i32 },

    /// A signal ended the worker before it could exit.
    #[error("lusid-apply was ended by signal {signal}")]
    Signaled { signal: i32 },

    /// A signal ended the worker, and the SSH server that reports it gave
    /// a name [`signal_number`] does not know. A server names a signal and
    /// gives no number.
    #[error(
        "lusid-apply was ended by a signal lusid knows no number for, which its server names {name:?}"
    )]
    SignaledUnknown { name: String },

    /// The worker ended and reported neither a code nor a signal. A worker
    /// on this machine never does. An SSH channel does, when it closes
    /// before the server said how the worker ended: the connection was
    /// lost. Such a close says nothing of a worker that owns its run, so
    /// where `lusid` watches that run it has left it, and says so in
    /// place of this failure (`left_or` in the crate root).
    #[error("lusid-apply ended with no exit status")]
    NoStatus,

    /// The worker's console ended it, on Windows, where no signal does:
    /// a Ctrl-C, to a worker that took none itself.
    #[error("lusid-apply was ended from its console, as by a Ctrl-C")]
    EndedFromItsConsole,
}

/// How a worker ended, as the machine it ran on reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerEnd {
    /// A child of this process ended with this status.
    Status(ExitStatus),

    /// The worker's SSH channel closed with this exit status, or with
    /// none: the channel closed before the server said how the worker
    /// ended.
    Channel(Option<u32>),

    /// The worker's SSH server reported that the signal of this name ended
    /// it, in an `exit-signal` message (RFC 4254, section 6.10). The name
    /// has no `SIG` before it, as `KILL`.
    ChannelSignal(String),
}

#[cfg(target_os = "linux")]
impl From<Option<ChannelExit>> for WorkerEnd {
    fn from(exit: Option<ChannelExit>) -> Self {
        match exit {
            Some(ChannelExit::Status(status)) => Self::Channel(Some(status)),
            Some(ChannelExit::Signal(name)) => Self::ChannelSignal(name),
            None => Self::Channel(None),
        }
    }
}

/// The number of the signal an SSH server names `name`, on the machines a
/// worker runs on: Linux on x86-64 and aarch64, which number these alike.
/// The names are the ones RFC 4254, section 6.10, lists, which are all that
/// OpenSSH sends by name: it reports any other signal as `SIG@openssh.com`
/// (read on 2026-12-08 off OpenSSH 10.0p2, for a `SIGXCPU`). `None` for any
/// other name, that one among them.
pub fn signal_number(name: &str) -> Option<i32> {
    Some(match name {
        "HUP" => 1,
        "INT" => 2,
        "QUIT" => 3,
        "ILL" => 4,
        "ABRT" => 6,
        "FPE" => 8,
        "KILL" => 9,
        "USR1" => 10,
        "SEGV" => 11,
        "USR2" => 12,
        "PIPE" => 13,
        "ALRM" => 14,
        "TERM" => 15,
        _ => return None,
    })
}

impl WorkerFailure {
    /// `Ok` for a worker that ended cleanly, and the failure for any other
    /// end, by the rule of the machine that reports it.
    pub fn from_end(end: WorkerEnd) -> Result<(), Self> {
        match end {
            WorkerEnd::Status(status) => Self::from_status(status),
            WorkerEnd::Channel(exit) => Self::from_channel_exit(exit),
            WorkerEnd::ChannelSignal(name) => Err(Self::from_signal_name(name)),
        }
    }

    /// The failure of a worker that the signal an SSH server names `name`
    /// ended.
    pub fn from_signal_name(name: String) -> Self {
        match signal_number(&name) {
            Some(signal) => Self::Signaled { signal },
            None => Self::SignaledUnknown { name },
        }
    }

    /// `Ok` for a worker that exited 0, and the failure for any other end,
    /// by the rule of the system this `lusid` was built for
    /// ([`from_exit`](Self::from_exit)).
    pub fn from_status(status: ExitStatus) -> Result<(), Self> {
        Self::from_exit(OsKind::BUILT_FOR, status.code(), signal_of(status))
    }

    /// What a child of a `lusid` built for `os` ended as, where its status
    /// holds the exit code `code` or the signal `signal` that ended it.
    ///
    /// On Linux and on macOS a signal ends a child with no code. Windows
    /// has no signal: every child ends with a code, and one its console
    /// ended holds the system's own code for that
    /// ([`ENDED_FROM_ITS_CONSOLE`]). The same number is a worker's own
    /// code on the other two, which exits with nothing above 255.
    pub(crate) fn from_exit(
        os: OsKind,
        code: Option<i32>,
        signal: Option<i32>,
    ) -> Result<(), Self> {
        match (os, code, signal) {
            (_, Some(0), _) => Ok(()),
            (OsKind::Windows, Some(ENDED_FROM_ITS_CONSOLE), _) => Err(Self::EndedFromItsConsole),
            (_, Some(code), _) => Err(Self::Exited { code }),
            (_, None, Some(signal)) => Err(Self::Signaled { signal }),
            (_, None, None) => Err(Self::NoStatus),
        }
    }

    /// `Ok` for a worker whose SSH channel reported the exit status 0, and
    /// the failure for any other end. `None` is a channel that closed with
    /// no exit status. A status past `i32`, which no process exits with, is
    /// kept as the largest code.
    pub fn from_channel_exit(exit: Option<u32>) -> Result<(), Self> {
        match exit {
            Some(0) => Ok(()),
            Some(code) => Err(Self::Exited {
                code: i32::try_from(code).unwrap_or(i32::MAX),
            }),
            None => Err(Self::NoStatus),
        }
    }

    /// The code `lusid` exits with: the worker's own code, so a caller can
    /// tell the worker's failures apart (`lusid-apply/src/main.rs`), or 128
    /// plus the signal's number, as a shell reports a death by signal. A
    /// signal with no number known gives 1. A worker its console ended, on
    /// Windows, gives 128 plus the interrupt's number, 130: one code for a
    /// Ctrl-C on every system, where the system's own is past 255.
    ///
    /// Never 0. A process that failed exits with 1 to 255, and a shell
    /// reads only the low eight bits of what `lusid` exits with. So a code
    /// above 255, which only an SSH server can report, gives 1, where 256
    /// would read as success.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Exited { code } if (1..=255).contains(code) => *code,
            Self::Exited { .. } => 1,
            Self::Signaled { signal } => 128 + signal,
            Self::EndedFromItsConsole => 128 + INTERRUPT,
            Self::SignaledUnknown { .. } | Self::NoStatus => 1,
        }
    }
}

/// The signal that ended a child whose status is `status`, where one did.
#[cfg(unix)]
fn signal_of(status: ExitStatus) -> Option<i32> {
    status.signal()
}

/// Windows's case: none. A child there ends by no signal.
#[cfg(windows)]
fn signal_of(_status: ExitStatus) -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_s_end_is_read_by_its_system_and_a_worker_its_console_ended_on_windows_exits_130() {
        for os in OsKind::all() {
            let os = *os;
            assert_eq!(WorkerFailure::from_exit(os, Some(0), None), Ok(()), "{os}");
            assert_eq!(
                WorkerFailure::from_exit(os, Some(3), None),
                Err(WorkerFailure::Exited { code: 3 }),
                "{os}"
            );
            assert_eq!(
                WorkerFailure::from_exit(os, None, None),
                Err(WorkerFailure::NoStatus),
                "{os}"
            );
        }
        // A signal ends a child of Linux's and of a Mac's with no code,
        // and `lusid` exits 128 plus its number.
        for os in [OsKind::Linux, OsKind::Macos] {
            let ended = WorkerFailure::from_exit(os, None, Some(15)).unwrap_err();
            assert_eq!(ended, WorkerFailure::Signaled { signal: 15 }, "{os}");
            assert_eq!(ended.exit_code(), 128 + 15, "{os}");
            // There the console's code is a code like any other, past
            // what a process exits with.
            let ended = WorkerFailure::from_exit(os, Some(ENDED_FROM_ITS_CONSOLE), None);
            let code = ENDED_FROM_ITS_CONSOLE;
            assert_eq!(ended, Err(WorkerFailure::Exited { code }), "{os}");
        }

        // Windows: the status a Ctrl-C leaves, as the desk's reading
        // worker held it, `-1073741510` as a signed number.
        assert_eq!(ENDED_FROM_ITS_CONSOLE, -1_073_741_510);
        let ended = WorkerFailure::from_exit(OsKind::Windows, Some(-1_073_741_510), None);
        let ended = ended.unwrap_err();
        assert_eq!(ended, WorkerFailure::EndedFromItsConsole);
        // What stands where Unix gives 128 + n: 128 plus the interrupt's
        // number.
        assert_eq!(ended.exit_code(), 130);
        assert_eq!(
            ended.exit_code(),
            WorkerFailure::Signaled { signal: INTERRUPT }.exit_code()
        );
        // A worker that was ended at once there holds the code it was
        // ended with, and any other of the system's codes past 255 gives
        // 1, as on every system.
        let killed = WorkerFailure::from_exit(OsKind::Windows, Some(1), None).unwrap_err();
        assert_eq!(killed.exit_code(), 1);
        let overflowed = WorkerFailure::from_exit(OsKind::Windows, Some(-1_073_741_571), None);
        assert_eq!(overflowed.unwrap_err().exit_code(), 1);
    }

    /// The numbers are Linux's on the two architectures a worker is built
    /// for, so this machine's own are the ones to hold them to where it is
    /// one of those.
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn each_signal_a_server_names_has_the_number_linux_gives_it() {
        use std::str::FromStr;

        use nix::sys::signal::Signal;

        // Every name of RFC 4254, section 6.10.
        let names = [
            "ABRT", "ALRM", "FPE", "HUP", "ILL", "INT", "KILL", "PIPE", "QUIT", "SEGV", "TERM",
            "USR1", "USR2",
        ];
        for name in names {
            let here = Signal::from_str(&format!("SIG{name}")).expect("a signal of this machine");
            assert_eq!(signal_number(name), Some(here as i32), "SIG{name}");
        }
    }

    // Rests on `lusid-ssh`, which a build for macOS leaves out.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_channel_s_exit_is_the_worker_s_end_by_a_status_by_a_signal_or_by_neither() {
        let ends = [
            (Some(ChannelExit::Status(3)), WorkerEnd::Channel(Some(3))),
            (
                Some(ChannelExit::Signal("TERM".to_owned())),
                WorkerEnd::ChannelSignal("TERM".to_owned()),
            ),
            (None, WorkerEnd::Channel(None)),
        ];
        for (exit, end) in ends {
            assert_eq!(WorkerEnd::from(exit), end);
        }
    }
}
