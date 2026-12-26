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
use tracing::{info, warn};

use self::upgrade::OutdatedError;
use crate::spawn::{PIPE, spawn_checked, streamed};
use crate::{Offline, OperationType, Waiting};

pub mod upgrade;

/// Operations against Homebrew's `brew`, each as the user the worker runs
/// as and never under `sudo`: Homebrew refuses root
/// (`check-run-command-as-root` in `Library/Homebrew/brew.sh`).
///
/// A formula and a cask are two kinds of package, and one name can be
/// both, so each operation says which its packages are and `brew` is told
/// with `--formula` or `--cask`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BrewOperation {
    /// Refresh Homebrew, a `brew-refresh` item's change: `brew update`
    /// ([`refresh`]), which fetches the newest version of Homebrew
    /// itself and of each tap beside its package data, and fails where
    /// a fetch failed. Homebrew's own version is read before it and
    /// after ([`own_version`]), into the operation's output.
    Refresh,

    /// Install each of `packages`: formulae, or casks where `cask` is set.
    Install { packages: Vec<String>, cask: bool },

    /// Uninstall each of `packages`, and no other package: Homebrew is
    /// told to take no dependency with them ([`QUIET`]). Where an
    /// installed formula or cask depends on one of them `brew` refuses,
    /// and nothing is uninstalled (`check_for_dependents!` in
    /// `Library/Homebrew/uninstall.rb`, `check_dependent_casks` in
    /// `Library/Homebrew/cask/uninstall.rb`). A cask goes without
    /// `--zap`, so the files its application wrote for the user stay.
    Uninstall { packages: Vec<String>, cask: bool },

    /// Upgrade every package Homebrew holds that waits and is not
    /// pinned, formulae and casks (`upgrade`).
    ///
    /// `packages` are those the upgrade was approved to move, each with
    /// the version it comes to. The operation reads what waits once more
    /// before it starts a `brew upgrade`, and starts none where Homebrew
    /// would now install another version of one, or move a package they
    /// do not hold: Homebrew's package data was read again since the
    /// probe, or the machine's packages changed.
    Upgrade { packages: Vec<Waiting> },
}

/// The variables every `brew` lusid starts is given, so that it asks
/// nothing, removes no package it was not asked to and sends nothing.
/// They do not hold a refresh to that: `brew update` may migrate a
/// package as it refreshes ([`refresh`]).
/// Each is read in `https://docs.brew.sh/Manpage`, "Environment", of Homebrew
/// 7.0.21:
///
/// - `HOMEBREW_NO_ASK`: "If set, do not enable default ask mode." Ask
///   mode asks for a yes before an install that brings dependencies.
/// - `HOMEBREW_NO_AUTO_UPDATE`: "If set, do not automatically update
///   before running some commands, e.g. `brew install`, `brew upgrade`
///   or `brew tap`."
/// - `HOMEBREW_NO_ANALYTICS`: "If set, do not send analytics."
/// - `HOMEBREW_NO_ENV_HINTS`: "If set, do not print any hints about
///   changing Homebrew's behaviour with environment variables."
/// - `HOMEBREW_NO_INSTALL_CLEANUP`: an install never cleans up other
///   formulae after itself.
/// - `HOMEBREW_NO_AUTOREMOVE`: "If set, calls to `brew cleanup` and
///   `brew uninstall` will not automatically remove unused formula
///   dependents."
///
/// `HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK` is left unset, so an install
/// may still upgrade or reinstall an installed package that depends on
/// what it installs: "Unless `$HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK` is
/// set, `brew upgrade` or `brew reinstall` will be run for outdated
/// dependents" (the manual's `install`). The manual says of the variable
/// that it can cause more breakage, so lusid does not set it.
pub const QUIET: [(&str, &str); 6] = [
    ("HOMEBREW_NO_ASK", "1"),
    ("HOMEBREW_NO_AUTO_UPDATE", "1"),
    ("HOMEBREW_NO_ANALYTICS", "1"),
    ("HOMEBREW_NO_ENV_HINTS", "1"),
    ("HOMEBREW_NO_INSTALL_CLEANUP", "1"),
    ("HOMEBREW_NO_AUTOREMOVE", "1"),
];

