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
    /// before the remote exit status arrives.
    //
    // Note(cc): no path reads an SSH channel's exit into this type yet:
    // `dev apply` and `remote apply` drop it. When they keep it, build
    // theirs here from the channel's `Option<u32>`.
    #[error("lusid-apply ended with no exit status")]
    NoStatus,
}

impl WorkerFailure {
    /// `Ok` for a worker that exited 0, and the failure for any other end.
    pub fn from_status(status: ExitStatus) -> Result<(), Self> {
        match (status.code(), status.signal()) {
            (Some(0), _) => Ok(()),
            (Some(code), _) => Err(Self::Exited { code }),
            (None, Some(signal)) => Err(Self::Signaled { signal }),
            (None, None) => Err(Self::NoStatus),
        }
    }

    /// The code `lusid` exits with: the worker's own code, so a caller can
    /// tell the worker's failures apart (`lusid-apply/src/main.rs`), or 128
    /// plus the signal's number, as a shell reports a death by signal.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Exited { code } => *code,
            Self::Signaled { signal } => 128 + signal,
            Self::NoStatus => 1,
        }
    }
}
