use async_trait::async_trait;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt::Display, pin::Pin};
use thiserror::Error;
use tokio::process::{ChildStderr, ChildStdout};
use tracing::info;

use crate::spawn::spawn_checked;
use crate::{Offline, OperationType};

// TODO(cc): the AUR helper command is hardcoded to `paru`. `yay` and
// `pikaur` cover the same install surface, but their review-suppression
// flags differ - paru uses `--skipreview`, yay relies on bare
// `--noconfirm`, pikaur uses `--noedit` - so a future `helper` field on
// `AurParams` would route through a per-helper arg builder rather than
// re-using this exact command shape.
const AUR_HELPER: &str = "paru";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AurOperation {
    Install { packages: Vec<String> },
}

impl Display for AurOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AurOperation::Install { packages } => {
                write!(f, "Aur::Install(packages = [{}])", packages.join(", "))
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum AurApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),
}

#[derive(Debug, Clone)]
pub struct Aur;

#[async_trait]
impl OperationType for Aur {
    type Operation = AurOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        let mut install: BTreeSet<String> = BTreeSet::new();

        for operation in operations {
            match operation {
                AurOperation::Install { packages } => {
                    for package in packages {
                        install.insert(package);
                    }
                }
            }
        }

        let mut operations = Vec::new();
        if !install.is_empty() {
            operations.push(AurOperation::Install {
                packages: install.into_iter().collect(),
            })
        }
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = AurApplyError;
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        match operation {
            AurOperation::Install { packages } => {
                info!("[aur] install: {}", packages.join(", "));
                // Not wrapped in `.sudo()`: an AUR helper runs makepkg,
                // which refuses to build as root, so paru runs as the
                // worker's user and starts `sudo` itself, for the install
                // of what it built.
                //
                // That `sudo` has no terminal and is no child of the
                // worker, so whatever `sudo` granted the run, it asks
                // where the machine's `sudo` asks. With no `-A` it then
                // refuses: `a terminal is required to read the password`.
                // So paru is handed the helper the worker's own `sudo`
                // is, in its environment, and starts every `sudo` with
                // `-A` (`--sudoflags`, paru(8)): where `sudo` asks, the
                // helper gives the password the run holds, and where it
                // asks nothing no helper runs.
                //
                // `--sudoloop` has paru call `sudo` through a long build
                // (paru(8)). Run with paru 2.2.1, it calls `sudo` as it
                // starts too, so a `sudo` that grants nothing ends the
                // install before the build, where without the flag the
                // first `sudo` is the install's, after it.
                //
                // The loop's command is `true`, the one the run's start
                // tests (`lusid-apply/src/askpass.rs`), and not paru's
                // default `-v`: `-v` asks wherever one rule of the user
                // asks (sudoers(5), `verifypw`), so beside a `NOPASSWD`
                // rule it would ask where the run holds no password to
                // give. `true` renews what `sudo` granted as `-v` does
                // (`lusid-apply/README.md`, "The grant slides"). paru
                // 2.2.1 reads the command only after an `=`
                // (`src/command_line.rs`).
                let mut cmd = Command::new(AUR_HELPER).starts_sudo_itself();
                cmd.arg("-S")
                    .arg("--noconfirm")
                    .arg("--needed")
                    .arg("--skipreview")
                    .arg("--sudoloop=true")
                    .arg("--sudoflags")
                    .arg("-A")
                    .arg("--color=never")
                    .arg("--")
                    .args(packages);
                spawn_checked(cmd).await
            }
        }
    }
}
