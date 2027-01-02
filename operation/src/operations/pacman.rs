use async_trait::async_trait;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
    pin::Pin,
};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWriteExt, DuplexStream};
use tracing::info;

use self::fetched::{FetchError, Fetched, PutError};
use self::upgrade::NotAList;
use crate::spawn::{PIPE, spawn_checked, streamed};
use crate::{Offline, OperationType, Waiting};

pub mod fetched;
pub mod upgrade;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PacmanOperation {
    /// Fetch pacman's databases again and upgrade every package, what
    /// an install starts with: `pacman -Syu`. It is held to no version,
    /// and no change names what it upgrades.
    RefreshAndUpgrade,

    /// Upgrade every package pacman holds, a `pacman-upgrade` item's
    /// change: the machine's databases brought up to date, and then
    /// `pacman -Su`, which fetches none (`upgrade`).
    ///
    /// `packages` are those the upgrade was approved to install, each
    /// with the version it comes to. The operation fetches pacman's
    /// databases into a directory of its own (`fetched`) and reads there
    /// what pacman would install, before it starts the upgrade. Where
    /// that is another version of one, or a package they do not hold,
    /// it copies nothing and starts no upgrade: the servers hold newer
    /// versions than the probe read, or the machine's packages changed.
    /// Else it puts the databases it read in place as the machine's
    /// own, and upgrades from them.
    Upgrade {
        packages: Vec<Waiting>,
    },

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
    /// The command of an operation that runs one, before `sudo`. An
    /// upgrade reads what pacman would install first, and `upgrade` has
    /// its command.
    pub fn command(&self) -> Option<Command> {
        let mut cmd = Command::new("pacman");
        match self {
            PacmanOperation::RefreshAndUpgrade => {
                cmd.arg("-Syu").arg("--noconfirm").arg("--color=never");
            }
            PacmanOperation::Upgrade { .. } => return None,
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
        Some(cmd)
    }
}

/// Whether pacman wrote that it was refused memory: a line that opens
/// `alloc failure:`, as pacman 7.0.0 writes one. The catalogs of words
/// that Arch's pacman 7.1.0 ships for other locales do not hold it, so
/// it is the same in each.
///
/// Such a pacman goes on with what it could read, and its code does not
/// say so. Under a limit on its address space, a print of a package its
/// databases hold exited 1, as of one they do not.
///
/// Note(cc): under some limits it wrote no such line, and then reads as
/// if it had answered:
///
/// - A print said that it could not open a database (`No memory`) or
///   read one, and then that the package was not found.
/// - A query of an installed package said that it was not found.
/// - A query of every package wrote nothing and exited 1, which is a
///   list of none ([`listing`]).
///
/// The kernel refuses a process memory only under such a limit, or
/// where the machine does not overcommit: elsewhere it ends one by a
/// signal. Trigger: a machine of either kind that meets it.
pub fn refused_memory(stderr: &str) -> bool {
    stderr
        .lines()
        .any(|line| line.starts_with("alloc failure:"))
}

/// What `pacman -Q` wrote where it found no package to list, or
/// failed: `Some` with its stdout for a list, and `None` where it
/// failed. pacman 7.0.0 wrote nothing to either stream and exited 1
/// over a database that holds no package: that is a list of none, and
/// no failure. `code` is what it exited with, and `None` where a signal
/// ended it, which is a failure whatever it wrote.
///
/// So is one that was refused memory ([`refused_memory`]): under a
/// limit on its address space that pacman listed some of the packages
/// it held, and exited 0.
pub fn listing<'a>(code: Option<i32>, stdout: &'a str, stderr: &str) -> Option<&'a str> {
    if refused_memory(stderr) {
        return None;
    }
    match (code, stdout.is_empty() && stderr.is_empty()) {
        (Some(0), _) | (Some(1), true) => Some(stdout),
        _ => None,
    }
}

