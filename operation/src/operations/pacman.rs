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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PacmanOperation {
    Upgrade,
    Install {
        packages: Vec<String>,
    },
    /// Remove each of `packages`, by name, and no other package: every
    /// package the removal was approved to take is named here. pacman
    /// removes a package's files and saves a configuration file that was
    /// changed beside its place, as `<file>.pacsave` (`REMOVE`).
    Remove {
        packages: Vec<String>,
    },
}

/// The words of a removal that takes the packages it names and nothing
/// more. Read in pacman(8) of pacman 7.0.0, "Remove Options", and run
/// with that pacman over a scratch root:
///
/// - With none of `--cascade`, `--recursive` and `--unneeded`, a remove
///   takes its targets alone. Where an installed package requires one of
///   them it removes nothing, and fails with `removing <target> breaks
///   dependency '<name>' required by <package>`.
/// - It is given no `--nosave`, the one flag that has pacman "ignore
///   file backup designations": "Most configuration files will be saved
///   with a .pacsave extension unless the --nosave option is used." A
///   file of a package's `backup` list that was changed is renamed to
///   `<file>.pacsave`, and one that was not changed goes with the
///   package. No flag leaves such a file in its place: `--dbonly` leaves
///   every file of the package.
/// - pacman.conf(5) has no option that turns `--nosave` on. Its
///   `HoldPkg` has pacman ask before a listed package is removed, and
///   under `--noconfirm` that removal is not made.
pub const REMOVE: [&str; 3] = ["-R", "--noconfirm", "--color=never"];

impl PacmanOperation {
    /// The command the operation runs, before `sudo`.
    pub fn command(&self) -> Command {
        let mut cmd = Command::new("pacman");
        match self {
            PacmanOperation::Upgrade => {
                cmd.arg("-Syu").arg("--noconfirm").arg("--color=never");
            }
            PacmanOperation::Install { packages } => {
                cmd.arg("-S")
                    .arg("--noconfirm")
                    .arg("--needed")
                    .arg("--color=never")
                    .arg("--")
                    .args(packages);
            }
            PacmanOperation::Remove { packages } => {
                cmd.args(REMOVE).arg("--").args(packages);
            }
        }
        cmd
    }
}

/// A `pacman` that only prints the names of the packages a transaction
/// would hold, one to a line, and changes nothing: `words` open it, as
/// `-S` or `-R --cascade`, and `packages` are its targets.
///
/// Read in pacman(8) of pacman 7.0.0: `--print` has pacman "only print
/// the targets instead of performing the actual operation (sync, remove
/// or upgrade)", and `--print-format`'s `%n` is "pkgname". Run with that
/// pacman over a scratch root, as a user who is not root: it wrote
/// nothing there, and printed the same while another process held the
/// database's lock. The targets it prints are the whole transaction:
/// for `-S`, each package an install would add, and none where the
/// target is installed and `--needed` is given; for `-R --cascade`, each
/// target and each package that requires one; for `-R --cascade
/// --recursive`, also each dependency of those that no other package
/// requires and that was not installed explicitly.
///
/// `--noconfirm` has it ask nothing: where a target is one pacman.conf
/// lists as `HoldPkg`, pacman asks before it goes on, and with the flag
/// it takes its own answer, a no, and fails.
pub fn print(words: &[&str], packages: &[String]) -> Command {
    let mut cmd = Command::new("pacman");
    cmd.args(words)
        .args(["--noconfirm", "--print", "--print-format", "%n", "--"])
        .args(packages);
    cmd
}

/// The packages a [`print`] named, read off its stdout: one to a line,
/// in pacman's order, each once.
pub fn printed(stdout: &str) -> Vec<String> {
    let mut packages: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let package = line.trim();
        if !package.is_empty() && !packages.iter().any(|held| held == package) {
            packages.push(package.to_owned());
        }
    }
    packages
}

impl Display for PacmanOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanOperation::Upgrade => write!(f, "Pacman::Upgrade"),
            PacmanOperation::Install { packages } => {
                write!(f, "Pacman::Install(packages = [{}])", packages.join(", "))
            }
            PacmanOperation::Remove { packages } => {
                write!(f, "Pacman::Remove(packages = [{}])", packages.join(", "))
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum PacmanApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),
}

#[derive(Debug, Clone)]
pub struct Pacman;

#[async_trait]
impl OperationType for Pacman {
    type Operation = PacmanOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        let mut upgrade = false;
        let mut install: BTreeSet<String> = BTreeSet::new();
        let mut remove: BTreeSet<String> = BTreeSet::new();

