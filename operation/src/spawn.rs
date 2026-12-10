//! Spawning the command an operation runs, so that a command that fails is
//! an operation that fails.

use std::pin::Pin;
use std::process::ExitStatus;

use lusid_cmd::{Command, CommandError, CommandOutput};
use tokio::process::{ChildStderr, ChildStdout};

/// The future an operation returns for its command.
pub type CommandFuture<E> = Pin<Box<dyn Future<Output = Result<(), E>> + Send + 'static>>;

/// Spawn `cmd` and return a future that resolves once it exits, beside its
/// live stdout and stderr. The future resolves to a
/// [`CommandError::Status`] naming the command and the status when the
/// command does not exit successfully, so the worker reports the operation
/// failed and runs none that need it.
///
/// Every operation that shells out goes through here, or through
/// [`spawn_read`] where one exit of its command says more than that it
/// failed. A command whose non-zero exit is a fact to read, such as a
/// probe, uses [`Command::outcome`] or [`Command::handle`] instead.
///
/// `E` is the caller's `ApplyError`, which each operation family maps
/// `CommandError` into.
pub async fn spawn_checked<E>(
    cmd: Command,
) -> Result<(CommandFuture<E>, ChildStdout, ChildStderr), E>
where
    E: From<CommandError> + Send + 'static,
{
    let command = cmd.to_string();
    spawn_read(cmd, move |status| {
        if !status.success() {
            return Err(E::from(CommandError::Status { command, status }));
        }
        Ok(())
    })
    .await
}

/// [`spawn_checked`], for a command whose exit the operation reads itself:
/// the future resolves to what `read` makes of the status, so `read` is
/// what says that an unsuccessful exit failed the operation.
pub async fn spawn_read<E>(
    mut cmd: Command,
    read: impl FnOnce(ExitStatus) -> Result<(), E> + Send + 'static,
) -> Result<(CommandFuture<E>, ChildStdout, ChildStderr), E>
where
    E: From<CommandError> + Send + 'static,
{
    let CommandOutput {
        stdout,
        stderr,
        stdin,
        status,
        id: _,
    } = cmd.output().await?;
    // Nothing writes to an operation's command, so it reads end of input at
    // once rather than waiting on a pipe that never fills.
    drop(stdin);
    let future: CommandFuture<E> = Box::pin(async move { read(status.await?) });
    Ok((future, stdout, stderr))
}
