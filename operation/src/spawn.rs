//! Spawning the command an operation runs, so that a command that fails is
//! an operation that fails.

use std::pin::Pin;
use std::process::ExitStatus;

use lusid_cmd::{Command, CommandError, CommandOutput};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream};
use tokio::process::{ChildStderr, ChildStdout};

/// The future an operation returns for its command.
pub type CommandFuture<E> = Pin<Box<dyn Future<Output = Result<(), E>> + Send + 'static>>;

/// Spawn `cmd` and return a future that resolves once it exits, beside its
/// live stdout and stderr. The future resolves to a
/// [`CommandError::Status`] naming the command and the status when the
/// command does not exit successfully, so the worker reports the operation
/// failed and runs none that need it.
///
/// Every operation that shells out goes through here, through
/// [`spawn_read`] where one exit of its command says more than that it
/// failed, or through [`streamed`] and [`passed_on`] where it passes
/// its command's output on. A command whose non-zero exit is a fact to
/// read, such as a probe, uses [`Command::outcome`] or
/// [`Command::handle`] instead.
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

/// How many bytes of a command's output wait for the worker to read
/// them, in an operation that passes its commands' output on: one that
/// runs more than one command, or that reads whether its command
/// printed.
pub(crate) const PIPE: usize = 64 * 1024;

/// Run `command` to its end, its output passed on into `stdout` and
/// `stderr`: one command of an operation that runs several, as an apt
/// operation and an upgrade of Homebrew's do. A command that does not
/// exit successfully is an error.
pub(crate) async fn streamed(
    mut command: Command,
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), CommandError> {
    let PassedOn { status, .. } = passed_on(&mut command, stdout, stderr).await?;
    if !status.success() {
        let command = command.to_string();
        return Err(CommandError::Status { command, status });
    }
    Ok(())
}

/// How a command that [`passed_on`] ran to its end ended.
pub(crate) struct PassedOn {
    pub status: ExitStatus,

    /// Whether the command wrote no byte on its stdout and none on its
    /// stderr. It is `false` where a stream was not passed on to its
    /// end, since nothing then says what the command wrote.
    pub printed_nothing: bool,
}

/// Start `command` and run it to its end, its output passed on into
/// `stdout` and `stderr`. However it exits is the caller's to read:
/// [`streamed`] is the one for a command whose every unsuccessful exit
/// is a failure.
pub(crate) async fn passed_on(
    command: &mut Command,
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<PassedOn, CommandError> {
    let CommandOutput {
        stdout: child_stdout,
        stderr: child_stderr,
        stdin,
        status,
        id: _,
    } = command.output().await?;
    // Nothing writes to the command, so it reads end of input at once.
    drop(stdin);
    let (status, on_stdout, on_stderr) = tokio::join!(
        status,
        pass_on(child_stdout, stdout),
        pass_on(child_stderr, stderr),
    );
    let printed_nothing = on_stdout == Some(0) && on_stderr == Some(0);
    Ok(PassedOn {
        status: status?,
        printed_nothing,
    })
}

/// Pass a command's output on to the operation's stream, and give how
/// many bytes it was, or `None` where it was not passed on to its end.
/// A stream the worker stopped reading is the worker's to report: the
/// command's pipe is let go then, as it would be were the worker reading
/// it directly, so the command is never left blocked on a full one.
async fn pass_on(
    mut from: impl AsyncRead + Unpin,
    to: &mut (impl AsyncWrite + Unpin),
) -> Option<u64> {
    tokio::io::copy(&mut from, to).await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
