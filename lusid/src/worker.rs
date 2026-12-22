//! How a `lusid-apply` worker ended, and the code `lusid` exits with for it.

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;

use thiserror::Error;

#[cfg(target_os = "linux")]
use lusid_ssh::ChannelExit;
use lusid_system::NoWindowsCase;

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

    /// How the worker ended is not read: the build is for Windows, which
    /// holds no reading of a child's end yet.
    #[error(transparent)]
    NoWindowsCase(#[from] NoWindowsCase),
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

    /// `Ok` for a worker that exited 0, and the failure for any other end.
    #[cfg(unix)]
    pub fn from_status(status: ExitStatus) -> Result<(), Self> {
        match (status.code(), status.signal()) {
            (Some(0), _) => Ok(()),
            (Some(code), _) => Err(Self::Exited { code }),
            (None, Some(signal)) => Err(Self::Signaled { signal }),
            (None, None) => Err(Self::NoStatus),
        }
    }

    /// Windows's case: refused, by name. A child there ends by no signal,
    /// and what its status says of a worker that was ended is not read.
    #[cfg(windows)]
    pub fn from_status(_status: ExitStatus) -> Result<(), Self> {
        Err(NoWindowsCase {
            piece: "how a worker on this machine ended",
        }
        .into())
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
    /// signal with no number known gives 1.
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
            Self::SignaledUnknown { .. } | Self::NoStatus | Self::NoWindowsCase(_) => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