/// What `command`, a `pacman -Q` that lists every installed package,
/// printed, by [`listing`]: nothing where the database holds no
/// package, and an error where the query failed.
pub async fn listed(mut command: Command) -> Result<String, CommandError> {
    let outcome = command.outcome().await?;
    let stdout = String::from_utf8_lossy(&outcome.stdout);
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    match listing(outcome.status.code(), &stdout, &stderr) {
        Some(listed) => Ok(listed.to_owned()),
        None => Err(CommandError::Failure {
            command: command.to_string(),
            stderr: stderr.into_owned(),
        }),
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
            PacmanOperation::RefreshAndUpgrade => write!(f, "Pacman::RefreshAndUpgrade"),
            PacmanOperation::Upgrade { packages } => {
                write!(f, "Pacman::Upgrade({} package(s))", packages.len())
            }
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

    /// An upgrade would do more than was approved, by a print made just
    /// before it: `moved` are the packages pacman would install at
    /// another version than the approval held, and `added` those the
    /// approval did not hold. Nothing was upgraded.
    #[error("{}", upgrade::format_does_more(moved, added))]
    UpgradeDoesMore {
        moved: Vec<String>,
        added: Vec<String>,
    },

    /// The print made just before an upgrade is no list of packages.
    #[error(
        "{0}, so what pacman would upgrade cannot be held to what was approved, and nothing was \
         upgraded"
    )]
    UpgradeUnread(#[from] NotAList),

    /// The print made just before an upgrade names two packages that
    /// conflict, so pacman would fail on it. Nothing was upgraded.
    #[error("{0}")]
    UpgradeConflicts(#[from] upgrade::Conflicts),

    /// The fetch an upgrade's check reads from failed. Nothing was
    /// copied, and nothing was upgraded.
    #[error(
        "pacman's databases could not be fetched, so what pacman would upgrade cannot be held to \
         what was approved. The machine's databases are as they were, and nothing was upgraded: \
         {0}"
    )]
    UpgradeNotFetched(#[from] FetchError),

    /// The databases an upgrade's check read could not be put in place
    /// as the machine's own. Nothing was upgraded.
    #[error("{0}")]
    UpgradeNotPutInPlace(#[from] PutError),

    /// The upgrade failed once the machine's databases were brought up
    /// to date: the machine stands fetched and not upgraded.
    #[error(
        "the upgrade failed after the machine's databases were brought up to date, so the \
         machine stands fetched and not upgraded, which Arch does not support: its databases \
         are newer than its packages. Install nothing there until `sudo pacman -Su`, typed on \
         the machine, has made the upgrade or said why it cannot: {0}"
    )]
    FetchedAndNotUpgraded(#[source] CommandError),
}

