use std::{fmt::Display, pin::Pin};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWriteExt, DuplexStream};
use tracing::info;

use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;

use crate::spawn::{PIPE, spawn_checked, streamed};
use crate::{Offline, OperationType, Waiting};

/// The source every `winget` lusid starts names: winget's community
/// source, which comes with it. A package is looked up there by its id
/// alone, so one of another source's is none of this type's.
///
/// Note(cc): a source is no param. Trigger: a description that needs a
/// package of the Microsoft Store's source, or of a source of its own,
/// read on a Windows machine first: the Store's asks for an agreement,
/// and most of its packages have no scope.
pub const SOURCE: &str = "winget";

/// Whose a package is: winget installs one for the user who runs it, or
/// for the machine. One id can be installed in both, and the two are
/// two things on one machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WingetScope {
    /// The package is the run's user's own.
    User,

    /// The package is the machine's, which an administrator installs.
    Machine,
}

impl WingetScope {
    /// The scope an item's mark says: the machine's where it is marked
    /// `sudo: true`, and the user's where it is not.
    pub fn of_sudo(sudo: bool) -> Self {
        if sudo {
            WingetScope::Machine
        } else {
            WingetScope::User
        }
    }

    /// Whether a package of the scope is the machine's side's, which an
    /// administrator's run applies. The one place that reads a side off
    /// a scope.
    pub fn is_the_machine_s(self) -> bool {
        self == WingetScope::Machine
    }

    /// The scope as `winget` takes it after `--scope`.
    pub fn word(self) -> &'static str {
        match self {
            WingetScope::User => "user",
            WingetScope::Machine => "machine",
        }
    }
}

/// One package of winget's: its full id, and whose it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub id: String,
    pub scope: WingetScope,
}

impl Display for Package {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Package { id, scope } = self;
        write!(f, "id = {id}, scope = {}", scope.word())
    }
}

/// A `winget` that runs `verb` over `package`, as every probe and
/// operation starts it, of `microsoft/winget-cli` v1.30.320:
///
/// - `--id <id> --exact --source winget` names the package by its full
///   id in the one source, and never by a search word.
/// - `--scope` says whose the package is. A `list` and an `uninstall`
///   then read that scope's installed packages alone
///   (`DetermineInstalledSource` in
///   `src/AppInstallerCLICore/Workflows/WorkflowBase.cpp`), and so does
///   an `install`, to find whether the package is there. An `upgrade`
///   takes it too (`GetArguments` in
///   `src/AppInstallerCLICore/Commands/UpgradeCommand.cpp`, line 59),
///   and reads the installed packages by the same function (line 164
///   there). To an `install` and an `upgrade` it also says which
///   installers fit: one whose manifest names another scope is
///   refused, and so is one whose manifest names none, unless it is a
///   packaged app, a portable program or a font
///   (`ScopeComparator::IsApplicable` in
///   `src/AppInstallerCommonCore/Manifest/ManifestComparator.cpp`).
/// - `--accept-source-agreements` and `--disable-interactivity` keep it
///   from asking: the second "Disable interactive prompts", for winget's
///   own questions.
///
/// A machine's package is the machine's side's, so its `winget` is built
/// through [`Command::sudo`], which on Windows starts no `sudo`: an
/// administrator's worker starts the command as it is. winget is never
/// started as the system account, which its maintainers do not support.
fn winget(verb: &str, package: &Package) -> Command {
    let Package { id, scope } = package;
    let mut cmd = Command::new("winget");
    cmd.args([verb, "--id", id, "--exact", "--source", SOURCE]);
    cmd.args(["--scope", scope.word()]);
    cmd.args(["--accept-source-agreements", "--disable-interactivity"]);
    match scope.is_the_machine_s() {
        true => cmd.sudo(),
        false => cmd,
    }
}

