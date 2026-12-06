//! How a `lusid-apply` worker ended, and the code `lusid` exits with for it.

use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;

use thiserror::Error;

/// A worker that ended any way but cleanly: what a path that starts a worker
/// returns for the worker's exit, so that `lusid` exits non-zero over it.
#[derive(Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerFailure {
    /// The worker exited with a code other than 0. It says why on its own
    /// stderr.
    #[error("lusid-apply exited with code {code}")]
    Exited { code: i32 },

    /// A signal ended the worker before it could exit.
    #[error("lusid-apply was ended by signal {signal}")]
    Signaled { signal: i32 },

    /// The worker ended and reported neither a code nor a signal. A worker
    /// on this machine never does. An SSH channel does, when it closes
    /// with no exit status: the connection was lost, or the server saw a
    /// signal end the worker, which it reports in a message of its own
    /// (`exit-signal`, RFC 4254, section 6.10) that `lusid-ssh` does not
    /// read. Such a close says nothing of a worker that owns its run, so
    /// where `lusid` watches that run it has left it, and says so in
    /// place of this failure (`left_or` in the crate root).
    #[error("lusid-apply ended with no exit status")]
    NoStatus,
}

/// How a worker ended, as the machine it ran on reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerEnd {
    /// A child of this process ended with this status.
    Status(ExitStatus),

    /// The worker's SSH channel closed with this exit status, or with
    /// none.
    Channel(Option<u32>),
}

impl WorkerFailure {
    /// `Ok` for a worker that ended cleanly, and the failure for any other
    /// end, by the rule of the machine that reports it.
    pub fn from_end(end: WorkerEnd) -> Result<(), Self> {
        match end {
            WorkerEnd::Status(status) => Self::from_status(status),
            WorkerEnd::Channel(exit) => Self::from_channel_exit(exit),
        }
    }

    /// `Ok` for a worker that exited 0, and the failure for any other end.
    pub fn from_status(status: ExitStatus) -> Result<(), Self> {
        match (status.code(), status.signal()) {
            (Some(0), _) => Ok(()),
            (Some(code), _) => Err(Self::Exited { code }),
            (None, Some(signal)) => Err(Self::Signaled { signal }),
            (None, None) => Err(Self::NoStatus),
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
    /// plus the signal's number, as a shell reports a death by signal.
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
            Self::NoStatus => 1,
        }
    }
}