/// A `brew` with `words` as its arguments, as every probe and operation
/// starts it: with [`QUIET`], with no `SUDO_ASKPASS` and with no
/// `HOMEBREW_FORCE_API_AUTO_UPDATE`.
///
/// `HOMEBREW_FORCE_API_AUTO_UPDATE`: "If set, update the Homebrew API
/// formula or cask data even if `$HOMEBREW_NO_AUTO_UPDATE` is set" (the
/// manual's "Environment", Homebrew 7.0.11). Left in a person's
/// environment it would have a probe fetch Homebrew's package data
/// again, so lusid takes it out. A line of a `brew.env` file is
/// Homebrew's own to read, over this and over [`QUIET`]
/// (`export_homebrew_env_file` in `bin/brew`).
///
/// Homebrew starts `sudo` itself for a cask whose installer needs root,
/// and passes it `-A` where `SUDO_ASKPASS` is set (the manual's
/// "Environment"). Taking the variable out keeps a helper the person's
/// environment names from opening a window that nothing answers, and
/// lusid names its own helper to no `brew`: the run's password goes to
/// the `sudo` lusid starts and to no other program.
pub fn brew<I, S>(words: I) -> Command
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut cmd = Command::new("brew");
    cmd.envs(QUIET)
        .env_remove("SUDO_ASKPASS")
        .env_remove("HOMEBREW_FORCE_API_AUTO_UPDATE")
        .args(words);
    cmd
}

/// The `brew` of a refresh: `brew update`, which fetches the newest
/// version of Homebrew itself and of each tap beside its package data.
///
/// Read in Homebrew 7.0.11, `Library/Homebrew/cmd/update.sh`, and run
/// under [`QUIET`] over that version on Linux and on a Mac, each time
/// in a Homebrew made for the run. It was run over no Homebrew in
/// Homebrew's standard place.
///
/// - **[`QUIET`] does not stop it.** `HOMEBREW_NO_AUTO_UPDATE` is read by
///   `auto-update` in `utils/auto-update.sh` and by `fetch_api_files!`
///   in `api.rb`, and `homebrew-update` reads it nowhere: its one
///   mention in `cmd/update.sh` is the text of a hint. Run so, Homebrew
///   went from 7.0.11 to 7.0.22.
/// - **It fails where a fetch failed, on Homebrew's usual road.** A
///   `git fetch` of Homebrew's own repository or of a tap that fails
///   writes "Fetching <directory> failed!" into a file, and a download
///   of the package data that fails writes "Failed to download <url>!"
///   there (`fetch_api_file`). `homebrew-update` then sets
///   `HOMEBREW_UPDATE_FAILED`, and `brew update-report` sets
///   `Homebrew.failed` for it. Run on Linux with a proxy that refused
///   every connection, it printed both lines and exited 1, with Homebrew
///   moved all the same to the newest tag it had fetched before: a
///   failed refresh may be part done. Four things are no failure to
///   it: the fetch from a mirror that `HOMEBREW_BREW_GIT_REMOTE` or
///   `HOMEBREW_CORE_GIT_REMOTE` names, whose outcome it does not read,
///   a repository with no `origin`, which it skips with a warning, a
///   rebase of a tap that failed, and a migration that failed, whose
///   `brew` it does not read the end of.
/// - **It names no version to come.** Homebrew goes to its newest tag.
///   In developer mode it moves its origin's default branch to that
///   branch's head, and a Homebrew that was on another branch is put
///   back on it (`HOMEBREW_UPDATE_TO_TAG`, set unless
///   `HOMEBREW_DEVELOPER` or `HOMEBREW_DEV_CMD_RUN` is). Lusid sets
///   none of the three and takes none out: which Homebrew a Mac
///   follows is its owner's.
/// - **What it prints does not say that Homebrew moved**, on the road
///   to a tag. Run so on Linux, it took Homebrew from 7.0.11 to 7.0.22
///   and printed "Already up-to-date.": `merge_or_rebase` checks the
///   newest tag out before it reads the revision it started from. On
///   the Mac, where a tap moved with it, it printed "Updated 1 tap" and
///   no word of Homebrew's own move. So the operation reads Homebrew's
///   version itself ([`own_version`]).
/// - **It does more than fetch.** `docs/reference/resources.md`,
///   `@resource/brew-refresh`, lists what was read: a package Homebrew
///   renamed or moved to another tap is migrated, which may install
///   one and runs a `brew cleanup` where a formula became a cask
///   (`migrate_tap_migration` in `cmd/update_report/reporter.rb`), the
///   formula `pkgconf` is reinstalled where it was built on another
///   macOS than the Mac now runs (`extend/os/mac/reinstall.rb`), and
///   what is uncommitted in Homebrew's repository or in a tap is
///   stashed, and put back in developer mode alone (`merge_or_rebase`). Never add `--force`
///   to mend a fetch: it migrates more (`cmd/update-report.rb`).
pub fn refresh() -> Command {
    brew(["update"])
}