        for operation in operations {
            match operation {
                PacmanOperation::Upgrade => {
                    upgrade = true;
                }
                PacmanOperation::Install { packages } => {
                    for package in packages {
                        install.insert(package);
                    }
                }
                PacmanOperation::Remove { packages } => {
                    remove.extend(packages);
                }
            }
        }

        let mut operations = Vec::new();
        if upgrade {
            operations.push(PacmanOperation::Upgrade);
        }
        // A removal comes before an install of the same operation epoch.
        // Each removal names every package it takes, and pacman takes no
        // other, so the removals merged take what each was approved to.
        if !remove.is_empty() {
            operations.push(PacmanOperation::Remove {
                packages: remove.into_iter().collect(),
            })
        }
        if !install.is_empty() {
            operations.push(PacmanOperation::Install {
                packages: install.into_iter().collect(),
            })
        }
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = PacmanApplyError;
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[pacman] {operation}");
        spawn_checked(operation.command().sudo()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The command names each package it takes and is given no flag
    /// that takes more: no cascade, no recursion, and no `--nosave`, so
    /// a configuration file that was changed is saved and not deleted.
    #[test]
    fn a_removal_s_command_names_each_package_it_takes_and_never_cascades_recurses_or_drops_a_saved_configuration_file()
     {
        let remove = PacmanOperation::Remove {
            packages: vec!["app".into(), "lib-a".into()],
        };
        assert_eq!(
            remove.command().to_string(),
            "pacman -R --noconfirm '--color=never' -- app lib-a"
        );
        assert_eq!(
            remove.to_string(),
            "Pacman::Remove(packages = [app, lib-a])"
        );

        let install = PacmanOperation::Install {
            packages: vec!["app".into()],
        };
        assert_eq!(
            install.command().to_string(),
            "pacman -S --noconfirm --needed '--color=never' -- app"
        );
        assert_eq!(
            PacmanOperation::Upgrade.command().to_string(),
            "pacman -Syu --noconfirm '--color=never'"
        );
    }

    /// The removals of an operation epoch are one command, as its
    /// installs are, and it runs before the install.
    #[test]
    fn the_removals_of_an_operation_epoch_merge_into_one_that_runs_before_its_install() {
        let merged = Pacman::merge(vec![
            PacmanOperation::Install {
                packages: vec!["git".into()],
            },
            PacmanOperation::Remove {
                packages: vec!["plugin".into(), "app".into()],
            },
            PacmanOperation::Upgrade,
            PacmanOperation::Remove {
                packages: vec!["app".into(), "lib-a".into()],
            },
        ]);
        let said: Vec<String> = merged.iter().map(PacmanOperation::to_string).collect();
        assert_eq!(
            said,
            [
                "Pacman::Upgrade",
                "Pacman::Remove(packages = [app, lib-a, plugin])",
                "Pacman::Install(packages = [git])"
            ]
        );
    }

    /// What `pacman -R --cascade --print --print-format %n -- lib-shared`
    /// printed, with pacman 7.0.0 run as a user over a scratch root in
    /// which `app` and `other` each depend on `lib-shared` and `plugin`
    /// on `app`: each package that requires a target, then the target.
    const CASCADE: &str = "plugin\nother\napp\nlib-shared\n";

    /// What `pacman -S --print --print-format %n -- app` printed there
    /// with nothing installed: what `app` depends on, then `app`.
    const INSTALL: &str = "lib-a\nlib-shared\napp\n";

    /// The reading gives every package pacman would remove, the ones
    /// that require a target among them, and every package an install
    /// would add. Where pacman prints nothing, as for an install of a
    /// package that is installed, it gives none.
    #[test]
    fn the_reading_of_a_printed_removal_gives_every_package_pacman_would_remove() {
        assert_eq!(printed(CASCADE), ["plugin", "other", "app", "lib-shared"]);
        assert_eq!(printed(INSTALL), ["lib-a", "lib-shared", "app"]);
        assert!(printed("").is_empty());
        // A package is listed once, and a blank line is none.
        assert_eq!(printed("app\n\n app \nlib-a\n"), ["app", "lib-a"]);
    }

    /// The print is told to print names alone, and its targets follow
    /// `--`, so a name is never read as a flag.
    #[test]
    fn a_print_names_its_targets_after_the_words_that_only_print() {
        let packages = ["app".to_owned(), "lib-a".to_owned()];
        assert_eq!(
            print(&["-R", "--cascade"], &packages).to_string(),
            "pacman -R --cascade --noconfirm --print --print-format '%n' -- app lib-a"
        );
    }
}
