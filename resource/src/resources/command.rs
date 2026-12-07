use std::{fmt::Display, str::FromStr};

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command as RunCommand, CommandError as RunCommandError, ExitUnderSudo};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::command::{CommandExecutor, CommandOperation},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{AtomKey, ChangeKind, Offline, ResourceChangeTrait, ResourceType};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CommandParams {
    Install {
        is_installed: Option<String>,
        install: String,
        uninstall: Option<String>,
        /// When set, both the `is_installed` probe and the `install` /
        /// `uninstall` shell-outs run under `sudo -n`. Mirrors the
        /// `sudo: true` opt-in on `@resource/file` /
        /// `@resource/directory` for plans that need to `sed -i` a
        /// root-owned config or `timedatectl set-timezone` without
        /// wrapping every command string by hand.
        ///
        /// Probe asymmetry: `is_installed` is split into words and
        /// handed to no shell as a line, so under sudo it is one
        /// program and its arguments
        /// (`lusid_cmd::Command::ask_under_sudo`), where a name the
        /// shell has built in, such as `test`, is the shell's. Plan
        /// authors who want shell features in the probe (`&&`, pipes,
        /// globs) must write `sh -c "..."` themselves. The install/uninstall side runs
        /// through `Shell` and gets `sudo -n sh -c "..."`.
        sudo: bool,
    },
    Uninstall {
        is_installed: Option<String>,
        install: Option<String>,
        uninstall: String,
        /// See [`CommandParams::Install::sudo`].
        sudo: bool,
    },
}

impl DeclaredParams for CommandParams {
    const MEANS: &'static str = "A thing no other type manages, installed or uninstalled by a shell command the plan gives.";

