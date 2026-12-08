//! Spawning the command an operation runs, so that a command that fails is
//! an operation that fails.

use std::pin::Pin;

use lusid_cmd::{Command, CommandError, CommandOutput};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};

/// The future an operation returns for its command.
pub type CommandFuture<E> = Pin<Box<dyn Future<Output = Result<(), E>> + Send + 'static>>;

/// Spawn `cmd` and return a future that resolves once it exits, beside its
/// live stdout and stderr. The future resolves to a
/// [`CommandError::Status`] naming the command and the status when the
/// command does not exit successfully, so the worker reports the operation
/// failed and runs none that need it.
///
/// Every operation that shells out goes through here. A command whose
/// non-zero exit is a fact to read, such as a probe, uses
/// [`Command::outcome`] or [`Command::handle`] instead.
///
/// `E` is the caller's `ApplyError`, which each operation family maps
/// `CommandError` into.
pub async fn spawn_checked<E>(
    cmd: Command,
) -> Result<(CommandFuture<E>, ChildStdout, ChildStderr), E>
where
    E: From<CommandError> + Send + 'static,
{
    let (future, stdout, stderr, stdin) = spawn_checked_reading::<E>(cmd).await?;
    // Nothing writes to the command, so it reads end of input at once
    // rather than waiting on a pipe that never fills.
    drop(stdin);
    Ok((future, stdout, stderr))
}

/// As [`spawn_checked`], for a command that reads what its operation
/// writes it: the command's stdin comes back too. The caller writes to it
/// and drops it, and the command reads end of input then. What is written
/// there is no word of the command, so no error names it.
pub async fn spawn_checked_reading<E>(
    mut cmd: Command,
) -> Result<(CommandFuture<E>, ChildStdout, ChildStderr, ChildStdin), E>
where
    E: From<CommandError> + Send + 'static,
{
    let command = cmd.to_string();
    let CommandOutput {
        stdout,
        stderr,
        stdin,
        status,
        id: _,
    } = cmd.output().await?;
    let future: CommandFuture<E> = Box::pin(async move {
        let status = status.await?;
        if !status.success() {
            return Err(E::from(CommandError::Status { command, status }));
        }
        Ok(())
    });
    Ok((future, stdout, stderr, stdin))
}
