use std::{collections::BTreeSet, fmt::Display, pin::Pin, time::Duration};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::sync::Mutex;
use tracing::{info, warn};

use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;

use self::lock::{Held, LockError, WaitError};
use crate::spawn::spawn_checked;
use crate::{Offline, OperationType};

pub mod lock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptOperation {
    Update,
    Install { packages: Vec<String> },
}

impl AptOperation {
    /// The command the operation runs, before `sudo`.
    pub fn command(&self) -> Command {
        let mut cmd = Command::new("apt-get");
        cmd.env("DEBIAN_FRONTEND", "noninteractive");
        match self {
            AptOperation::Update => {
                cmd.arg("update");
            }
            AptOperation::Install { packages } => {
                cmd.arg("install").arg("-y").args(packages);
            }
        }
        cmd
    }

    /// The locks the operation's command takes, each of which it waits for
    /// another program to let go before it runs (`lock`).
    pub fn locks(&self) -> &'static [&'static str] {
        match self {
            AptOperation::Update => &[lock::LISTS],
            AptOperation::Install { .. } => &[lock::DPKG_FRONTEND, lock::DPKG, lock::ARCHIVES],
        }
    }
}

impl Display for AptOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptOperation::Update => write!(f, "Apt::Update"),
            AptOperation::Install { packages } => {
                write!(f, "Apt::Install(packages = [{}])", packages.join(", "))
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum AptApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),

    /// Another program held one of the command's locks for the whole of
    /// the wait. The run's message names the lock and who holds it: let
    /// that program finish, or end it, and apply again.
    #[error("{held}, after a wait of {bound:?} for apt's locks")]
    StillHeld { held: Held, bound: Duration },

    /// The locks could not be read off the machine, so the command was not run.
    #[error("failed to read who holds apt's locks: {0}")]
    Lock(#[source] LockError),
}

/// How many bytes of a command's output wait for the worker to read them.
const PIPE: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct Apt;

#[async_trait]
impl OperationType for Apt {
    type Operation = AptOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::AsLive
    }

    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        let mut update = false;
        let mut install: BTreeSet<String> = BTreeSet::new();

        for operation in operations {
            match operation {
                AptOperation::Update => {
                    update = true;
                }
                AptOperation::Install { packages } => {
                    for package in packages {
                        install.insert(package);
                    }
                }
            }
        }

        let mut operations = Vec::new();
        if update {
            operations.push(AptOperation::Update);
        }
        if !install.is_empty() {
            operations.push(AptOperation::Install {
                packages: install.into_iter().collect(),
            })
        }
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = AptApplyError;
    type ApplyStdout = DuplexStream;
    type ApplyStderr = DuplexStream;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[apt] {operation}");
        let operation = operation.clone();
        let (stdout, stdout_in) = tokio::io::duplex(PIPE);
        let (stderr, stderr_in) = tokio::io::duplex(PIPE);
        let output = Box::pin(async move {
            let pipes = Mutex::new((stdout_in, stderr_in));
            let result = run_waiting(&operation, &pipes).await;
            close(pipes).await;
            result
        });
        Ok((output, stdout, stderr))
    }
}

/// The write ends of an operation's stdout and stderr.
type Pipes = Mutex<(DuplexStream, DuplexStream)>;

/// Run the operation's command once none of its locks is held (`lock`).
async fn run_waiting(operation: &AptOperation, pipes: &Pipes) -> Result<(), AptApplyError> {
    lock::run_when_let_go(
        || lock::look(operation.locks()),
        || async move {
            let (stdout_in, stderr_in) = &mut *pipes.lock().await;
            run_once(operation, stdout_in, stderr_in).await
        },
        |held: Held| async move {
            warn!(%held, "[apt] waiting for a lock");
            let line = format!(
                "lusid: {held}, so this waits for it, for up to {:?} in all\n",
                lock::BOUND
            );
            // A stream the worker stopped reading is the worker's to report.
            let _ = pipes.lock().await.1.write_all(line.as_bytes()).await;
        },
        lock::BOUND,
        lock::INTERVAL,
    )
    .await
    .map_err(|error| match error {
        WaitError::Run(error) => AptApplyError::Command(error),
        WaitError::StillHeld { held, bound } => AptApplyError::StillHeld { held, bound },
        WaitError::Lock(error) => AptApplyError::Lock(error),
    })
}