/// The `brew` that reads Homebrew's own version: `brew --version`, whose
/// first line is `Homebrew <version>` ("Print the version numbers of
/// Homebrew, Homebrew/homebrew-core and Homebrew/homebrew-cask (if
/// tapped) to standard output", the manual of Homebrew 7.0.11). A
/// Homebrew that follows a branch prints how far past its last tag it
/// is.
pub fn own_version() -> Command {
    brew(["--version"])
}

/// The word that tells `brew` which kind of package its names are.
fn kind_flag(cask: bool) -> &'static str {
    if cask { "--cask" } else { "--formula" }
}

/// The word for a package's kind, which opens its name in an atom's key
/// and in Homebrew's version list.
pub fn kind(cask: bool) -> &'static str {
    if cask { "cask" } else { "formula" }
}

/// `package` named with its kind, so that `formula/docker` and
/// `cask/docker` are two names.
pub fn names(cask: bool, package: &str) -> String {
    format!("{}/{package}", kind(cask))
}

impl BrewOperation {
    /// The command of an operation that runs one: an install and an
    /// uninstall. The names come after `--`, which Homebrew's parser
    /// never reads as options (`split_non_options` in
    /// `Library/Homebrew/cli/parser.rb`). An upgrade reads what waits
    /// first, and `upgrade` has its commands. A refresh reads Homebrew's
    /// version around its own ([`refresh`]).
    pub fn command(&self) -> Option<Command> {
        let (verb, packages, cask) = match self {
            BrewOperation::Refresh => return None,
            BrewOperation::Install { packages, cask } => ("install", packages, *cask),
            BrewOperation::Uninstall { packages, cask } => ("uninstall", packages, *cask),
            BrewOperation::Upgrade { .. } => return None,
        };
        let mut cmd = brew([verb, kind_flag(cask), "--"]);
        cmd.args(packages);
        Some(cmd)
    }
}

impl Display for BrewOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = |cask: bool| if cask { "casks" } else { "formulae" };
        match self {
            BrewOperation::Refresh => write!(f, "Brew::Refresh"),
            BrewOperation::Install { packages, cask } => {
                let (kind, packages) = (kind(*cask), packages.join(", "));
                write!(f, "Brew::Install({kind} = [{packages}])")
            }
            BrewOperation::Uninstall { packages, cask } => {
                let (kind, packages) = (kind(*cask), packages.join(", "));
                write!(f, "Brew::Uninstall({kind} = [{packages}])")
            }
            BrewOperation::Upgrade { packages } => {
                write!(f, "Brew::Upgrade({} package(s))", packages.len())
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum BrewApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),

    /// An upgrade would do more than was approved, by a reading of what
    /// waits made just before it: `moved` are the packages Homebrew
    /// would take to another version than the approval held, and
    /// `added` those the approval did not hold. Nothing was upgraded.
    #[error("{}", upgrade::format_does_more(moved, added))]
    UpgradeDoesMore {
        moved: Vec<String>,
        added: Vec<String>,
    },

    /// The reading of what waits, made just before an upgrade, is none.
    #[error(
        "{0}, so what Homebrew would upgrade cannot be held to what was approved, and nothing \
         was upgraded"
    )]
    UpgradeUnread(#[from] OutdatedError),
}