    const SHAPES: &'static [Shape] = {
        const IS_INSTALLED: Param = Param::new(
            "is_installed",
            Kind::String,
            "A command that exits 0 where the thing is installed, run with no shell. It is the probe, so a preview runs it too: write one that only reads. Left out, neither `install` nor `uninstall` ever runs.",
        );
        const INSTALL: Param = Param::new(
            "install",
            Kind::String,
            "The shell command that installs the thing.",
        );
        const UNINSTALL: Param = Param::new(
            "uninstall",
            Kind::String,
            "The shell command that uninstalls the thing.",
        );
        const SUDO: Param = Param::new(
            "sudo",
            Kind::Boolean,
            "True to run each command under `sudo -n`. False where it is left out.",
        );
        &[
            Shape::when(
                "status",
                "install",
                "The thing is installed: `install` runs where `is_installed` fails.",
                &[INSTALL],
                &[IS_INSTALLED, UNINSTALL, SUDO],
            ),
            Shape::when(
                "status",
                "uninstall",
                "The thing is not installed: `uninstall` runs where `is_installed` passes.",
                &[UNINSTALL],
                &[IS_INSTALLED, INSTALL, SUDO],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let status = fields.take_discriminator("status", &["install", "uninstall"])?;
        Ok(match status {
            "install" => CommandParams::Install {
                is_installed: fields.optional_string("is_installed")?,
                install: fields.required_string("install")?,
                uninstall: fields.optional_string("uninstall")?,
                sudo: fields.optional_bool("sudo")?.unwrap_or(false),
            },
            "uninstall" => CommandParams::Uninstall {
                is_installed: fields.optional_string("is_installed")?,
                install: fields.optional_string("install")?,
                uninstall: fields.required_string("uninstall")?,
                sudo: fields.optional_bool("sudo")?.unwrap_or(false),
            },
            _ => unreachable!(),
        })
    }
}

impl Display for CommandParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            CommandParams::Install {
                is_installed,
                install,
                uninstall,
                sudo,
            } => {
                write!(
                    f,
                    "{}Command::Install(is_installed = {:?}, install = {}, uninstall = \
                     {:?})",
                    prefix(*sudo),
                    is_installed,
                    install,
                    uninstall
                )
            }
            CommandParams::Uninstall {
                is_installed,
                install,
                uninstall,
                sudo,
            } => {
                write!(
                    f,
                    "{}Command::Uninstall(is_installed = {:?}, install = {:?}, uninstall = \
                     {})",
                    prefix(*sudo),
                    is_installed,
                    install,
                    uninstall
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandStatus {
    Install,
    Uninstall,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandResource {
    pub status: CommandStatus,
    pub is_installed: Option<String>,
    pub install: Option<String>,
    pub uninstall: Option<String>,
    /// See [`CommandParams::Install::sudo`]. Propagated into the probe
    /// command in `state()` and into the emitted [`CommandOperation`] so
    /// both the `is_installed` check and the install/uninstall shell-out
    /// run under `sudo -n`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sudo: bool,
}

impl Display for CommandResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            status,
            is_installed,
            install,
            uninstall,
            sudo,
        } = self;

        let status = match status {
            CommandStatus::Install => "Install",
            CommandStatus::Uninstall => "Uninstall",
        };
        let prefix = if *sudo { "[sudo] " } else { "" };

        write!(
            f,
            "{prefix}Command::{status}(is_installed = {:?}, install = {:?}, uninstall \
             = {:?})",
            is_installed, install, uninstall
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CommandState {
    Installed,
    NotInstalled,
    /// The item has no `is_installed`, so nothing was run to find out. It
    /// is a state the probe read, and not the unknown of a change set,
    /// which is an atom whose probe could not be made.
    Unchecked,
}

impl Display for CommandState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CommandState::NotInstalled => write!(f, "Command::NotInstalled"),
            CommandState::Installed => write!(f, "Command::Installed"),
            CommandState::Unchecked => write!(f, "Command::Unchecked"),
        }
    }
}

#[derive(Error, Debug)]
pub enum CommandStateError {
    #[error(transparent)]
    Command(#[from] RunCommandError),

    #[error("failed to parse command: {0}")]
    ParseCommand(#[source] <RunCommand as FromStr>::Err),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CommandChange {
    Install {
        command: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Uninstall {
        command: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
}

impl Display for CommandChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            CommandChange::Install { command, sudo } => {
                write!(f, "{}Command::Install({command})", prefix(*sudo))
            }
            CommandChange::Uninstall { command, sudo } => {
                write!(f, "{}Command::Uninstall({command})", prefix(*sudo))
            }
        }
    }
}

impl ResourceChangeTrait for CommandChange {
    fn kind(&self) -> ChangeKind {
        match self {
            CommandChange::Install { .. } => ChangeKind::Added,
            CommandChange::Uninstall { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Command;

#[async_trait]
impl ResourceType for Command {
    const ID: &'static str = "command";

    type Params = CommandParams;
    type Resource = CommandResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let resource = match params {
            CommandParams::Install {
                is_installed,
                install,
                uninstall,
                sudo,
            } => CommandResource {
                status: CommandStatus::Install,
                is_installed,
                install: Some(install),
                uninstall,
                sudo,
            },
            CommandParams::Uninstall {
                is_installed,
                install,
                uninstall,
                sudo,
            } => CommandResource {
                status: CommandStatus::Uninstall,
                is_installed,
                install,
                uninstall: Some(uninstall),
                sudo,
            },
        };

        vec![CausalityTree::leaf(CausalityMeta::default(), resource)]
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    /// Nothing on the machine names what a command does, so the atom is
    /// keyed by where it is declared.
    fn key(_resource: &Self::Resource, path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, path.to_string())
    }

    type State = CommandState;
    type StateError = CommandStateError;

    /// The probe starts the program `is_installed` names, which the plan may
    /// itself put in place, or `sudo` under `sudo: true`. Under `sudo` the
    /// probe asks in a way that tells a program that is not there from one
    /// that ran, so a missing program is this error with `sudo` and without.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, CommandStateError::Command(error) if error.program_not_found())
    }

    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let Some(ref is_installed) = resource.is_installed else {
            return Ok(CommandState::Unchecked);
        };

        if is_installed.trim().is_empty() {
            return Ok(CommandState::Unchecked);
        };

        let mut cmd =
            RunCommand::from_str(is_installed).map_err(CommandStateError::ParseCommand)?;
        // Under `sudo` a non-zero exit is an answer only where `is_installed`
        // ran: a `sudo` that ran nothing exits non-zero too.
        let installed = if resource.sudo {
            cmd.ask_under_sudo().await?.exit == ExitUnderSudo::Zero
        } else {
            let output = cmd.output().await?;
            output.status.await?.success()
        };
        let state = if installed {
            CommandState::Installed
        } else {
            CommandState::NotInstalled
        };
        Ok(state)
    }

    type Change = CommandChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        let sudo = resource.sudo;
        match (&resource.status, state) {
            (CommandStatus::Install, CommandState::Installed) => None,
            (CommandStatus::Install, CommandState::NotInstalled) => resource
                .install
                .clone()
                .map(|command| CommandChange::Install { command, sudo }),
            (CommandStatus::Uninstall, CommandState::NotInstalled) => None,
            (CommandStatus::Uninstall, CommandState::Installed) => resource
                .uninstall
                .clone()
                .map(|command| CommandChange::Uninstall { command, sudo }),
            (_, CommandState::Unchecked) => None,
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        match change {
            CommandChange::Install { command, sudo }
            | CommandChange::Uninstall { command, sudo } => {
                vec![CausalityTree::leaf(
                    CausalityMeta::default(),
                    Operation::Command(CommandOperation {
                        command,
                        executor: CommandExecutor::Shell,
                        sudo,
                    }),
                )]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn change_propagates_sudo_into_command_change() {
        let resource = CommandResource {
            status: CommandStatus::Install,
            is_installed: Some("test -f /etc/foo".into()),
            install: Some("touch /etc/foo".into()),
            uninstall: None,
            sudo: true,
        };
        let change = Command::change(&resource, &CommandState::NotInstalled).expect("Some change");
        match change {
            CommandChange::Install { sudo, .. } => {
                assert!(sudo, "CommandChange::Install should carry sudo:true")
            }
            other => panic!("expected Install, got {other:?}"),
        }
    }

    #[test]
    fn operations_propagates_sudo_into_command_operation() {
        let change = CommandChange::Install {
            command: "touch /etc/foo".into(),
            sudo: true,
        };
        let ops = Command::operations(change);
        assert_eq!(ops.len(), 1);
        let op = match &ops[0] {
            CausalityTree::Leaf { node, .. } => node,
            _ => panic!("expected leaf"),
        };
        match op {
            Operation::Command(CommandOperation { sudo, .. }) => {
                assert!(*sudo, "CommandOperation should carry sudo:true")
            }
            other => panic!("expected Command, got {other:?}"),
        }
    }

    /// `serde(default)` on `sudo` lets older apply-stdio payloads (pre-sudo
    /// wire) round-trip through the new types as `sudo: false`. Pins the
    /// back-compat contract for `CommandResource` and `CommandChange`; the
    /// contract is the same on every other variant by construction.
    #[test]
    fn command_resource_back_compat_deserializes_missing_sudo_to_false() {
        let json = r#"{"status":"Install","is_installed":null,"install":"touch /tmp/foo","uninstall":null}"#;
        let resource: CommandResource = serde_json::from_str(json).expect("parse old payload");
        assert!(!resource.sudo);
    }

    #[test]
    fn command_change_back_compat_deserializes_missing_sudo_to_false() {
        let json = r#"{"Install":{"command":"touch /tmp/foo"}}"#;
        let change: CommandChange = serde_json::from_str(json).expect("parse old payload");
        match change {
            CommandChange::Install { sudo, .. } => assert!(!sudo),
            other => panic!("expected Install, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    /// [`written_keys`] declares its item at `web/item`. The commands and
    /// `sudo` have no part in the key.
    #[test]
    fn a_command_atom_s_key_is_its_item_s_path() {
        let install = CommandParams::Install {
            is_installed: Some("test -f /etc/foo".into()),
            install: "touch /etc/foo".into(),
            uninstall: None,
            sudo: true,
        };
        let uninstall = CommandParams::Uninstall {
            is_installed: None,
            install: None,
            uninstall: "rm /etc/bar".into(),
            sudo: false,
        };
        assert_eq!(written_keys::<Command>(install), ["command:web/item"]);
        assert_eq!(written_keys::<Command>(uninstall), ["command:web/item"]);
    }

    /// Two command atoms have one key only where two items have one path,
    /// which is an error of its own. They agree where every field is equal.
    #[test]
    fn two_command_atoms_of_one_path_agree_on_the_same_commands_run_the_same_way() {
        let install = |install: &str, sudo| {
            ResourceParams::Command(CommandParams::Install {
                is_installed: Some("test -f /etc/foo".into()),
                install: install.into(),
                uninstall: None,
                sudo,
            })
        };
        let touch = || install("touch /etc/foo", false);
        assert_eq!(agreement(touch(), touch()), ["command:web/item agrees"]);
        assert_eq!(
            agreement(touch(), install("touch /etc/bar", false)),
            ["command:web/item differs"]
        );
        assert_eq!(
            agreement(touch(), install("touch /etc/foo", true)),
            ["command:web/item differs"]
        );
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_command_atom_cannot_be_probed_yet_where_a_program_its_probe_starts_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Command::cannot_probe_yet(&error.into()))
            .await;
    }

    /// The case a plan can make for itself: `is_installed` names a program
    /// that an earlier item is still to write.
    #[tokio::test]
    async fn the_probe_of_a_command_whose_is_installed_program_is_not_written_yet_cannot_be_made_yet()
     {
        let dir = tempfile::tempdir().expect("a temp dir");
        let resource = CommandResource {
            status: CommandStatus::Install,
            is_installed: Some(dir.path().join("tool").display().to_string()),
            install: Some("true".into()),
            uninstall: None,
            sudo: false,
        };
        let mut ctx = lusid_ctx::Context::create(dir.path()).expect("a context");

        let error = Command::state(&mut ctx, &resource)
            .await
            .expect_err("the program is not there");

        assert!(Command::cannot_probe_yet(&error), "{error}");
    }

    /// An `is_installed` that is no command line is a mistake of the plan,
    /// and nothing an earlier item can mend.
    #[tokio::test]
    async fn the_probe_of_a_command_whose_is_installed_does_not_parse_has_failed() {
        let resource = CommandResource {
            status: CommandStatus::Install,
            is_installed: Some("sh -c 'unclosed".into()),
            install: Some("true".into()),
            uninstall: None,
            sudo: false,
        };
        let mut ctx = lusid_ctx::Context::create(std::path::Path::new("/")).expect("a context");

        let error = Command::state(&mut ctx, &resource)
            .await
            .expect_err("the quote is not closed");

        assert!(!Command::cannot_probe_yet(&error), "{error}");
    }

    #[test]
    fn a_command_atom_applies_offline_as_on_a_live_machine() {
        let params = CommandParams::Install {
            is_installed: None,
            install: "touch /etc/foo".into(),
            uninstall: None,
            sudo: true,
        };
        assert_eq!(
            crate::key::offline_answers::<Command>(params),
            [Offline::AsLive]
        );
    }
}