/// The `winget` a probe starts: `winget list`, which says by how it
/// exits whether `package` is installed in its scope, and installs and
/// removes nothing.
pub fn list(package: &Package) -> Command {
    winget("list", package)
}

/// The `winget` that lists the installed packages: the export of the
/// package resource winget ships for Microsoft's DSC, which prints one
/// JSON object for each installed package it matches to a package of a
/// source, on a line of its own, and installs and removes nothing
/// (`ResourceFunctionExport` in
/// `src/AppInstallerCLICore/Commands/DscPackageResource.cpp` of
/// `microsoft/winget-cli` v1.30.320). It is told what to list on its
/// stdin, by [`export_asks`], and reads that to its end.
///
/// It takes no `--scope`, and the resource has none: "TODO: To support
/// Scope on this resource" (line 29 of that file). So it lists the
/// machine's packages and those of the user who runs it together, and
/// says of none whose it is. It is never built through
/// [`Command::sudo`]: the list is read as the worker's user, whoever
/// that is.
pub fn export() -> Command {
    let mut cmd = Command::new("winget");
    cmd.args(["dscv3", "package", "--export"]);
    cmd
}

/// What [`export`] is told on its stdin, as the package resource's own
/// schema names each key:
///
/// - `source` is the one source lusid names, so winget opens no other:
///   with none named it opens each, the Microsoft Store's among them.
/// - `useLatest: false` has each package listed with the version that
///   is installed. With `true`, or with nothing on its stdin, winget
///   lists each with no version.
/// - `acceptAgreements: true` is a resource's
///   `--accept-source-agreements`, which every other `winget` lusid
///   starts is given too. It is `--accept-package-agreements` as
///   well, which means nothing to an export: it installs no package.
///   The resource turns winget's own questions off itself.
pub fn export_asks() -> String {
    format!(r#"{{"source":"{SOURCE}","useLatest":false,"acceptAgreements":true}}"#)
}

/// The `winget` that says of one installed package whether an upgrade
/// waits for it: the `--get` of the package resource winget ships for
/// Microsoft's DSC, which prints one JSON object and installs and
/// removes nothing (`PackageFunctionData::Get` in
/// `src/AppInstallerCLICore/Commands/DscPackageResource.cpp` of
/// `microsoft/winget-cli` v1.30.320). It is told which package on its
/// stdin, by [`get_asks`], and reads that to its end.
///
/// Its answer's `useLatest` is `false` where winget finds a version of
/// the source that is newer than the installed one, that no pin of the
/// machine's holds back and that has an installer for the machine
/// (`GetLatestApplicableVersion` in
/// `src/AppInstallerRepositoryCore/PackageVersionSelection.cpp`, called
/// at line 194 of the resource's file). It prints which package waits,
/// and never the version that waits.
///
/// Like [`export`] it takes no `--scope`, so it is never built through
/// [`Command::sudo`], and it says of no package whose it is.
pub fn get() -> Command {
    let mut cmd = Command::new("winget");
    cmd.args(["dscv3", "package", "--get"]);
    cmd
}

/// What [`get`] is told on its stdin: the package by its full id in the
/// one source lusid names, matched exactly (`matchOption: "equals"`,
/// which is `MatchType::Exact`), with the source's agreements accepted
/// as every other `winget` lusid starts accepts them.
pub fn get_asks(id: &str) -> String {
    let asks = serde_json::json!({
        "id": id,
        "source": SOURCE,
        "matchOption": "equals",
        "acceptAgreements": true,
    });
    asks.to_string()
}

/// The `winget` that upgrades one package of `scope` to the version
/// `waiting` names, and to no other: `winget upgrade` with `--version`.
/// It is given no `--include-pinned` and no `--force`, so winget
/// refuses a version a pin of the machine's holds back.
///
/// Given a version, winget takes that one and looks for no newer, and
/// ends with nothing installed where it is no upgrade of the installed
/// version, where a pin holds it back or where it has no installer for
/// the machine (`SelectSinglePackageVersionForInstallOrUpgrade` in
/// `src/AppInstallerCLICore/Workflows/UpdateFlow.cpp` of
/// `microsoft/winget-cli` v1.30.320, lines 347 to 366). The installer
/// is told to show nothing and the package's agreements are accepted,
/// as an install's are.
///
/// It names its package, always: a `winget upgrade` that names none
/// lists what waits, and with `--all` upgrades every package.
///
/// winget installs what the new version depends on first, where the
/// machine lacks it or holds an older version than the new one asks
/// for, at the newest version of the source that no pin holds back
/// (`InstallDependencies` in `InstallSinglePackage`, line 659 of
/// `src/AppInstallerCLICore/Workflows/InstallFlow.cpp`, and
/// `DependencyNodeProcessor::EvaluateDependencies` in
/// `Workflows/DependencyNodeProcessor.cpp` beside it). No change names
/// such a package, since winget gives no reading of it as data. The
/// run's two version lists hold it.
///
/// winget does two more things no change says, each by what a
/// package's manifest or its kind asks, in `InstallFlow.cpp`:
///
/// - Where the manifest says `UpgradeBehavior: uninstallPrevious` it
///   runs the old version's uninstaller, then the new installer
///   (`ExecuteInstallerForType`, line 389). An install that then fails
///   leaves the package gone. The command is given no
///   `--uninstall-previous`, which asks the same of every package.
/// - A packaged app (MSIX) that is in use is staged, and registered
///   once it is closed: winget warns and ends as a success (line 241).
///   For the machine, on a Windows before build 26100, it may fail as a
///   system winget does not support (line 228).
///
/// Note(cc): `--skip-dependencies` would keep the upgrade to the
/// packages its change named, and may leave a package without what its
/// new version needs. Trigger: a description that must not gain a
/// package no change named.
fn upgrade(scope: WingetScope, waiting: &Waiting) -> Command {
    let id = waiting.package.clone();
    let mut cmd = winget("upgrade", &Package { id, scope });
    cmd.args(["--version", &waiting.to]);
    cmd.args(["--silent", "--accept-package-agreements"]);
    cmd
}

/// Operations against the Windows Package Manager's `winget`: an
/// install and an uninstall of one package in one scope, and an upgrade
/// of the packages of one scope that a `winget-upgrade` item's change
/// named.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WingetOperation {
    /// Install the package. The installer is told to show nothing
    /// (`--silent`), and its package's agreements are accepted
    /// (`--accept-package-agreements`). With `--no-upgrade` a package
    /// winget finds installed already is left at its version, and the
    /// operation fails with winget's 0x8A150061: this type asks for no
    /// upgrade. Where winget does not match an installed program to
    /// the package, and its source holds the package, it installs as
    /// if none were there
    /// (`src/AppInstallerCLICore/Workflows/UpdateFlow.cpp`).
    ///
    /// winget installs a package's dependencies first, and says so in
    /// text alone, so nothing records them.
    Install { package: Package },

    /// Uninstall the package, and no other: winget leaves what the
    /// package's install brought with it.
    Uninstall { package: Package },

    /// Upgrade each of `packages`, a package of `scope`, to the version
    /// it names: a `winget-upgrade` item's change. Each is one `winget
    /// upgrade` that names its package and its version ([`upgrade`]),
    /// in the order of the change. No `winget upgrade --all` is ever
    /// run.
    ///
    /// Every package's upgrade is started, whether or not one before it
    /// failed: each is a package of its own, and one that winget
    /// refuses on every run, as where a pin holds its newest version
    /// back, must not keep the packages after it from their upgrades.
    /// The operation fails where any of them failed, and names each.
    ///
    /// winget itself holds each to its version, so nothing is read
    /// again first. A package that has been upgraded since the change
    /// was read, to the version named or past it, fails its command by
    /// winget's own words, with nothing installed
    /// (`EnsureUpdateVersionApplicable` in `UpdateFlow.cpp`). Where the
    /// source has gained a newer version since, the upgrade still
    /// installs the version its change named.
    Upgrade {
        scope: WingetScope,
        packages: Vec<Waiting>,
    },
}

