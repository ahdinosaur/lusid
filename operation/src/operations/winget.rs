use std::{fmt::Display, pin::Pin, process::ExitStatus};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWriteExt, DuplexStream};
use tracing::{debug, info};

use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;

use crate::spawn::{PIPE, PassedOn, passed_on};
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

/// How `winget` exits where it fails before it reads its command, and
/// where it crashes: 0x8A150001, `APPINSTALLER_CLI_ERROR_INTERNAL_ERROR`
/// (`src/AppInstallerSharedLib/Public/AppInstallerErrors.h` of
/// `microsoft/winget-cli` v1.30.320), as a Windows exit code reads as a
/// signed number. It is no code of those endings alone:
/// [`ended_silently`].
pub const INTERNAL_ERROR: i32 = -1978335231;

/// Whether a `winget` that exited with `code` ended with nothing to
/// read: it exited with [`INTERNAL_ERROR`] and `printed_nothing`, no
/// byte on its stdout and none on its stderr. Such a `winget` read no
/// argument, or stopped before it ran an installer or an uninstaller,
/// so it is started again, [`STARTS`] at most: one that only reads by
/// a probe or a version list, and one that changes a package by its
/// operation ([`Winget::apply`]).
///
/// Read in `microsoft/winget-cli` at v1.30.320 (`e83fda9`), under
/// `src/AppInstallerCLICore` where no other directory is named:
///
/// - **winget ends so where it fails before it reads its arguments.**
///   The last `catch` of `CoreMain` returns the code and prints nothing
///   (`Core.cpp`, line 234).
/// - **Its log is one way there.** Each start opens a log of its own
///   before it reads an argument (`FileLogger::Add`, line 137 there),
///   in one directory for each user, named by the local time to the
///   millisecond (`GetCurrentTimeForFilename` in
///   `src/AppInstallerSharedLib/DateTime.cpp`), and opens it so that
///   no other process may write it. Where it cannot, it throws
///   (`OpenFileLoggerStream` in
///   `src/AppInstallerCommonCore/FileLogger.cpp`). So of the `winget`
///   of one user that come there in one millisecond, one takes the
///   name and each other ends so, with no log of its own. Nothing
///   moves the log: the directory is that of winget's own package for
///   the user (`PathName::DefaultLogLocation` in
///   `src/AppInstallerCommonCore/Runtime.cpp`), and no argument and no
///   setting names another.
/// - **It ends so where it aborts, too,** at any point
///   (`abort_signal_handler`, line 62 of `Core.cpp`). A listing and a
///   resource of winget's for DSC print their answer last, so one that
///   crashed in the middle of its reading ends the same way.
/// - **A `winget` that ran and failed prints.** A listing prints why,
///   and a resource for DSC writes its code on its stderr. The code is
///   also that of failures in the middle of an install, which has
///   printed its package by then, and of an import, which lusid starts
///   none of.
/// - **A `winget` that changes a package prints the package first.**
///   An install and an upgrade of one package come to
///   `InstallSinglePackage` (`InstallOrUpgradeSinglePackage` in
///   `Workflows/UpdateFlow.cpp`, line 369), which checks its arguments
///   and then prints "Found", the package's name, its id and the
///   version, before the steps that install what the package depends
///   on, download its installer and run it
///   (`Workflows/InstallFlow.cpp`, lines 652 to 664). An uninstall
///   prints "Found", the installed package's name and its id before it
///   reads how to uninstall it and runs that (`UninstallSinglePackageVersion` in
///   `Workflows/UninstallFlow.cpp`, lines 160 to 172). Each line goes
///   to `std::cout` and ends with `std::endl`, which hands it to the
///   pipe before the next step starts (`ReportIdentity` in
///   `Workflows/WorkflowBase.cpp`, lines 110 to 132, and
///   `Reporter::Reporter` in `ExecutionReporter.cpp`, line 66). No
///   argument lusid gives turns the line off: it is of the level
///   `Info`, and `--ignore-warnings` alone turns a level off
///   (`Context::UpdateForArgs` in `ExecutionContext.cpp`, line 142).
///   So a `winget` that printed nothing ran no installer and no
///   uninstaller, of the package or of one it depends on, whatever
///   ended it. It may have brought its own copy of the source's index
///   up to date, as any `winget` that opens the source may
///   (`Source::Open` in
///   `src/AppInstallerRepositoryCore/RepositorySource.cpp`).
///
/// Note(cc): that an operation's `winget` prints before it changes
/// anything is read at v1.30.320 alone, and nothing here reads the
/// machine's version. A release that runs an installer or an
/// uninstaller before it prints, and then ends so, would have that
/// change started a second time. Trigger: a release that changes
/// `InstallSinglePackage` or `UninstallSinglePackageVersion`, read
/// before the tell is trusted for it.
///
/// Read on Windows 11, in a standard user's session: of 120 `winget
/// --version` started four at an instant, 28 ended so, and of 60
/// exports started three at an instant, 20. Each wrote no byte, and
/// each other exited 0. Of 100 started one after another, about 14
/// milliseconds apart, none did. A `winget` started with no
/// `SystemRoot` in its environment ends the same way, at every start.
pub fn ended_silently(code: Option<i32>, printed_nothing: bool) -> bool {
    code == Some(INTERNAL_ERROR) && printed_nothing
}