#[derive(Debug, Clone)]
pub struct Brew;

#[async_trait]
impl OperationType for Brew {
    type Operation = BrewOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    /// The installs of an epoch are one command for its formulae and one
    /// for its casks, and so are its uninstalls, which run first. Casks
    /// are uninstalled before formulae, since `brew` refuses to uninstall
    /// a formula an installed cask depends on, and formulae are installed
    /// before casks. An upgrade is one operation, ahead of them all, so
    /// that it meets the packages its probe read. A refresh is one
    /// command however many asked, and comes first of all: the upgrade
    /// and the installs behind it then read the package data it brought,
    /// and the upgrade's own check stops it where that names a version
    /// its change did not.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        let mut refresh = false;
        let mut install_formulae = BTreeSet::new();
        let mut install_casks = BTreeSet::new();
        let mut uninstall_formulae = BTreeSet::new();
        let mut uninstall_casks = BTreeSet::new();
        let mut upgraded: BTreeMap<String, Waiting> = BTreeMap::new();
        for operation in operations {
            let (set, packages) = match operation {
                BrewOperation::Refresh => {
                    refresh = true;
                    continue;
                }
                BrewOperation::Upgrade { packages } => {
                    for waiting in packages {
                        upgraded.insert(waiting.package.clone(), waiting);
                    }
                    continue;
                }
                BrewOperation::Install {
                    packages,
                    cask: false,
                } => (&mut install_formulae, packages),
                BrewOperation::Install {
                    packages,
                    cask: true,
                } => (&mut install_casks, packages),
                BrewOperation::Uninstall {
                    packages,
                    cask: false,
                } => (&mut uninstall_formulae, packages),
                BrewOperation::Uninstall {
                    packages,
                    cask: true,
                } => (&mut uninstall_casks, packages),
            };
            set.extend(packages);
        }
        let named = |set: BTreeSet<String>| set.into_iter().collect::<Vec<String>>();
        let uninstall = |packages, cask| BrewOperation::Uninstall { packages, cask };
        let install = |packages, cask| BrewOperation::Install { packages, cask };
        let merged = [
            uninstall(named(uninstall_casks), true),
            uninstall(named(uninstall_formulae), false),
            install(named(install_formulae), false),
            install(named(install_casks), true),
        ];
        let has_work = |operation: &BrewOperation| match operation {
            BrewOperation::Refresh => true,
            BrewOperation::Install { packages, .. } | BrewOperation::Uninstall { packages, .. } => {
                !packages.is_empty()
            }
            BrewOperation::Upgrade { packages } => !packages.is_empty(),
        };
        let upgrade = BrewOperation::Upgrade {
            packages: upgraded.into_values().collect(),
        };
        let refresh = refresh.then_some(BrewOperation::Refresh);
        let merged = refresh.into_iter().chain([upgrade]).chain(merged);
        merged.filter(has_work).collect()
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = BrewApplyError;
    type ApplyStdout = Pin<Box<dyn AsyncRead + Send + 'static>>;
    type ApplyStderr = Pin<Box<dyn AsyncRead + Send + 'static>>;

    /// An install and an uninstall are one command, whose own output is
    /// the operation's. An upgrade runs up to two after a reading, and a
    /// refresh three, so their output is passed on through a pipe of
    /// the operation's own.
    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[brew] {operation}");
        if let Some(command) = operation.command() {
            let (output, stdout, stderr) = spawn_checked(command).await?;
            return Ok((output, Box::pin(stdout), Box::pin(stderr)));
        }
        let operation = operation.clone();
        let (stdout, mut stdout_in) = tokio::io::duplex(PIPE);
        let (stderr, mut stderr_in) = tokio::io::duplex(PIPE);
        let output = Box::pin(async move {
            let (out, err) = (&mut stdout_in, &mut stderr_in);
            let result = match &operation {
                BrewOperation::Refresh => refresh_homebrew(own_version, refresh(), out, err).await,
                BrewOperation::Upgrade { packages } => upgrade_what_waits(packages, out, err).await,
                BrewOperation::Install { .. } | BrewOperation::Uninstall { .. } => {
                    unreachable!("an install and an uninstall each run one command")
                }
            };
            // End both streams, which the worker reads to their ends. A
            // stream the worker stopped reading is the worker's to report.
            let _ = stdout_in.shutdown().await;
            let _ = stderr_in.shutdown().await;
            result
        });
        Ok((output, Box::pin(stdout), Box::pin(stderr)))
    }
}