impl WingetOperation {
    /// Whose the operation's packages are.
    pub fn scope(&self) -> WingetScope {
        match self {
            WingetOperation::Install { package } | WingetOperation::Uninstall { package } => {
                package.scope
            }
            WingetOperation::Upgrade { scope, .. } => *scope,
        }
    }

    /// Whether the operation is the machine's side's.
    pub fn under_sudo(&self) -> bool {
        self.scope().is_the_machine_s()
    }

    /// The one command of an install or of an uninstall, and `None`
    /// for an upgrade, which runs one for each of its packages
    /// ([`Self::commands`]).
    pub fn command(&self) -> Option<Command> {
        match self {
            WingetOperation::Install { package } => {
                let mut cmd = winget("install", package);
                cmd.args(["--silent", "--accept-package-agreements", "--no-upgrade"]);
                Some(cmd)
            }
            WingetOperation::Uninstall { package } => {
                let mut cmd = winget("uninstall", package);
                cmd.arg("--silent");
                Some(cmd)
            }
            WingetOperation::Upgrade { .. } => None,
        }
    }

    /// The commands the operation runs, in their order: one for an
    /// install and for an uninstall, and one for each package of an
    /// upgrade.
    pub fn commands(&self) -> Vec<Command> {
        match self {
            WingetOperation::Install { .. } | WingetOperation::Uninstall { .. } => {
                self.command().into_iter().collect()
            }
            WingetOperation::Upgrade { scope, packages } => {
                let one = |waiting| upgrade(*scope, waiting);
                packages.iter().map(one).collect()
            }
        }
    }
}