/// How `winget` exits where Windows fails its reading of the user's
/// packaged apps with 0x80071130, "Fast Cache data not found.", as a
/// Windows exit code reads as a signed number. The code is Windows's
/// and none of winget's own: [`read_across_a_deployment`].
pub const FAST_CACHE_DATA_NOT_FOUND: i32 = -2147020496;

/// Whether a `winget` that exited with `code` read the installed
/// packages while Windows was putting a packaged app (MSIX) of the
/// user's in place, a deployment: it exited with
/// [`FAST_CACHE_DATA_NOT_FOUND`], whatever it printed. A `winget` that
/// only reads is started again where it ended so, [`STARTS`] at most.
/// One that changes a package is not: [`Ends::again`].
///
/// Read in `microsoft/winget-cli` at v1.30.320 (`e83fda9`), under
/// `src/AppInstallerCLICore` where no other directory is named:
///
/// - **Every `winget` lusid starts opens the installed packages**,
///   after winget's own source: a listing (`ListCommand.cpp`, line 97),
///   an install, an uninstall and an upgrade (`InstallCommand.cpp`,
///   line 145, `UninstallCommand.cpp`, line 107, and
///   `UpgradeCommand.cpp`, line 164), the `--get` of the resource for
///   DSC (`DscPackageResource.cpp`, line 124) and its export
///   (`SearchSourceForPackageExport` in
///   `Workflows/ConfigurationFlow.cpp`). Each does so by
///   `OpenCompositeSource`, before it finds its package.
/// - **The open reads the user's packaged apps from Windows**, for
///   every scope but the machine's: `PopulateIndexFromMSIX` in
///   `src/AppInstallerRepositoryCore/Microsoft/PredefinedInstalledSourceFactory.cpp`
///   asks `PackageManager::FindPackagesForUserWithPackageTypes` for
///   them, and each package for its signature, its id and its path. It
///   catches one error of the first, `E_NOT_SET`, and those of a
///   package's display name, and no other. For the machine's scope it
///   asks for the packages provisioned for every user.
/// - **An error there ends the `winget` with Windows's code.**
///   `OpenPredefinedSource` in `Workflows/WorkflowBase.cpp` reports
///   "Failed to open the predefined source; please report to WinGet
///   maintainers." and throws on. `HandleException` there reports "An
///   unexpected error occurred while executing the command:" and the
///   code with Windows's words for it, and the code is how the
///   `winget` exits (`Execute` in `Command.cpp`).
/// - **What is printed is no tell.** A listing prints those lines on
///   its stdout, the first two in the machine's language and the last
///   in Windows's. A resource for DSC prints none of them there: its
///   reporter's channel is JSON's (`DscCommandBase::ExecuteInternal`,
///   and `Reporter::GetBasicOutputStream` in `ExecutionReporter.cpp`).
///   So the code is the tell, for each of the three readings.
/// - **A source that is due is brought up to date by a deployment.**
///   A `winget` that opens winget's source where its package and the
///   last look for a newer one are both older than the interval, 15
///   minutes unless a setting says another (`ShouldUpdateBeforeOpen`
///   in `src/AppInstallerRepositoryCore/Microsoft/PreIndexedPackageSourceFactory.cpp`),
///   looks for a newer package of the source's, downloads it and has
///   Windows put it in place (`AddPackage` in
///   `src/AppInstallerCommonCore/Deployment.cpp`).
///
/// Read on Windows 11 with winget v1.30.320, in a standard user's
/// session over SSH, in winget's own logs of three previews of thirty
/// `winget` items, each beside other `winget` of lusid's suite:
///
/// - Each time one `winget` of another test's found the source due
///   and put its newer package in place, which took 0.9 to 1.2
///   seconds. Each other that found it due lost the update, logged
///   `Failed to update source: winget` and read on.
/// - 8, 4 and 9 of the thirty listings exited with the code, 21 in
///   all. Each had logged "Reading MSI UpgradeCodes", which comes
///   before the packaged apps, and each ended between 0.15 seconds
///   before the deployment's end and 0.41 seconds after it. Other
///   listings that ended in the same half second ended rightly, and
///   so did every `winget` after it.
/// - A listing started alone took about a third of a second, and one
///   of thirty started together 1 to 2.2 seconds.
///
/// So, by those times, the second start of a listing that ended so,
/// or the third, ends after the half second, and five starts are
/// enough for what was seen. No start that was made again across a
/// deployment has been timed on a machine.
///
/// Note(cc): nothing was seen but the deployment of winget's own
/// source, by another `winget`. Any deployment for the user may end a
/// `winget` so, as an update of an app from the Store: not read.
/// Trigger: a reading that fails so with no `winget` beside it.
pub fn read_across_a_deployment(code: Option<i32>) -> bool {
    code == Some(FAST_CACHE_DATA_NOT_FOUND)
}