/// End both streams, which the worker reads to their ends.
async fn close(pipes: Pipes) {
    let (mut stdout_in, mut stderr_in) = pipes.into_inner();
    // A stream the worker stopped reading is the worker's to report.
    let _ = stdout_in.shutdown().await;
    let _ = stderr_in.shutdown().await;
}

/// Run the operation's command once under `sudo`, its output passed on
/// into `stdout` and `stderr`, to its end.
async fn run_once(
    operation: &AptOperation,
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), CommandError> {
    let (status, child_stdout, child_stderr) =
        spawn_checked::<CommandError>(operation.command().sudo()).await?;
    let (status, _, _) = tokio::join!(
        status,
        pass_on(child_stdout, stdout),
        pass_on(child_stderr, stderr),
    );
    status
}

/// Pass a command's output on to the operation's stream. A stream the
/// worker stopped reading is the worker's to report: the command's pipe
/// is let go then, as it would be were the worker reading it directly,
/// so the command is never left blocked on a full one.
async fn pass_on(mut from: impl AsyncRead + Unpin, to: &mut (impl AsyncWrite + Unpin)) {
    let _ = tokio::io::copy(&mut from, to).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_operation_s_streams_end_once_it_closes_them() {
        use tokio::io::AsyncReadExt;

        let (mut stdout, stdout_in) = tokio::io::duplex(PIPE);
        let (mut stderr, stderr_in) = tokio::io::duplex(PIPE);
        let pipes = Mutex::new((stdout_in, stderr_in));
        pipes.lock().await.0.write_all(b"Hit:1").await.unwrap();
        close(pipes).await;

        let end = std::time::Duration::from_secs(5);
        let mut out = Vec::new();
        tokio::time::timeout(end, stdout.read_to_end(&mut out))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out, b"Hit:1");
        let mut err = Vec::new();
        tokio::time::timeout(end, stderr.read_to_end(&mut err))
            .await
            .unwrap()
            .unwrap();
        assert!(err.is_empty());
    }

    #[tokio::test]
    async fn a_command_s_output_is_let_go_once_the_worker_stops_reading_its_stream() {
        let (stdout, mut stdout_in) = tokio::io::duplex(16);
        drop(stdout);
        let output = vec![b'x'; 1024 * 1024];
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            pass_on(&output[..], &mut stdout_in),
        )
        .await
        .unwrap();
    }

    #[test]
    fn an_operation_that_waited_out_its_bound_names_the_lock_and_who_holds_it() {
        let error = AptApplyError::StillHeld {
            held: Held {
                lock: lock::LISTS,
                by: lock::Holder::Process {
                    pid: 31438,
                    name: Some("packagekitd".into()),
                },
            },
            bound: lock::BOUND,
        };
        assert_eq!(
            error.to_string(),
            "/var/lib/apt/lists/lock is held by process 31438 (packagekitd), after a wait of 600s for apt's locks"
        );
    }

    /// Read with apt 3.0.4 in Debian 13, a lock held by another process
    /// at a time: `update` takes the lists' lock alone, and `install`
    /// dpkg's two and the archives'.
    #[test]
    fn each_apt_command_waits_for_every_lock_it_takes() {
        let update = AptOperation::Update;
        assert_eq!(update.command().to_string(), "apt-get update");
        assert_eq!(update.locks(), [lock::LISTS]);

        let install = AptOperation::Install {
            packages: vec!["curl".into(), "git".into()],
        };
        assert_eq!(install.command().to_string(), "apt-get install -y curl git");
        assert_eq!(
            install.locks(),
            [lock::DPKG_FRONTEND, lock::DPKG, lock::ARCHIVES]
        );
    }
}
