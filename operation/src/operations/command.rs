use async_trait::async_trait;
use lusid_cmd::{Command as RunCommand, CommandError as RunCommandError};
use lusid_ctx::Context;
use lusid_params::{ParamsContext, ParseError, ParseParams, QuotedValue, StructFields};
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fmt::Display, pin::Pin, str::FromStr};
use thiserror::Error;
use tokio::process::{ChildStderr, ChildStdout};
use tracing::info;

use crate::spawn::spawn_checked;
use crate::{Offline, OperationType};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandExecutor {
    Direct,
    Shell,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommandOperation {
    pub command: String,
    pub executor: CommandExecutor,
    /// When set, the shell-out runs under `sudo -A`. Mirrors the
    /// `sudo: true` opt-in on `@resource/file` / `@resource/directory`:
    /// lets a worker that runs as a non-root user, as in an apply on this
    /// machine, shell out as root for commands that touch root-owned
    /// paths without needing the operator to wrap every `install:` string
    /// by hand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sudo: bool,
}

impl ParseParams for CommandOperation {
    fn parse_params(
        value: Spanned<Value>,
        ctx: &ParamsContext,
    ) -> Result<Self, Spanned<ParseError>> {
        let mut fields = StructFields::new(value, ctx)?;
        let command = fields.required_string("command")?;
        let executor = fields
            .optional("executor", parse_executor)?
            .unwrap_or(CommandExecutor::Shell);
        let sudo = fields.optional_bool("sudo")?.unwrap_or(false);
        fields.finish()?;
        Ok(CommandOperation {
            command,
            executor,
            sudo,
        })
    }
}

fn parse_executor(value: Spanned<Value>) -> Result<CommandExecutor, Spanned<ParseError>> {
    let (inner, span) = value.take();
    let Value::String(got) = inner else {
        return Err(Spanned::new(
            ParseError::TypeMismatch {
                expected: "string (\"shell\" or \"direct\")",
                got: QuotedValue::new(inner),
            },
            span,
        ));
    };
    match got.as_str() {
        "shell" => Ok(CommandExecutor::Shell),
        "direct" => Ok(CommandExecutor::Direct),
        _ => Err(Spanned::new(
            ParseError::UnknownDiscriminator {
                key: "executor",
                got: QuotedValue::new(Value::String(got)),
                expected: vec!["shell", "direct"],
            },
            span,
        )),
    }
}

impl Display for CommandOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let CommandOperation { command, sudo, .. } = self;
        let prefix = if *sudo { "[sudo] " } else { "" };
        write!(f, "{prefix}Command({command})")
    }
}

#[derive(Error, Debug)]
pub enum CommandApplyError {
    #[error("failed to parse command: {0}")]
    ParseCommand(#[source] <RunCommand as FromStr>::Err),

    #[error(transparent)]
    RunCommand(#[from] RunCommandError),
}

#[derive(Debug, Clone)]
pub struct Command;

#[async_trait]
impl OperationType for Command {
    type Operation = CommandOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::AsLive
    }

    // Dedup identical `(command, executor)` ops within an epoch. This is the
    // mechanism by which N inline `on_change: @operation/command` ops fanning
    // out from sibling resources collapse to a single execution. Order is
    // preserved across distinct ops (first-seen wins for duplicates).
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(operations.len());
        for op in operations {
            if seen.insert(op.clone()) {
                out.push(op);
            }
        }
        out
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = CommandApplyError;
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        let CommandOperation {
            command,
            executor,
            sudo,
        } = operation;
        info!(sudo, "[command] run: {command}");

        let cmd = match executor {
            CommandExecutor::Direct => {
                RunCommand::from_str(command).map_err(CommandApplyError::ParseCommand)
            }
            CommandExecutor::Shell => Ok(RunCommand::new_sh(command)),
        }?;
        spawn_checked(if *sudo { cmd.sudo() } else { cmd }).await
    }
}

#[cfg(test)]
mod tests {
    // Rests on `sh`, as the tests that use it do.
    #[cfg(unix)]
    use tempfile::tempdir;

    // Rests on `sh`, as the tests that use it do.
    #[cfg(unix)]
    use lusid_ctx::Paths;

    use super::*;