/// Run `refresh`, with `version` run before it and after, each
/// command's output passed on into `stdout` and `stderr`: Homebrew's
/// own version, then the refresh, then its version again, each version
/// under a line that says which it is. So the run's record says which
/// Homebrew the refresh started from and which it came to.
///
/// The version is read again where the refresh failed too: a refresh
/// that failed on one tap may have moved Homebrew all the same. The
/// refresh's failure is the operation's, and a version that cannot be
/// read fails it too: the first before anything is refreshed.
async fn refresh_homebrew(
    version: impl Fn() -> Command,
    refresh: Command,
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), BrewApplyError> {
    said(stdout, "Homebrew's version before the refresh:\n").await;
    streamed(version(), stdout, stderr).await?;
    let refreshed = streamed(refresh, stdout, stderr).await;
    said(stdout, "Homebrew's version after the refresh:\n").await;
    let read_again = streamed(version(), stdout, stderr).await;
    if let (Err(_), Err(error)) = (&refreshed, &read_again) {
        warn!(%error, "Homebrew's version could not be read after a refresh that failed");
    }
    refreshed?;
    Ok(read_again?)
}

/// Write `line` into an operation's own output. A stream the worker
/// stopped reading is the worker's to report.
async fn said(stdout: &mut DuplexStream, line: &str) {
    let _ = stdout.write_all(line.as_bytes()).await;
}

