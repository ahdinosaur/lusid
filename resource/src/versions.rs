//! A version list: every package a package manager holds as installed,
//! each with its version, as the machine gives it.
//!
//! A reading starts the manager's own query, which needs no root and
//! changes no package, and parses what it printed with a pure function.
//! It writes nothing, but for winget's, which writes files of winget's
//! own. A line of it that is no package and version fails the reading
//! by name: a list is whole or it is none.
//!
//! A manager is added in three places: a variant of [`PackageManager`],
//! its operations' arm in [`PackageManager::of`], and its reading's arm
//! in [`PackageManager::versions`], which calls one function of the
//! manager's own module.

use std::collections::BTreeMap;
use std::fmt::Display;

use lusid_operation::{Left, LeftPackage, Operation};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::resources::{
    apt::{self, AptStateError},
    brew::{self, BrewVersionsError},
    pacman::{self, PacmanStateError},
    winget::{self, WingetVersionsError},
};

/// The packages of one version list: each package's name, as its manager
/// names it, with the version that is installed. dpkg holds one name
/// once for each architecture, so a package of dpkg's is named with its
/// architecture, as `curl:amd64`. Homebrew holds a formula and a cask of
/// one name as two packages, so a package of Homebrew's is named with
/// its kind, as `formula/xz`, and it keeps a formula at each version
/// nothing cleaned up, so such a formula's version is each one it holds
/// with a space between, as `5.8.3 5.8.4`. A package of winget's is
/// named by its id in winget's source, with no scope: winget lists the
/// machine's packages and the user's together, and says of none whose
/// it is.
pub type Versions = BTreeMap<String, String>;

/// What an upgrade names for one package: the version that is
/// installed and the version that waits, and whether the upgrade moves
/// the package there or leaves it where it is.
///
/// Its `Display` is in the words of a version list's reader:
/// `8.14.1-1 -> 8.14.1-2`, `added at 1.0` for a package the upgrade
/// adds, and `stays at 1.0, where 2.0 waits` for one it leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionStep {
    /// The version that is installed, and `None` for a package the
    /// upgrade adds.
    pub from: Option<String>,

    /// The version the upgrade installs, or the one that waits for a
    /// package it leaves.
    pub to: String,

    /// Whether the upgrade leaves the package at `from`, which is then
    /// always there: nothing is left of a package that is not
    /// installed.
    pub left: bool,
}

impl Display for VersionStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let VersionStep { from, to, left } = self;
        match (from, left) {
            (Some(from), true) => write!(f, "stays at {from}, where {to} waits"),
            (Some(from), false) => write!(f, "{from} -> {to}"),
            (None, _) => write!(f, "added at {to}"),
        }
    }
}

/// The packages of one upgrade: each package's name, as its manager
/// names it, with what the upgrade names for it.
pub type VersionSteps = BTreeMap<String, VersionStep>;

/// The packages `left` names, what a run leaves of an atom: each
/// package an upgrade leaves where it is, as a step it does not take.
/// None for anything else a run leaves, and for nothing left.
pub fn left_steps(left: Option<&Left>) -> VersionSteps {
    let packages = match left {
        Some(Left::Packages(packages)) => &packages[..],
        Some(Left::Start) | None => &[],
    };
    let steps = packages.iter().map(
        |LeftPackage {
             package, at, waits, ..
         }| {
            let step = VersionStep {
                from: Some(at.clone()),
                to: waits.clone(),
                left: true,
            };
            (package.clone(), step)
        },
    );
    steps.collect()
}

/// When a package manager's lists were last refreshed: what the probe
/// of an upgrade says of the lists it read, and the probe of a refresh
/// of the lists it would read again.
///
/// None of apt, Homebrew, pacman and winget tells such a thing as
/// data: no page of pacman 7.0.0 gives a reading of when `-y` last
/// ran, and winget v1.30.320 says of its index when its source wrote
/// it, and not when the machine fetched it. No page
/// of apt 3.0.4 gives a reading of when `apt-get update` last ran: a
/// list's `Date` is when its archive last changed, and a list file's
/// own time is the server's. Homebrew 7.0.11 prints the time of its package
/// data among the lines of `brew config`, which its manual gives for a
/// bug report and in no form it promises.
///
/// So a state says an age only where lusid made the fetch itself, as a
/// `pacman-upgrade` item's probe does.
///
/// Note(cc): no variant holds a time a manager gave, since no manager
/// with an upgrade item tells. The first manager whose own pages give a
/// reading of its last refresh adds the variant that holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Refreshed {
    /// The package manager does not tell, so the answer may be of any
    /// age.
    CannotTell,

    /// The reading fetched the lists itself, just before it read them,
    /// so the answer is as old as the reading. It holds no time of its
    /// own: the run's record times the event that holds the state.
    ByTheReading,
}

/// A package manager lusid reads a version list of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PackageManager {
    /// dpkg's database, which apt installs into.
    Apt,

    /// pacman's database. A package an AUR helper built is held there
    /// too.
    Pacman,

    /// Homebrew's Cellar and Caskroom: its formulae and its casks.
    Brew,

    /// What winget finds installed on a Windows machine and matches to
    /// a package of its own source: the machine's packages and those of
    /// the user who asks, together.
    Winget,
}