/// The most starts of one `winget`: the first, and four more of one
/// that ended as one to make again ([`Ends::again`]).
///
/// Note(cc): a count is what tells a `winget` that cannot start from
/// one that started beside another, since both end the same way: the
/// second runs at a later start, and the first at none. The first
/// `winget` of a millisecond always opens its log, so of those that
/// meet only each other one more runs at each start, and five starts
/// are enough for five. Trigger: a reading or an operation that fails
/// so on a machine whose `winget` starts when it is started alone.
///
/// The five hold a reading's starts across a deployment too, and
/// [`read_across_a_deployment`] says why they are enough for the ones
/// a machine gave.
pub const STARTS: usize = 5;

/// How one start of a `winget` ended, to what starts it again.
pub trait Ends {
    /// Whether the start is made again: it gave its caller nothing
    /// and changed nothing, and a later start may end another way.
    ///
    /// - Any `winget` that left nothing to read ([`ended_silently`]).
    /// - A `winget` that only reads and read across a deployment
    ///   ([`read_across_a_deployment`]): it changes nothing, so a
    ///   second start is safe whatever the first came to.
    ///
    /// An operation's `winget` that exited with that code is started
    /// once. It printed, and the code is Windows's: nothing read says
    /// that only the open of the installed packages gives it, so
    /// nothing says that such a `winget` stopped before its installer.
    ///
    /// Note(cc): an install, an uninstall and an upgrade open the
    /// installed packages as a listing does, before they find their
    /// package, so one beside a deployment can fail its operation.
    /// Trigger: an operation that fails so on a machine, with a tell
    /// that it changed nothing, read in winget's source first.
    fn again(&self) -> bool;

    /// The code the start exited with, for the log's line of a start
    /// that is made again: it says which of the endings it was.
    fn code(&self) -> Option<i32>;
}

/// What the starts of one `winget` came to ([`until_it_runs`]).
#[derive(Debug)]
pub enum Came<E> {
    /// A start's ending stands, since it is none to make again: how
    /// it ended, which its caller reads.
    Stands(E),

