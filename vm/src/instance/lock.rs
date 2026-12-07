//! One start of a VM at a time, across processes.
//!
//! [`Vm::run`](super::Vm::run) reads whether a VM exists and runs, and then
//! makes or starts it. Two processes that did so at once would each find no
//! VM and each make it, in one directory. So a start holds a lock on a file
//! of the instance's, from before it looks to after the VM answers.
//!
//! The file sits beside the instance directories and never in one: a start
//! removes the directory a cut setup left, and a lock on a removed file
//! keeps nobody out. It is never removed, for the same reason.
//!
//! The lock is the kernel's, on the open file, so it goes with the process
//! that holds it however that process ends.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;
use tokio::time::sleep;

use lusid_fs::{self as fs, FsError};

/// Why a start could not take its instance's lock. Never that another start
/// holds it: that one is waited for.
#[derive(Error, Debug)]
pub enum StartLockError {
    /// The directory the lock files sit in could not be made.
    #[error("failed to create the directory of the VM's lock: {0}")]
    CreateDir(#[source] FsError),

    /// The lock's file could not be opened or made.
    #[error("failed to open the VM's lock {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The kernel refused the lock, for another reason than a holder.
    #[error("failed to lock {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// The right to make or start one instance. Given up when dropped.
#[derive(Debug)]
pub(super) struct StartLock {
    _file: File,
}

impl StartLock {
    /// Wait for the lock on `path`, however long its holder takes: the wait
    /// ends when the holder is done or gone. Dropping the future gives the
    /// wait up.
    pub(super) async fn take(path: &Path) -> Result<Self, StartLockError> {
        if let Some(parent) = path.parent() {
            fs::create_dir(parent)
                .await
                .map_err(StartLockError::CreateDir)?;
        }

        let mut told = false;
        loop {
            if let Some(lock) = Self::try_take(path)? {
                return Ok(lock);
            }
            if !told {
                tracing::info!(
                    lock = %path.display(),
                    "waiting for another lusid that is starting this VM"
                );
                told = true;
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// The lock on `path` where nobody holds it, and `None` where another
    /// start does. The file's directory must be there.
    fn try_take(path: &Path) -> Result<Option<Self>, StartLockError> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|source| StartLockError::Open {
                path: path.to_path_buf(),
                source,
            })?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(source)) => Err(StartLockError::Lock {
                path: path.to_path_buf(),
                source,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::timeout;

    use super::*;

    /// How long a test waits for a lock that should be free before it fails
    /// as hung.
    const BUDGET: Duration = Duration::from_secs(300);

    /// Two starts of one VM, as two processes would make them: each opens
    /// the file for itself. The second is kept out for as long as the first
    /// holds the lock, and let in once it is given up.
    ///
    /// The second half waits for the lock and does not ask once: a child
    /// that another test of this binary starts holds a copy of every open
    /// file, this lock's among them, until it runs its own program.
    #[tokio::test]
    async fn a_second_start_of_a_vm_is_kept_out_until_the_first_is_done() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let path = scratch.path().join("locks/machine");

        let first = StartLock::take(&path).await.expect("the first start");

        let second = StartLock::try_take(&path).expect("ask for the lock");
        assert!(
            second.is_none(),
            "the second start went on beside the first"
        );

        drop(first);
        timeout(BUDGET, StartLock::take(&path))
            .await
            .expect("the second start is kept out though the first is done")
            .expect("the second start");
    }

    /// Another VM's start is not kept out.
    #[tokio::test]
    async fn a_start_of_another_vm_is_not_kept_out() {
        let scratch = tempfile::tempdir().expect("a scratch directory");

        let _first = StartLock::take(&scratch.path().join("locks/one"))
            .await
            .expect("the first start");
        let other = StartLock::try_take(&scratch.path().join("locks/other"))
            .expect("ask for the other VM's lock");

        assert!(other.is_some(), "one VM's start kept another's out");
    }
}