impl Display for WingetOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WingetOperation::Install { package } => write!(f, "Winget::Install({package})"),
            WingetOperation::Uninstall { package } => write!(f, "Winget::Uninstall({package})"),
            WingetOperation::Upgrade { scope, packages } => {
                let named: Vec<String> = packages.iter().map(Waiting::to_string).collect();
                let (scope, named) = (scope.word(), named.join(", "));
                write!(f, "Winget::Upgrade(scope = {scope}, {named})")
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum WingetApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),

    /// Some of an upgrade's packages were not upgraded: each command
    /// that failed, in the order they ran. The rest were upgraded.
    #[error("{} of the {of} upgrades failed: {}", .failed.len(), each(.failed))]
    Upgrades {
        of: usize,
        failed: Vec<CommandError>,
    },
}

/// Each error's words, with `; ` between.
fn each(failed: &[CommandError]) -> String {
    let said: Vec<String> = failed.iter().map(CommandError::to_string).collect();
    said.join("; ")
}

#[derive(Debug, Clone)]
pub struct Winget;

#[async_trait]
impl OperationType for Winget {
    type Operation = WingetOperation;

    /// `winget` runs on a booted Windows, in a session of a person who
    /// has signed in to it.
    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    /// Each operation stays as it is, in its order: winget's `install`
    /// takes several packages only by their search words, and an
    /// upgrade is of one scope's packages, as its change named them.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = WingetApplyError;
    type ApplyStdout = Pin<Box<dyn AsyncRead + Send + 'static>>;
    type ApplyStderr = Pin<Box<dyn AsyncRead + Send + 'static>>;