    /// Each of [`STARTS`] ended as one to make again
    /// ([`Ends::again`]): how each ended, in their order.
    Never(Vec<E>),
}

/// What starts one `winget`, once at each call: the seam
/// [`until_it_runs`] starts one through, so that a test gives the
/// endings a machine gave.
pub trait Start {
    /// How one start ended.
    type Ended: Ends;

    fn start(&mut self) -> impl Future<Output = Result<Self::Ended, CommandError>> + Send;
}

/// How the first of `winget`'s starts ended that is not one to make
/// again ([`Ends::again`]), of [`STARTS`] at most, and how each ended
/// where every one is, which its caller fails by name. Every `winget`
/// lusid starts is started here: one that only reads, and one of an
/// operation.
///
/// The next start is made at once. The millisecond that named a log
/// is past by then ([`ended_silently`]), and a deployment is most
/// likely past after a start or two ([`read_across_a_deployment`]).
/// The ending is that of the first start that ended any other way,
/// whatever its code, which its caller reads.
pub async fn until_it_runs<W: Start>(
    command: &str,
    winget: &mut W,
) -> Result<Came<W::Ended>, CommandError> {
    let mut never = Vec::with_capacity(STARTS);
    for started in 1..=STARTS {
        let ended = winget.start().await?;
        if !ended.again() {
            return Ok(Came::Stands(ended));
        }
        let code = ended
            .code()
            .map(|code| format!("{:#010X}", code.cast_unsigned()));
        debug!(
            command,
            started,
            of = STARTS,
            code,
            "winget ended as one to start again: with nothing to read where its code is \
             0x8A150001, and across a deployment where it is 0x80071130"
        );
        never.push(ended);
    }
    Ok(Came::Never(never))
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

/// Why one `winget` of an operation failed.
#[derive(Error, Debug)]
pub enum WingetCommandError {
    /// It could not be started, or it ran and did not exit
    /// successfully.
    #[error("{0}")]
    Command(#[from] CommandError),

    /// It ended with nothing to read at each of its starts
    /// ([`ended_silently`]), so none of them installed or removed
    /// anything. One such start is another `winget` of the same user
    /// that started in the same millisecond and took the name of its
    /// log. One at each start is a `winget` that cannot start, or that
    /// crashes each time before it comes to the package. The fix is on
    /// the machine: start the command by hand in the session the run
    /// was started in, with that session's environment.
    #[error(
        "`{command}` exited with 0x8A150001 and printed nothing at each of {} starts, so it \
         installed and removed nothing and is safe to run again: winget ends so with no \
         `SystemRoot` in its environment, with no log it can write, and where it crashes \
         before it finds the package",
        STARTS
    )]
    Silent { command: String },
}

#[derive(Error, Debug)]
pub enum WingetApplyError {
    /// The one command of an install or of an uninstall failed.
    #[error(transparent)]
    Command(#[from] WingetCommandError),

    /// Some of an upgrade's packages were not upgraded: each command
    /// that failed, in the order they ran. The rest were upgraded.
    #[error("{} of the {of} upgrades failed: {}", .failed.len(), each(.failed))]
    Upgrades {
        of: usize,
        failed: Vec<WingetCommandError>,
    },
}

/// Each error's words, with `; ` between.
fn each(failed: &[WingetCommandError]) -> String {
    let said: Vec<String> = failed.iter().map(WingetCommandError::to_string).collect();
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

    /// An install and an uninstall are one command. An upgrade runs a
    /// command for each package, one after another ([`each_in_turn`]).
    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[winget] {operation}");
        let runs = match operation.command() {
            Some(command) => Runs::One(Box::new(command)),
            None => Runs::EachInTurn(operation.commands()),
        };
        Ok(output_of(runs))
    }
}

/// The commands an operation runs: the one of an install or of an
/// uninstall, or those of an upgrade.
enum Runs {
    One(Box<Command>),
    EachInTurn(Vec<Command>),
}

/// What an apply gives: the operation's future, its stdout and its
/// stderr.
type Applied = (
    <Winget as OperationType>::ApplyOutput,
    <Winget as OperationType>::ApplyStdout,
    <Winget as OperationType>::ApplyStderr,
);