impl From<upgrade::ReadError> for PacmanApplyError {
    fn from(error: upgrade::ReadError) -> Self {
        match error {
            upgrade::ReadError::Command(error) => Self::Command(error),
            upgrade::ReadError::NotAList(error) => Self::UpgradeUnread(error),
            upgrade::ReadError::Conflicts(conflicts) => Self::UpgradeConflicts(conflicts),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Pacman;

#[async_trait]
impl OperationType for Pacman {
    type Operation = PacmanOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    /// An item's upgrade is one operation, ahead of every other, so
    /// that it meets the packages its probe read: an install's own
    /// `pacman -Syu` behind it then fetches the databases again and
    /// upgrades what they bring, which no change names.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        let mut refresh_and_upgrade = false;
        let mut upgraded: BTreeMap<String, Waiting> = BTreeMap::new();
        let mut install: BTreeSet<String> = BTreeSet::new();
        let mut remove: BTreeSet<String> = BTreeSet::new();

        for operation in operations {
            match operation {
                PacmanOperation::RefreshAndUpgrade => {
                    refresh_and_upgrade = true;
                }
                PacmanOperation::Upgrade { packages } => {
                    for waiting in packages {
                        upgraded.insert(waiting.package.clone(), waiting);
                    }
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
        if !upgraded.is_empty() {
            operations.push(PacmanOperation::Upgrade {
                packages: upgraded.into_values().collect(),
            });
        }
        if refresh_and_upgrade {
            operations.push(PacmanOperation::RefreshAndUpgrade);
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
    type ApplyStdout = Pin<Box<dyn AsyncRead + Send + 'static>>;
    type ApplyStderr = Pin<Box<dyn AsyncRead + Send + 'static>>;

    /// Every operation but an item's upgrade is one command, whose own
    /// output is the operation's. An upgrade reads before it runs, so
    /// its command's output is passed on through a pipe of the
    /// operation's own.
    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[pacman] {operation}");
        let approved = match operation {
            PacmanOperation::Upgrade { packages } => packages.clone(),
            PacmanOperation::RefreshAndUpgrade
            | PacmanOperation::Install { .. }
            | PacmanOperation::Remove { .. } => {
                let command = operation
                    .command()
                    .expect("every operation but an item's upgrade runs one command");
                let (output, stdout, stderr) = spawn_checked(command.sudo()).await?;
                return Ok((output, Box::pin(stdout), Box::pin(stderr)));
            }
        };
        let (stdout, mut stdout_in) = tokio::io::duplex(PIPE);
        let (stderr, mut stderr_in) = tokio::io::duplex(PIPE);
        let output = Box::pin(async move {
            let result = upgrade_what_waits(&approved, &mut stdout_in, &mut stderr_in).await;
            // End both streams, which the worker reads to their ends. A
            // stream the worker stopped reading is the worker's to report.
            let _ = stdout_in.shutdown().await;
            let _ = stderr_in.shutdown().await;
            result
        });
        Ok((output, Box::pin(stdout), Box::pin(stderr)))
    }
}

/// Upgrade what waits of `approved`, the packages an upgrade's change
/// named, the upgrade's output passed on into `stdout` and `stderr`.
///
/// It fetches pacman's databases into a directory of its own first,
/// which is removed however the upgrade ended (`Fetched::with`).
async fn upgrade_what_waits(
    approved: &[Waiting],
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), PacmanApplyError> {
    Fetched::with(async |fetched| upgrade_from(fetched, approved, stdout, stderr).await).await
}

/// Upgrade what waits of `approved` by the databases of `fetched`.
///
/// It reads there what pacman would install, as the worker's user, and
/// takes the command of that reading (`upgrade::checked`), which is
/// none where it is more than was approved, and none where nothing
/// waits by now: either way nothing is copied, and no `pacman` that
/// writes is started. Where there is one, the databases that were read
/// are put in place as the machine's own, and the command then runs
/// from them. No database is fetched after the reading.
async fn upgrade_from(
    fetched: &Fetched,
    approved: &[Waiting],
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), PacmanApplyError> {
    let installed = upgrade::installed().await?;
    let now = upgrade::read(&installed, fetched).await?;
    let Some(command) = upgrade::checked(approved, &now)? else {
        return Ok(());
    };
    fetched.put_in_place().await?;
    let upgraded = streamed(command.sudo(), stdout, stderr).await;
    upgraded.map_err(PacmanApplyError::FetchedAndNotUpgraded)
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
        let said = |operation: &PacmanOperation| {
            let command = operation.command().expect("it runs one command");
            command.to_string()
        };
        assert_eq!(
            said(&remove),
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
            said(&install),
            "pacman -S --noconfirm --needed '--color=never' -- app"
        );
        assert_eq!(
            said(&PacmanOperation::RefreshAndUpgrade),
            "pacman -Syu --noconfirm '--color=never'"
        );
        // An item's upgrade fetches and reads before it runs: `upgrade`
        // has its command, and it says how many packages it was
        // approved for.
        let upgrade = PacmanOperation::Upgrade {
            packages: vec![waiting("app", "1.1-1")],
        };
        assert!(upgrade.command().is_none());
        assert_eq!(upgrade.to_string(), "Pacman::Upgrade(1 package(s))");
    }

    fn waiting(package: &str, to: &str) -> Waiting {
        Waiting {
            package: package.to_owned(),
            from: Some("1.0-1".to_owned()),
            to: to.to_owned(),
        }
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
            PacmanOperation::RefreshAndUpgrade,
            PacmanOperation::Remove {
                packages: vec!["app".into(), "lib-a".into()],
            },
        ]);
        let said: Vec<String> = merged.iter().map(PacmanOperation::to_string).collect();
        assert_eq!(
            said,
            [
                "Pacman::RefreshAndUpgrade",
                "Pacman::Remove(packages = [app, lib-a, plugin])",
                "Pacman::Install(packages = [git])"
            ]
        );
    }

    /// An item's upgrade is one operation however many items asked,
    /// each package once, and it runs first of its operation epoch:
    /// ahead of the `pacman -Syu` an install starts with, which would
    /// upgrade what no change named before the upgrade read it.
    #[test]
    fn an_item_s_upgrade_is_one_operation_ahead_of_an_install_s_own_refresh_and_upgrade() {
        let upgrade = |packages: &[(&str, &str)]| PacmanOperation::Upgrade {
            packages: packages
                .iter()
                .map(|(package, to)| waiting(package, to))
                .collect(),
        };
        let merged = Pacman::merge(vec![
            PacmanOperation::Install {
                packages: vec!["git".into()],
            },
            PacmanOperation::RefreshAndUpgrade,
            upgrade(&[("other", "1.0-2"), ("app", "1.1-1")]),
            upgrade(&[("app", "1.1-1")]),
        ]);
        let said: Vec<String> = merged.iter().map(PacmanOperation::to_string).collect();
        assert_eq!(
            said,
            [
                "Pacman::Upgrade(2 package(s))",
                "Pacman::RefreshAndUpgrade",
                "Pacman::Install(packages = [git])"
            ]
        );
        assert!(matches!(
            &merged[0],
            PacmanOperation::Upgrade { packages }
                if *packages == [waiting("app", "1.1-1"), waiting("other", "1.0-2")]
        ));
    }

    /// A fetch that failed ahead of an upgrade's check says that nothing
    /// was copied and nothing upgraded, and then why.
    #[test]
    fn a_fetch_that_failed_ahead_of_an_upgrade_s_check_says_that_the_machine_s_databases_are_as_they_were()
     {
        let not_fetched = FetchError::NotFetched {
            repository: "extra".to_owned(),
        };
        let said = PacmanApplyError::from(not_fetched).to_string();
        assert!(
            said.starts_with(
                "pacman's databases could not be fetched, so what pacman would upgrade cannot be \
                 held to what was approved. The machine's databases are as they were, and \
                 nothing was upgraded: pacman's fetch ended well and left no database for the \
                 repository extra"
            ),
            "{said}"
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