impl PackageManager {
    /// The manager whose packages `operation` may change, and `None`
    /// for an operation that changes no package of a manager lusid reads
    /// a list of. It goes by the operation's family: an `apt-get update`
    /// changes no package, and is an operation of apt's all the same.
    pub fn of(operation: &Operation) -> Option<Self> {
        match operation {
            Operation::Apt(_) => Some(Self::Apt),
            Operation::Pacman(_) | Operation::Aur(_) => Some(Self::Pacman),
            Operation::Brew(_) => Some(Self::Brew),
            Operation::Winget(_) => Some(Self::Winget),
            // Every other family, by name, so that the compiler asks
            // where a new one goes.
            Operation::AptRepo(_)
            | Operation::Podman(_)
            | Operation::Defaults(_)
            | Operation::Registry(_)
            | Operation::WindowsService(_)
            | Operation::ScheduledTask(_)
            | Operation::Launchd(_)
            | Operation::Flatpak(_)
            | Operation::File(_)
            | Operation::Directory(_)
            | Operation::Command(_)
            | Operation::Git(_)
            | Operation::Systemd(_)
            | Operation::User(_)
            | Operation::Group(_) => None,
        }
    }

    /// Read this manager's version list off the machine. It starts the
    /// manager's query as the user the worker runs as, with no `sudo`,
    /// and changes no package. It writes nothing, but for winget's,
    /// which writes files of winget's own: its log, its copy of its
    /// source's index, and what it fetches of each package it lists.
    /// In a root the worker was started inside it
    /// reads that root's database, which needs no machine that is
    /// booted.
    pub async fn versions(self) -> Result<Versions, VersionsError> {
        match self {
            Self::Apt => apt::versions().await,
            Self::Pacman => pacman::versions().await,
            Self::Brew => brew::versions().await,
            Self::Winget => winget::versions().await,
        }
    }

    /// The manager's name, as a person reads it.
    pub fn word(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Pacman => "pacman",
            Self::Brew => "brew",
            Self::Winget => "winget",
        }
    }
}

impl Display for PackageManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.word())
    }
}

/// Why a version list could not be read.
#[derive(Error, Debug)]
pub enum VersionsError {
    /// `dpkg-query` could not be run, or a line of what it wrote is no
    /// package, version, architecture and status.
    #[error("dpkg's list of installed packages could not be read: {0}")]
    Apt(#[source] AptStateError),

    /// `pacman -Q` could not be run, or a line of what it wrote is no
    /// package and version.
    #[error("pacman's list of installed packages could not be read: {0}")]
    Pacman(#[source] PacmanStateError),

    /// `brew list --versions --json` could not be run, or what it wrote
    /// is no list of formulae and casks, each with a version.
    #[error("Homebrew's list of installed packages could not be read: {0}")]
    Brew(#[source] BrewVersionsError),

    /// `winget dscv3 package --export` failed, or a line of what it
    /// wrote is no package of winget's own source at a version.
    #[error("winget's list of installed packages could not be read: {0}")]
    Winget(#[source] WingetVersionsError),

    /// The manager's list names one package twice, so it is no list of
    /// what is installed.
    #[error("{manager}'s list of installed packages names {package} twice")]
    Twice {
        manager: PackageManager,
        package: String,
    },
}

/// The list of `manager` that holds each of `packages`, a name and a
/// version, and an error where two of them have one name.
pub(crate) fn listed(
    manager: PackageManager,
    packages: impl IntoIterator<Item = (String, String)>,
) -> Result<Versions, VersionsError> {
    let mut versions = Versions::new();
    for (package, version) in packages {
        if versions.contains_key(&package) {
            return Err(VersionsError::Twice { manager, package });
        }
        versions.insert(package, version);
    }
    Ok(versions)
}

#[cfg(test)]
mod tests {
    use lusid_operation::operations::{
        apt::AptOperation,
        apt_repo::AptRepoOperation,
        aur::AurOperation,
        brew::BrewOperation,
        pacman::PacmanOperation,
        winget::{Package, WingetOperation, WingetScope},
    };

    use super::*;

    /// An operation of apt's, of pacman's, of Homebrew's or of winget's
    /// is its manager's, whatever it does, an AUR helper's install is
    /// pacman's, and an operation of any other family is no manager's.
    #[test]
    fn an_operation_is_of_the_manager_whose_packages_its_family_changes() {
        let uninstalled = Operation::Winget(WingetOperation::Uninstall {
            package: Package {
                id: "jqlang.jq".to_owned(),
                scope: WingetScope::Machine,
            },
        });
        assert_eq!(
            PackageManager::of(&uninstalled),
            Some(PackageManager::Winget)
        );
        let poured = Operation::Brew(BrewOperation::Install {
            packages: vec!["wget".to_owned()],
            cask: false,
        });
        assert_eq!(PackageManager::of(&poured), Some(PackageManager::Brew));
        let update = Operation::Apt(AptOperation::Update);
        assert_eq!(PackageManager::of(&update), Some(PackageManager::Apt));
        let upgrade = Operation::Pacman(PacmanOperation::RefreshAndUpgrade);
        assert_eq!(PackageManager::of(&upgrade), Some(PackageManager::Pacman));
        let built = Operation::Aur(AurOperation::Install {
            packages: vec!["paru".to_owned()],
        });
        assert_eq!(PackageManager::of(&built), Some(PackageManager::Pacman));
        let sources = Operation::AptRepo(AptRepoOperation::Remove {
            name: "docker".to_owned(),
            paths: Vec::new(),
        });
        assert_eq!(PackageManager::of(&sources), None);
    }

    /// A list that names a package twice is refused by the manager's
    /// name and the package's.
    #[test]
    fn a_list_that_names_a_package_twice_is_refused_by_name() {
        let twice = [
            ("curl".to_owned(), "8.14.1-2".to_owned()),
            ("curl".to_owned(), "8.14.1-3".to_owned()),
        ];
        let error = listed(PackageManager::Pacman, twice).expect_err("the list is refused");
        assert_eq!(
            error.to_string(),
            "pacman's list of installed packages names curl twice"
        );
    }
}