/// The future and the two streams of an operation that runs `runs`.
/// Every command's output is passed on into the operation's, so that
/// the operation knows whether its `winget` printed anything ([`run`]).
fn output_of(runs: Runs) -> Applied {
    let (stdout, mut stdout_in) = tokio::io::duplex(PIPE);
    let (stderr, mut stderr_in) = tokio::io::duplex(PIPE);
    let output = Box::pin(async move {
        let result = match runs {
            Runs::One(command) => run(*command, &mut stdout_in, &mut stderr_in)
                .await
                .map_err(WingetApplyError::from),
            Runs::EachInTurn(commands) => {
                each_in_turn(commands, &mut stdout_in, &mut stderr_in).await
            }
        };
        // End both streams, which the worker reads to their ends. A
        // stream the worker stopped reading is the worker's to report.
        let _ = stdout_in.shutdown().await;
        let _ = stderr_in.shutdown().await;
        result
    });
    (output, Box::pin(stdout), Box::pin(stderr))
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
        if let Err(error) = run(command, stdout, stderr).await {
            failed.push(error);
        }
    }
    match failed.is_empty() {
        true => Ok(()),
        false => Err(WingetApplyError::Upgrades { of, failed }),
    }
}

/// Run one `winget` of an operation to its end, its output passed on
/// into `stdout` and `stderr`. One that does not exit successfully is
/// an error, and one that ended with nothing to read is started again
/// first ([`came_to`]).
async fn run(
    command: Command,
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), WingetCommandError> {
    let named = command.to_string();
    let mut winget = PassedOnInto {
        command,
        stdout,
        stderr,
    };
    came_to(&named, &mut winget).await
}

/// How one start of an operation's `winget` ended. The code is held as
/// a number beside the status: only a Windows exit status holds one of
/// winget's whole, so a test on another system gives the code a
/// Windows machine gave.
struct Ended {
    code: Option<i32>,
    printed_nothing: bool,
    status: ExitStatus,
}

impl Ends for Ended {
    fn again(&self) -> bool {
        ended_silently(self.code, self.printed_nothing)
    }

    fn code(&self) -> Option<i32> {
        self.code
    }
}

/// The `winget` of [`run`]: `command`, its output passed on into the
/// operation's two streams. A start whose output was not passed on
/// whole is read as one that printed, and is never started again:
/// nothing says what it wrote.
struct PassedOnInto<'run> {
    command: Command,
    stdout: &'run mut DuplexStream,
    stderr: &'run mut DuplexStream,
}

impl Start for PassedOnInto<'_> {
    type Ended = Ended;

    async fn start(&mut self) -> Result<Ended, CommandError> {
        let PassedOn {
            status,
            printed_nothing,
        } = passed_on(&mut self.command, self.stdout, self.stderr).await?;
        let code = status.code();
        Ok(Ended {
            code,
            printed_nothing,
            status,
        })
    }
}

