use std::{fmt::Display, pin::Pin};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::process::{ChildStderr, ChildStdout};
use tracing::info;

use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;

use crate::spawn::spawn_checked;
use crate::{Offline, OperationType};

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
///   an `install`, to find whether the package is there.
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

/// Operations against the Windows Package Manager's `winget`, each of
/// one package in one scope.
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
}

impl WingetOperation {
    pub fn package(&self) -> &Package {
        let (WingetOperation::Install { package } | WingetOperation::Uninstall { package }) = self;
        package
    }

    /// Whether the operation is the machine's side's.
    pub fn under_sudo(&self) -> bool {
        self.package().scope.is_the_machine_s()
    }

    /// The command the operation runs.
    pub fn command(&self) -> Command {
        match self {
            WingetOperation::Install { package } => {
                let mut cmd = winget("install", package);
                cmd.args(["--silent", "--accept-package-agreements", "--no-upgrade"]);
                cmd
            }
            WingetOperation::Uninstall { package } => {
                let mut cmd = winget("uninstall", package);
                cmd.arg("--silent");
                cmd
            }
        }
    }
}

impl Display for WingetOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WingetOperation::Install { package } => write!(f, "Winget::Install({package})"),
            WingetOperation::Uninstall { package } => write!(f, "Winget::Uninstall({package})"),
        }
    }
}

#[derive(Error, Debug)]
pub enum WingetApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),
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

    /// Each operation is one `winget` of one package: winget's `install`
    /// takes several packages only by their search words.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = WingetApplyError;
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[winget] {operation}");
        spawn_checked(operation.command()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(id: &str, scope: WingetScope) -> Package {
        let id = id.to_owned();
        Package { id, scope }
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
            install.command().to_string(),
            format!("winget install {named} --silent --accept-package-agreements --no-upgrade")
        );
        let uninstall = WingetOperation::Uninstall { package: own };
        assert_eq!(
            uninstall.command().to_string(),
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
            install.command().to_string(),
            format!(
                "sudo -A winget install {named} --silent --accept-package-agreements --no-upgrade"
            )
        );
        let uninstall = WingetOperation::Uninstall { package: machine };
        assert_eq!(
            uninstall.command().to_string(),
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