    /// An install and an uninstall are one command, whose own output is
    /// the operation's. An upgrade runs a command for each package, one
    /// after another, each one's output passed on into the operation's
    /// ([`each_in_turn`]).
    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[winget] {operation}");
        if let Some(command) = operation.command() {
            let (output, stdout, stderr) = spawn_checked(command).await?;
            return Ok((output, Box::pin(stdout), Box::pin(stderr)));
        }
        let commands = operation.commands();
        let (stdout, mut stdout_in) = tokio::io::duplex(PIPE);
        let (stderr, mut stderr_in) = tokio::io::duplex(PIPE);
        let output = Box::pin(async move {
            let result = each_in_turn(commands, &mut stdout_in, &mut stderr_in).await;
            // End both streams, which the worker reads to their ends. A
            // stream the worker stopped reading is the worker's to report.
            let _ = stdout_in.shutdown().await;
            let _ = stderr_in.shutdown().await;
            result
        });
        Ok((output, Box::pin(stdout), Box::pin(stderr)))
    }
}

/// Run `commands` one after another, each one's output passed on into
/// `stdout` and `stderr`. Every command is started, whether or not one
/// before it failed. Where any did not exit successfully the run fails,
/// with each that failed.
async fn each_in_turn(
    commands: Vec<Command>,
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), WingetApplyError> {
    let of = commands.len();
    let mut failed = Vec::new();
    for command in commands {
        if let Err(error) = streamed(command, stdout, stderr).await {
            failed.push(error);
        }
    }
    match failed.is_empty() {
        true => Ok(()),
        false => Err(WingetApplyError::Upgrades { of, failed }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(id: &str, scope: WingetScope) -> Package {
        let id = id.to_owned();
        Package { id, scope }
    }

    /// The one command of an install or of an uninstall, as text.
    fn one_command(operation: &WingetOperation) -> String {
        let commands = operation.commands();
        let [command] = &commands[..] else {
            panic!("{operation} runs {} commands", commands.len());
        };
        command.to_string()
    }

    fn waiting(package: &str, from: &str, to: &str) -> Waiting {
        Waiting {
            package: package.to_owned(),
            from: Some(from.to_owned()),
            to: to.to_owned(),
        }
    }

    /// The two packages that waited in the user's scope on a Windows
    /// machine on 2026-12-25, as winget's own source named them.
    fn waits_for_the_user() -> Vec<Waiting> {
        vec![
            waiting(
                "Microsoft.Teams",
                "26304.1215.5447.8183",
                "26334.1708.5530.6563",
            ),
            waiting("Microsoft.WindowsTerminal", "1.25.3131.0", "1.25.3551.0"),
        ]
    }

    /// The probe's `winget` and each operation's name the package by its
    /// full id, exactly, in the one source and in its scope, and accept
    /// what winget would ask. An install shows nothing, accepts the
    /// package's agreements and asks for no upgrade. A removal is given no
    /// `--force` and no `--purge`.
    #[test]
    fn every_winget_names_its_package_by_id_source_and_scope_and_is_started_so_that_it_asks_nothing()
     {
        let own = package("jqlang.jq", WingetScope::User);
        let named = "--id jqlang.jq --exact --source winget --scope user --accept-source-agreements --disable-interactivity";
        assert_eq!(list(&own).to_string(), format!("winget list {named}"));
        let install = WingetOperation::Install {
            package: own.clone(),
        };
        assert_eq!(
            one_command(&install),
            format!("winget install {named} --silent --accept-package-agreements --no-upgrade")
        );
        let uninstall = WingetOperation::Uninstall { package: own };
        assert_eq!(
            one_command(&uninstall),
            format!("winget uninstall {named} --silent")
        );
        for operation in [install, uninstall] {
            assert!(!operation.under_sudo(), "{operation}");
        }
    }

    /// A machine's package is the machine's side's: its probe and each
    /// of its operations is built through `sudo`, as every command of
    /// that side is, and names the machine's scope.
    #[test]
    fn a_machine_s_package_s_winget_names_the_machine_s_scope_and_is_the_machine_s_side_s() {
        let machine = package("jqlang.jq", WingetScope::Machine);
        let named = "--id jqlang.jq --exact --source winget --scope machine --accept-source-agreements --disable-interactivity";
        assert_eq!(
            list(&machine).to_string(),
            format!("sudo -A winget list {named}")
        );
        let install = WingetOperation::Install {
            package: machine.clone(),
        };
        assert_eq!(
            one_command(&install),
            format!(
                "sudo -A winget install {named} --silent --accept-package-agreements --no-upgrade"
            )
        );
        let uninstall = WingetOperation::Uninstall { package: machine };
        assert_eq!(
            one_command(&uninstall),
            format!("sudo -A winget uninstall {named} --silent")
        );
        for operation in [install, uninstall] {
            assert!(operation.under_sudo(), "{operation}");
        }
    }

    /// The `winget` that lists the installed packages is told winget's
    /// own source and no other, with each package's version. It names
    /// no scope, since the resource it asks takes none, and it is not
    /// the machine's side's: it lists as the worker's user.
    #[test]
    fn the_winget_that_lists_the_installed_packages_is_told_winget_s_own_source_alone_and_names_no_scope()
     {
        let export = export();
        assert_eq!(export.to_string(), "winget dscv3 package --export");
        assert_eq!(
            export_asks(),
            r#"{"source":"winget","useLatest":false,"acceptAgreements":true}"#
        );
    }

    /// An upgrade is one `winget upgrade` for each package its change
    /// named, in the change's order: the package by its full id in the
    /// one source and in the upgrade's scope, the version the change
    /// named, and the words that keep winget and the installer from
    /// asking. None is an upgrade of every package, none leaves the
    /// version to winget, and none is told to pass a pin.
    #[test]
    fn an_upgrade_is_one_winget_upgrade_a_package_each_held_to_the_version_its_change_named_in_its_scope_and_asks_nothing()
     {
        let asks_nothing = "--accept-source-agreements --disable-interactivity";
        let shows_nothing = "--silent --accept-package-agreements";
        let upgrade = WingetOperation::Upgrade {
            scope: WingetScope::User,
            packages: waits_for_the_user(),
        };
        let said: Vec<String> = upgrade.commands().iter().map(Command::to_string).collect();
        assert_eq!(
            said,
            [
                format!(
                    "winget upgrade --id Microsoft.Teams --exact --source winget --scope user {asks_nothing} --version 26334.1708.5530.6563 {shows_nothing}"
                ),
                format!(
                    "winget upgrade --id Microsoft.WindowsTerminal --exact --source winget --scope user {asks_nothing} --version 1.25.3551.0 {shows_nothing}"
                ),
            ]
        );
        assert!(!upgrade.under_sudo());
        assert_eq!(
            upgrade.to_string(),
            "Winget::Upgrade(scope = user, Microsoft.Teams 26304.1215.5447.8183 -> 26334.1708.5530.6563, Microsoft.WindowsTerminal 1.25.3131.0 -> 1.25.3551.0)"
        );
    }

    /// An upgrade of the machine's packages is the machine's side's:
    /// each of its commands names the machine's scope and is built
    /// through `sudo`, as every command of that side is.
    #[test]
    fn an_upgrade_of_the_machine_s_packages_names_the_machine_s_scope_and_is_the_machine_s_side_s()
    {
        let upgrade = WingetOperation::Upgrade {
            scope: WingetScope::Machine,
            packages: vec![waiting(
                "Microsoft.VCRedist.2015+.x64",
                "14.44.35211.0",
                "14.52.37029.0",
            )],
        };
        assert_eq!(
            one_command(&upgrade),
            "sudo -A winget upgrade --id Microsoft.VCRedist.2015+.x64 --exact --source winget --scope machine --accept-source-agreements --disable-interactivity --version 14.52.37029.0 --silent --accept-package-agreements"
        );
        assert!(upgrade.under_sudo());
    }

    /// The `winget` that says whether an upgrade waits for a package is
    /// told that package by its full id, matched exactly, in winget's
    /// own source. It names no scope, since the resource it asks takes
    /// none, and it is not the machine's side's. An id is written as
    /// JSON writes a text, so one that holds a quote stays one id.
    #[test]
    fn the_winget_that_says_whether_a_package_waits_is_told_its_full_id_exactly_in_winget_s_own_source_and_names_no_scope()
     {
        assert_eq!(get().to_string(), "winget dscv3 package --get");
        assert_eq!(
            get_asks("Git.Git"),
            r#"{"acceptAgreements":true,"id":"Git.Git","matchOption":"equals","source":"winget"}"#
        );
        let quoted: serde_json::Value =
            serde_json::from_str(&get_asks(r#"a"b"#)).expect("it is JSON");
        assert_eq!(quoted["id"], r#"a"b"#);
    }

    /// An upgrade starts each package's command, in order, whether or
    /// not one before it failed, and passes each one's output on. Where
    /// one failed the operation fails, and names that command alone:
    /// the packages around it were upgraded. Held with `git`, which
    /// every machine of the suite has, in the place of `winget`.
    #[tokio::test]
    async fn an_upgrade_starts_every_package_s_command_though_one_fails_and_then_fails_by_the_ones_that_failed()
     {
        use tokio::io::AsyncReadExt;

        let git = |words: &[&str]| {
            let mut cmd = Command::new("git");
            cmd.args(words.iter().copied());
            cmd
        };
        let commands = vec![
            git(&["hash-object", "--stdin", "--no-filters"]),
            git(&["no-such-verb"]),
            git(&["--version"]),
        ];
        let (mut stdout, mut stdout_in) = tokio::io::duplex(PIPE);
        let (_stderr, mut stderr_in) = tokio::io::duplex(PIPE);

        // Longer than three starts of `git` take on a busy machine.
        let limit = std::time::Duration::from_secs(120);
        let ran = each_in_turn(commands, &mut stdout_in, &mut stderr_in);
        let result = tokio::time::timeout(limit, ran)
            .await
            .expect("the commands end in time");
        drop(stdout_in);
        let mut said = String::new();
        stdout.read_to_string(&mut said).await.expect("read it");

        // The first and the third ran: the hash of no bytes, then git's
        // version.
        let lines: Vec<&str> = said.lines().collect();
        let [hash, version] = &lines[..] else {
            panic!("two commands printed: {said}");
        };
        assert_eq!(*hash, "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert!(version.starts_with("git version "), "{version}");
        let error = result.expect_err("one failed");
        let WingetApplyError::Upgrades { of, failed } = &error else {
            panic!("{error}");
        };
        assert_eq!((*of, failed.len()), (3, 1));
        let said = error.to_string();
        assert!(said.starts_with("1 of the 3 upgrades failed: "), "{said}");
        assert!(said.contains("git no-such-verb"), "{said}");

        let (_stdout, mut stdout_in) = tokio::io::duplex(PIPE);
        let (_stderr, mut stderr_in) = tokio::io::duplex(PIPE);
        let ran = each_in_turn(vec![git(&["--version"])], &mut stdout_in, &mut stderr_in);
        let fine = tokio::time::timeout(limit, ran)
            .await
            .expect("the command ends in time");
        fine.expect("it ran");
    }

    /// An epoch's operations stay one `winget` each, in their order.
    #[test]
    fn the_winget_operations_of_an_epoch_stay_one_winget_each_in_their_order() {
        let uninstall = WingetOperation::Uninstall {
            package: package("jqlang.jq", WingetScope::Machine),
        };
        let install = WingetOperation::Install {
            package: package("jqlang.jq", WingetScope::User),
        };
        let merged = Winget::merge(vec![uninstall, install]);
        let said: Vec<String> = merged.iter().map(WingetOperation::to_string).collect();
        assert_eq!(
            said,
            [
                "Winget::Uninstall(id = jqlang.jq, scope = machine)",
                "Winget::Install(id = jqlang.jq, scope = user)",
            ]
        );
    }
}