/// What the starts of an operation's `winget` came to
/// ([`until_it_runs`]): nothing where the first that left something to
/// read exited successfully, and the failure of `command` where it did
/// not.
///
/// A start that ended with nothing to read printed nothing, so it
/// installed and removed nothing ([`ended_silently`]), and the start
/// after it is the operation's first that does anything. Nothing of
/// such a start is in the operation's output. Where every start ended
/// so, the operation fails as a `winget` that cannot start.
async fn came_to(
    command: &str,
    winget: &mut impl Start<Ended = Ended>,
) -> Result<(), WingetCommandError> {
    let came = until_it_runs(command, winget).await?;
    let command = command.to_owned();
    match came {
        Came::Never(_) => Err(WingetCommandError::Silent { command }),
        Came::Stands(Ended { status, .. }) if !status.success() => {
            Err(CommandError::Status { command, status }.into())
        }
        Came::Stands(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(id: &str, scope: WingetScope) -> Package {
        let id = id.to_owned();
        Package { id, scope }
    }

    /// `git` with `words`: the program every machine of the suite has,
    /// in the place of `winget`.
    fn git(words: &[&str]) -> Command {
        let mut command = Command::new("git");
        command.args(words.iter().copied());
        command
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

    /// How one start of a `winget` ended: its exit code, and what it
    /// printed.
    type Gives = (i32, &'static str);

    /// How a `winget install` of a package no source holds ended on a
    /// Windows 11 machine with winget v1.30.320, in a standard user's
    /// session over SSH, where it was started in one millisecond with
    /// another `winget` of the same user: it exited with 0x8A150001
    /// and wrote no byte on its stdout and none on its stderr. Of 100
    /// started four at an instant, 42 ended so, and so did an
    /// uninstall and an upgrade started the same way.
    const BESIDE_ANOTHER: Gives = (-1978335231, "");

    /// How each other of those 100 ended: it ran, found no package
    /// and exited with 0x8A150014.
    const NO_SUCH_PACKAGE: Gives = (-1978335212, "No package found matching input criteria.\r\n");

    /// A `winget` that exited 0 having printed the package it found:
    /// the line is the first a `winget download` wrote into a pipe on
    /// that machine, by the step an install prints its package with.
    const RAN: Gives = (0, "Found shfmt [mvdan.shfmt] Version 3.15.0\r\n");

    /// A `winget` whose starts end as `endings`, in their order, with
    /// how many starts were made of it.
    struct Gave {
        endings: Vec<Gives>,
        starts: usize,
    }

    impl Start for Gave {
        type Ended = Ended;

        async fn start(&mut self) -> Result<Ended, CommandError> {
            let ending = self.endings.get(self.starts);
            self.starts += 1;
            let (code, printed) = *ending.expect("no start past the last ending");
            Ok(Ended {
                code: Some(code),
                printed_nothing: printed.is_empty(),
                status: lusid_cmd::exited_with(code),
            })
        }
    }

    const INSTALL: &str = "winget install --id mvdan.shfmt";

    /// What an operation's `winget` comes to whose starts end as
    /// `endings`, with how many starts were made of it.
    async fn started(endings: &[Gives]) -> (Result<(), WingetCommandError>, usize) {
        let endings = endings.to_vec();
        let mut gave = Gave { endings, starts: 0 };
        let came_to = came_to(INSTALL, &mut gave).await;
        (came_to, gave.starts)
    }

    /// An operation's `winget` that exits with 0x8A150001 and prints
    /// nothing is started again, and the operation comes to what the
    /// first start that ran came to: nothing where that one exited 0,
    /// and its failure where it did not. A start that ran is the last.
    #[tokio::test]
    async fn an_operation_s_winget_started_beside_another_is_started_again_until_a_start_runs() {
        let (came_to, starts) = started(&[BESIDE_ANOTHER, BESIDE_ANOTHER, RAN]).await;
        came_to.expect("the third start ran, and exited 0");
        assert_eq!(starts, 3);

        let (came_to, starts) = started(&[BESIDE_ANOTHER, NO_SUCH_PACKAGE, RAN]).await;
        let error = came_to.expect_err("the second start ran, and failed");
        assert_eq!(starts, 2);
        let WingetCommandError::Command(CommandError::Status { command, status }) = &error else {
            panic!("{error}");
        };
        assert_eq!(command, INSTALL);
        assert_eq!(*status, lusid_cmd::exited_with(NO_SUCH_PACKAGE.0));

        // One that printed and exited with the same code ran, and
        // failed: nothing says how far it came, so it is started once.
        // So is one that printed nothing and exited with any other
        // code, 0 among them. And so is one that exited with
        // 0x80071130, with the words a listing printed there or with
        // none: a reading alone starts such a `winget` again.
        let printed = (BESIDE_ANOTHER.0, RAN.1);
        let exited_0 = (0, "");
        let none_found = (NO_SUCH_PACKAGE.0, "");
        let across_a_deployment = (
            FAST_CACHE_DATA_NOT_FOUND,
            "Failed to open the predefined source; please report to WinGet maintainers.\r\n",
        );
        let across_one_in_no_words = (FAST_CACHE_DATA_NOT_FOUND, "");
        for ran in [
            RAN,
            NO_SUCH_PACKAGE,
            printed,
            exited_0,
            none_found,
            across_a_deployment,
            across_one_in_no_words,
        ] {
            let (came_to, starts) = started(&[ran, RAN]).await;
            assert_eq!(came_to.is_ok(), ran.0 == 0, "{ran:?}");
            assert_eq!(starts, 1, "{ran:?}");
        }
    }

    /// A `winget` that ends so at each of five starts is no `winget`
    /// started beside another: the operation fails by name, with the
    /// command, that no start installed or removed anything and that
    /// it is safe to run again, and no sixth start is made. Four such starts and a
    /// fifth that runs are an operation that ran.
    #[tokio::test]
    async fn an_operation_whose_winget_ends_silently_at_each_of_five_starts_fails_by_name_as_safe_to_run_again()
     {
        let (came_to, starts) = started(&[BESIDE_ANOTHER; 9]).await;
        let error = came_to.expect_err("no start ran");
        assert_eq!(starts, 5);
        assert_eq!(
            error.to_string(),
            "`winget install --id mvdan.shfmt` exited with 0x8A150001 and printed nothing at \
             each of 5 starts, so it installed and removed nothing and is safe to run again: \
             winget ends so with no `SystemRoot` in its environment, with no log it can write, \
             and where it crashes before it finds the package"
        );

        let at_the_fifth = [
            BESIDE_ANOTHER,
            BESIDE_ANOTHER,
            BESIDE_ANOTHER,
            BESIDE_ANOTHER,
            RAN,
        ];
        let (came_to, starts) = started(&at_the_fifth).await;
        came_to.expect("the fifth ran");
        assert_eq!(starts, 5);
    }

    /// An operation knows whether its command printed, from what it
    /// passed on: one that printed on its stdout or on its stderr did,
    /// and one that printed on neither did not, however it exited.
    /// What it printed is the operation's output. One that printed
    /// into a stream the worker stopped reading is read as one that
    /// printed. Held with `git`, which every machine of the suite has,
    /// in the place of `winget`.
    #[tokio::test]
    async fn an_operation_knows_from_what_it_passed_on_whether_its_command_printed() {
        use tokio::io::AsyncReadExt;

        // Longer than a start of `git` takes on a busy machine.
        let limit = std::time::Duration::from_secs(120);
        // On its stdout alone, on its stderr alone, and on neither,
        // with each way to exit: the words, whether it printed
        // nothing, and whether it exited successfully.
        let cases: [(&[&str], bool, bool); 4] = [
            (&["--version"], false, true),
            (&["no-such-verb"], false, false),
            (&["check-ref-format", "refs/heads/main"], true, true),
            (&["check-ref-format", "refs/heads/a..b"], true, false),
        ];
        for (words, printed_nothing, exited_successfully) in cases {
            let (mut stdout, mut stdout_in) = tokio::io::duplex(PIPE);
            let (mut stderr, mut stderr_in) = tokio::io::duplex(PIPE);
            let mut winget = PassedOnInto {
                command: git(words),
                stdout: &mut stdout_in,
                stderr: &mut stderr_in,
            };
            let ended = tokio::time::timeout(limit, winget.start())
                .await
                .expect("the command ends in time")
                .expect("it started");
            assert_eq!(ended.printed_nothing, printed_nothing, "{words:?}");
            assert_eq!(ended.status.success(), exited_successfully, "{words:?}");
            assert_eq!(ended.code, ended.status.code(), "{words:?}");

            drop((stdout_in, stderr_in));
            let mut passed_on = Vec::new();
            stdout.read_to_end(&mut passed_on).await.expect("read it");
            stderr.read_to_end(&mut passed_on).await.expect("read it");
            assert_eq!(passed_on.is_empty(), printed_nothing, "{words:?}");
        }

        // The worker stopped reading both streams: one that printed
        // on either is read as one that printed.
        for words in [&["--version"][..], &["no-such-verb"]] {
            let (stdout, mut stdout_in) = tokio::io::duplex(PIPE);
            let (stderr, mut stderr_in) = tokio::io::duplex(PIPE);
            drop((stdout, stderr));
            let mut winget = PassedOnInto {
                command: git(words),
                stdout: &mut stdout_in,
                stderr: &mut stderr_in,
            };
            let ended = tokio::time::timeout(limit, winget.start())
                .await
                .expect("the command ends in time")
                .expect("it started");
            assert!(!ended.printed_nothing, "{words:?}");
        }
    }

    /// An operation of one command, as an install and an uninstall
    /// are, runs that command: what it printed is the operation's
    /// output, each stream as the command wrote it, and
    /// the operation fails where the command does, by its status. Held
    /// with `git`, which every machine of the suite has, in the place
    /// of `winget`.
    #[tokio::test]
    async fn an_operation_of_one_command_runs_it_passes_on_each_stream_and_fails_where_it_fails() {
        use tokio::io::AsyncReadExt;

        // Longer than a start of `git` takes on a busy machine.
        let limit = std::time::Duration::from_secs(120);
        // What an operation whose one command is `git` with `words`
        // came to, with its stdout and its stderr.
        let applied = async |words: &[&str]| {
            let (output, mut stdout, mut stderr) = output_of(Runs::One(Box::new(git(words))));
            let (mut on_stdout, mut on_stderr) = (String::new(), String::new());
            let (came_to, read, read_err) = tokio::time::timeout(limit, async {
                tokio::join!(
                    output,
                    stdout.read_to_string(&mut on_stdout),
                    stderr.read_to_string(&mut on_stderr),
                )
            })
            .await
            .expect("the operation ends in time");
            read.expect("read its stdout");
            read_err.expect("read its stderr");
            (came_to, on_stdout, on_stderr)
        };

        let (came_to, on_stdout, on_stderr) = applied(&["--version"]).await;
        came_to.expect("it exited 0");
        assert!(on_stdout.starts_with("git version "), "{on_stdout}");
        assert_eq!(on_stderr, "");

        let (came_to, on_stdout, on_stderr) = applied(&["no-such-verb"]).await;
        let error = came_to.expect_err("it failed");
        let WingetApplyError::Command(WingetCommandError::Command(CommandError::Status {
            command,
            ..
        })) = &error
        else {
            panic!("{error}");
        };
        assert_eq!(command, "git no-such-verb");
        assert_eq!(on_stdout, "");
        assert!(on_stderr.contains("no-such-verb"), "{on_stderr}");
    }

    /// A command that exits with 0x8A150001 and prints nothing is
    /// started again by the operation that runs it, an install's one
    /// command and each of an upgrade's alike, and one that ends so at
    /// each start fails the operation as a `winget` that cannot start.
    /// Held with `cmd`, which exits with the code it is told, in the
    /// place of `winget`.
    //
    // Only a Windows exit status holds one of winget's codes whole.
    #[cfg(windows)]
    #[tokio::test]
    async fn an_operation_starts_a_command_again_that_exited_with_0x8a150001_and_printed_nothing() {
        let silent = || {
            let mut command = Command::new("cmd");
            command.args(["/d", "/c", "exit", "-1978335231"]);
            command
        };
        // Longer than ten starts of `cmd` take on a busy machine.
        let limit = std::time::Duration::from_secs(120);

        let (output, _stdout, _stderr) = output_of(Runs::One(Box::new(silent())));
        let error = tokio::time::timeout(limit, output)
            .await
            .expect("the operation ends in time")
            .expect_err("no start ran");
        assert!(
            matches!(
                error,
                WingetApplyError::Command(WingetCommandError::Silent { .. })
            ),
            "{error}"
        );
        assert!(error.to_string().contains("at each of 5 starts"), "{error}");

        let (output, _stdout, _stderr) = output_of(Runs::EachInTurn(vec![silent()]));
        let error = tokio::time::timeout(limit, output)
            .await
            .expect("the operation ends in time")
            .expect_err("no start ran");
        let WingetApplyError::Upgrades { of: 1, failed } = &error else {
            panic!("{error}");
        };
        assert!(
            matches!(failed[..], [WingetCommandError::Silent { .. }]),
            "{error}"
        );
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