/// Upgrade what waits of `approved`, the packages an upgrade's change
/// named, each command's output passed on into `stdout` and `stderr`.
///
/// It reads what waits once more first, and runs the commands of that
/// reading (`upgrade::commands`), which are none where it is more than
/// was approved. A command that fails ends the upgrade, so a failed
/// upgrade of the formulae starts none of the casks.
async fn upgrade_what_waits(
    approved: &[Waiting],
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), BrewApplyError> {
    let now = upgrade::read_outdated(&upgrade::outdated().run().await?)?;
    for command in upgrade::commands(approved, &now)? {
        streamed(command, stdout, stderr).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install(packages: &[&str], cask: bool) -> BrewOperation {
        let packages = packages.iter().map(|name| (*name).to_owned()).collect();
        BrewOperation::Install { packages, cask }
    }

    fn uninstall(packages: &[&str], cask: bool) -> BrewOperation {
        let packages = packages.iter().map(|name| (*name).to_owned()).collect();
        BrewOperation::Uninstall { packages, cask }
    }

    /// What `command` gives or denies its program's environment, in the
    /// order of the names.
    fn environment(command: &Command) -> Vec<(String, Option<String>)> {
        let mut environment = command.get_envs();
        environment.sort();
        environment
    }

    /// Each operation is one `brew`, told the kind of its packages, with
    /// the names behind `--`. An uninstall is given no `--zap`, no
    /// `--force` and no `--ignore-dependencies`.
    #[test]
    fn each_brew_operation_s_command_says_the_kind_of_its_packages_and_names_them_after_the_options()
     {
        let said = |operation: BrewOperation| {
            let command = operation.command().expect("it runs one command");
            command.to_string()
        };
        assert_eq!(
            said(install(&["wget", "jq"], false)),
            "brew install --formula -- wget jq"
        );
        assert_eq!(
            said(install(&["firefox"], true)),
            "brew install --cask -- firefox"
        );
        assert_eq!(
            said(uninstall(&["wget"], false)),
            "brew uninstall --formula -- wget"
        );
        assert_eq!(
            said(uninstall(&["firefox", "-x"], true)),
            "brew uninstall --cask -- firefox -x"
        );
    }

    /// Every `brew` is started with the variables that keep it from
    /// asking, from updating itself, from sending analytics and from
    /// taking a package it was not asked for, and with no helper for a
    /// `sudo` it may start: the probe's and each operation's.
    #[test]
    fn every_brew_is_started_with_the_variables_that_keep_it_from_asking_and_with_no_helper_for_sudo()
     {
        let quiet = [
            ("HOMEBREW_FORCE_API_AUTO_UPDATE", None),
            ("HOMEBREW_NO_ANALYTICS", Some("1")),
            ("HOMEBREW_NO_ASK", Some("1")),
            ("HOMEBREW_NO_AUTOREMOVE", Some("1")),
            ("HOMEBREW_NO_AUTO_UPDATE", Some("1")),
            ("HOMEBREW_NO_ENV_HINTS", Some("1")),
            ("HOMEBREW_NO_INSTALL_CLEANUP", Some("1")),
            ("SUDO_ASKPASS", None),
        ]
        .map(|(name, value)| (name.to_owned(), value.map(str::to_owned)));
        let of = |operation: BrewOperation| operation.command().expect("it runs one command");
        for command in [
            brew(["info", "--json=v2", "--installed"]),
            refresh(),
            own_version(),
            of(install(&["wget"], false)),
            of(install(&["firefox"], true)),
            of(uninstall(&["wget"], false)),
            of(uninstall(&["firefox"], true)),
        ] {
            assert_eq!(environment(&command), quiet, "{command}");
        }
    }

    /// A refresh is `brew update`, and Homebrew's own version is read by
    /// `brew --version`. Each is a `brew` that is kept from asking, as
    /// the test of every `brew`'s variables holds. The variable that
    /// keeps a `brew` from updating itself stops no update asked for by
    /// name, which the doc at [`refresh`] has. The operation has no one
    /// command: it runs the refresh between two readings of the version.
    #[test]
    fn a_refresh_is_brew_update_between_two_readings_of_homebrew_s_own_version() {
        assert_eq!(refresh().to_string(), "brew update");
        assert_eq!(own_version().to_string(), "brew --version");
        assert!(BrewOperation::Refresh.command().is_none());
        assert_eq!(BrewOperation::Refresh.to_string(), "Brew::Refresh");
        assert_eq!(
            serde_json::to_value(BrewOperation::Refresh).expect("encode"),
            serde_json::json!("Refresh")
        );
    }

    /// What `refresh_homebrew` passed on of two commands that stand in
    /// for `brew`: the version is the text of a file, and the refresh
    /// writes that file anew, prints a line on each output and exits
    /// `code`.
    // Rests on `sh`, which a Unix alone has.
    #[cfg(unix)]
    async fn refreshed_over_a_stand_in(code: u8) -> (Result<(), BrewApplyError>, String, String) {
        use tokio::io::AsyncReadExt;

        let scratch = tempfile::tempdir().expect("a scratch directory");
        let file = scratch.path().join("version");
        std::fs::write(&file, "Homebrew 7.0.11\n").expect("the version before");
        let version = || {
            let mut command = Command::new("cat");
            command.arg(&file);
            command
        };
        let script = format!(
            "echo 'Homebrew 7.0.22' > '{}'; echo 'Already up-to-date.'; echo 'a warning' >&2; \
             exit {code}",
            file.display()
        );

        let (mut stdout, mut stdout_in) = tokio::io::duplex(PIPE);
        let (mut stderr, mut stderr_in) = tokio::io::duplex(PIPE);
        let refresh = Command::new_sh(&script);
        let result = refresh_homebrew(version, refresh, &mut stdout_in, &mut stderr_in).await;
        drop((stdout_in, stderr_in));
        let (mut out, mut err) = (String::new(), String::new());
        stdout.read_to_string(&mut out).await.expect("stdout");
        stderr.read_to_string(&mut err).await.expect("stderr");
        (result, out, err)
    }

    /// The operation's output holds Homebrew's own version before the
    /// refresh and after it, each under a line that says which, around
    /// what the refresh printed, which says nothing of a Homebrew that
    /// moved.
    // Rests on `sh`, which a Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_refresh_s_output_holds_homebrew_s_own_version_before_it_and_after_around_what_the_refresh_printed()
     {
        let (result, out, err) = refreshed_over_a_stand_in(0).await;
        result.expect("a refresh that exits 0 ends well");
        assert_eq!(
            out,
            "Homebrew's version before the refresh:\nHomebrew 7.0.11\nAlready up-to-date.\n\
             Homebrew's version after the refresh:\nHomebrew 7.0.22\n"
        );
        assert_eq!(err, "a warning\n");
    }

    /// A refresh that fails fails the operation, and the version is read
    /// after it all the same: a failed refresh may have moved Homebrew.
    // Rests on `sh`, which a Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_refresh_that_fails_fails_the_operation_and_homebrew_s_version_is_read_after_it_all_the_same()
     {
        let (result, out, _) = refreshed_over_a_stand_in(1).await;
        let error = result.expect_err("a refresh that exits 1 fails the operation");
        assert!(matches!(error, BrewApplyError::Command(_)), "{error}");
        assert_eq!(
            out,
            "Homebrew's version before the refresh:\nHomebrew 7.0.11\nAlready up-to-date.\n\
             Homebrew's version after the refresh:\nHomebrew 7.0.22\n"
        );
    }

    fn upgrade(packages: &[(&str, &str)]) -> BrewOperation {
        let packages = packages.iter().map(|(package, to)| Waiting {
            package: (*package).to_owned(),
            from: Some("1.0".to_owned()),
            to: (*to).to_owned(),
        });
        BrewOperation::Upgrade {
            packages: packages.collect(),
        }
    }

    /// The operations of an epoch merge by kind: one uninstall and one
    /// install for the formulae, one of each for the casks, each name
    /// once. The uninstalls come first, a cask's before a formula's it
    /// may depend on. The upgrades are one operation that holds each
    /// package once, ahead of them all, and it has no one command.
    #[test]
    fn the_brew_operations_of_an_epoch_merge_into_one_of_each_kind_with_the_upgrade_first_and_then_the_uninstalls()
     {
        let merged = Brew::merge(vec![
            install(&["wget"], false),
            upgrade(&[("formula/xz", "5.8.5")]),
            install(&["firefox"], true),
            uninstall(&["docker"], true),
            install(&["jq", "wget"], false),
            uninstall(&["docker"], false),
            uninstall(&["htop"], false),
            upgrade(&[("cask/rustdesk", "1.5.4"), ("formula/xz", "5.8.5")]),
        ]);
        let said: Vec<String> = merged.iter().map(BrewOperation::to_string).collect();
        assert_eq!(
            said,
            [
                "Brew::Upgrade(2 package(s))",
                "Brew::Uninstall(casks = [docker])",
                "Brew::Uninstall(formulae = [docker, htop])",
                "Brew::Install(formulae = [jq, wget])",
                "Brew::Install(casks = [firefox])",
            ]
        );
        assert!(merged[0].command().is_none());
        assert!(Brew::merge(Vec::new()).is_empty());
        assert!(Brew::merge(vec![upgrade(&[])]).is_empty());
    }

    /// The refresh of an operation epoch is one command however many
    /// items asked, and comes ahead of its upgrade and of every other
    /// `brew` operation: what runs behind it reads the package data it
    /// brought.
    #[test]
    fn the_refresh_of_an_operation_epoch_is_one_and_comes_ahead_of_its_upgrade_and_of_every_install()
     {
        let said = |operations: Vec<BrewOperation>| -> Vec<String> {
            let merged = Brew::merge(operations);
            merged.iter().map(BrewOperation::to_string).collect()
        };
        assert_eq!(
            said(vec![
                install(&["wget"], false),
                upgrade(&[("formula/xz", "5.8.5")]),
                BrewOperation::Refresh,
                uninstall(&["docker"], true),
                BrewOperation::Refresh,
            ]),
            [
                "Brew::Refresh",
                "Brew::Upgrade(1 package(s))",
                "Brew::Uninstall(casks = [docker])",
                "Brew::Install(formulae = [wget])",
            ]
        );
        assert_eq!(said(vec![BrewOperation::Refresh]), ["Brew::Refresh"]);
    }
}
