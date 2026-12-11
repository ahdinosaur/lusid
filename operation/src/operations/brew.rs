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

/// Operations against Homebrew's `brew`, each as the user the worker runs
/// as and never under `sudo`: Homebrew refuses root
/// (`check-run-command-as-root` in `Library/Homebrew/brew.sh`).
///
/// A formula and a cask are two kinds of package, and one name can be
/// both, so each operation says which its packages are and `brew` is told
/// with `--formula` or `--cask`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BrewOperation {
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
}

/// The variables every `brew` lusid starts is given, so that it asks
/// nothing, removes no package it was not asked to and sends nothing.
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
/// starts it: with [`QUIET`], and with no `SUDO_ASKPASS`.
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
    cmd.envs(QUIET).env_remove("SUDO_ASKPASS").args(words);
    cmd
}

/// The word that tells `brew` which kind of package its names are.
fn kind_flag(cask: bool) -> &'static str {
    if cask { "--cask" } else { "--formula" }
}

impl BrewOperation {
    /// The command the operation runs. The names come after `--`, which
    /// Homebrew's parser never reads as options (`split_non_options` in
    /// `Library/Homebrew/cli/parser.rb`).
    pub fn command(&self) -> Command {
        let (verb, packages, cask) = match self {
            BrewOperation::Install { packages, cask } => ("install", packages, *cask),
            BrewOperation::Uninstall { packages, cask } => ("uninstall", packages, *cask),
        };
        let mut cmd = brew([verb, kind_flag(cask), "--"]);
        cmd.args(packages);
        cmd
    }
}

impl Display for BrewOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = |cask: bool| if cask { "casks" } else { "formulae" };
        match self {
            BrewOperation::Install { packages, cask } => {
                let (kind, packages) = (kind(*cask), packages.join(", "));
                write!(f, "Brew::Install({kind} = [{packages}])")
            }
            BrewOperation::Uninstall { packages, cask } => {
                let (kind, packages) = (kind(*cask), packages.join(", "));
                write!(f, "Brew::Uninstall({kind} = [{packages}])")
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum BrewApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),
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
    /// before casks.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        let mut install_formulae = BTreeSet::new();
        let mut install_casks = BTreeSet::new();
        let mut uninstall_formulae = BTreeSet::new();
        let mut uninstall_casks = BTreeSet::new();
        for operation in operations {
            let (set, packages) = match operation {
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
        let holds_a_package = |operation: &BrewOperation| {
            let (BrewOperation::Install { packages, .. }
            | BrewOperation::Uninstall { packages, .. }) = operation;
            !packages.is_empty()
        };
        merged.into_iter().filter(holds_a_package).collect()
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = BrewApplyError;
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[brew] {operation}");
        spawn_checked(operation.command()).await
    }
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
        let said = |operation: BrewOperation| operation.command().to_string();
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
            ("HOMEBREW_NO_ANALYTICS", Some("1")),
            ("HOMEBREW_NO_ASK", Some("1")),
            ("HOMEBREW_NO_AUTOREMOVE", Some("1")),
            ("HOMEBREW_NO_AUTO_UPDATE", Some("1")),
            ("HOMEBREW_NO_ENV_HINTS", Some("1")),
            ("HOMEBREW_NO_INSTALL_CLEANUP", Some("1")),
            ("SUDO_ASKPASS", None),
        ]
        .map(|(name, value)| (name.to_owned(), value.map(str::to_owned)));
        for command in [
            brew(["info", "--json=v2", "--installed"]),
            install(&["wget"], false).command(),
            install(&["firefox"], true).command(),
            uninstall(&["wget"], false).command(),
            uninstall(&["firefox"], true).command(),
        ] {
            assert_eq!(environment(&command), quiet, "{command}");
        }
    }

    /// The operations of an epoch merge by kind: one uninstall and one
    /// install for the formulae, one of each for the casks, each name
    /// once. The uninstalls come first, a cask's before a formula's it
    /// may depend on.
    #[test]
    fn the_brew_operations_of_an_epoch_merge_into_one_of_each_kind_with_the_uninstalls_first() {
        let merged = Brew::merge(vec![
            install(&["wget"], false),
            install(&["firefox"], true),
            uninstall(&["docker"], true),
            install(&["jq", "wget"], false),
            uninstall(&["docker"], false),
            uninstall(&["htop"], false),
        ]);
        let said: Vec<String> = merged.iter().map(BrewOperation::to_string).collect();
        assert_eq!(
            said,
            [
                "Brew::Uninstall(casks = [docker])",
                "Brew::Uninstall(formulae = [docker, htop])",
                "Brew::Install(formulae = [jq, wget])",
                "Brew::Install(casks = [firefox])",
            ]
        );
        assert!(Brew::merge(Vec::new()).is_empty());
    }
}