    #[test]
    fn a_command_operation_runs_offline_as_on_a_live_machine() {
        for sudo in [false, true] {
            let operation = CommandOperation {
                command: "systemctl daemon-reload".into(),
                executor: CommandExecutor::Shell,
                sudo,
            };
            assert_eq!(Command::offline(&operation), Offline::AsLive);
        }
    }

    /// Apply a command operation run as the test's own user, and await its
    /// future to the end.
    // Rests on `sh`, as the tests that use it do.
    #[cfg(unix)]
    async fn apply_to_end(
        command: &str,
        executor: CommandExecutor,
    ) -> Result<(), CommandApplyError> {
        let dir = tempdir().unwrap();
        let paths = Paths::new(
            dir.path().join("data"),
            dir.path().join("cache"),
            dir.path().join("runtime"),
            dir.path().join("state"),
        );
        let mut ctx = Context::with_paths(dir.path(), paths);
        let operation = CommandOperation {
            command: command.to_string(),
            executor,
            sudo: false,
        };
        let (output, _stdout, _stderr) = Command::apply(&mut ctx, &operation).await?;
        tokio::time::timeout(std::time::Duration::from_secs(10), output)
            .await
            .expect("the command must exit")
    }

    // Rests on `sh`, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_exits_one_fails_naming_the_command_and_status() {
        let cases = [
            (CommandExecutor::Shell, "exit 1", "sh -c 'exit 1'"),
            (CommandExecutor::Direct, "sh -c 'exit 1'", "sh -c 'exit 1'"),
        ];
        for (executor, command, shown) in cases {
            let error = match apply_to_end(command, executor.clone()).await {
                Err(error) => error,
                Ok(()) => panic!("{executor:?}: expected a status error, got Ok"),
            };
            match &error {
                CommandApplyError::RunCommand(RunCommandError::Status {
                    command: named,
                    status,
                }) => {
                    assert_eq!(named, shown, "{executor:?}");
                    assert_eq!(status.code(), Some(1), "{executor:?}");
                }
                other => panic!("{executor:?}: expected a status error, got {other:?}"),
            }
            // The message the worker streams for the failed operation.
            assert_eq!(
                crate::OperationApplyError::Command(error).to_string(),
                format!("command operation failed: command failed: {shown} (exit status: 1)"),
                "{executor:?}"
            );
        }
    }

    // Rests on `sh`, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_exits_zero_succeeds() {
        apply_to_end("exit 0", CommandExecutor::Shell)
            .await
            .unwrap();
        apply_to_end("sh -c 'exit 0'", CommandExecutor::Direct)
            .await
            .unwrap();
    }

    #[test]
    fn merge_dedups_identical_commands() {
        let op = CommandOperation {
            command: "echo hi".to_string(),
            executor: CommandExecutor::Shell,
            sudo: false,
        };
        let out = Command::merge(vec![op.clone(), op.clone(), op]);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn merge_distinguishes_executor() {
        // Same command string under different executors are different ops.
        let shell = CommandOperation {
            command: "ls".to_string(),
            executor: CommandExecutor::Shell,
            sudo: false,
        };
        let direct = CommandOperation {
            command: "ls".to_string(),
            executor: CommandExecutor::Direct,
            sudo: false,
        };
        assert_eq!(Command::merge(vec![shell, direct]).len(), 2);
    }

    #[test]
    fn merge_distinguishes_sudo() {
        // Same command string with vs without sudo are different ops -
        // running `systemctl reload nginx` as the operator and as root are
        // genuinely different actions.
        let plain = CommandOperation {
            command: "systemctl reload nginx".to_string(),
            executor: CommandExecutor::Shell,
            sudo: false,
        };
        let elevated = CommandOperation {
            command: "systemctl reload nginx".to_string(),
            executor: CommandExecutor::Shell,
            sudo: true,
        };
        assert_eq!(Command::merge(vec![plain, elevated]).len(), 2);
    }

    /// `serde(default)` on `sudo` lets older apply-stdio payloads (pre-sudo
    /// wire) round-trip as `sudo: false`. Pins the back-compat contract.
    #[test]
    fn command_operation_back_compat_deserializes_missing_sudo_to_false() {
        let json = r#"{"command":"echo hi","executor":"shell"}"#;
        let op: CommandOperation = serde_json::from_str(json).expect("parse old payload");
        assert!(!op.sudo);
    }
}
