//! A version list: every package a package manager holds as installed,
//! each with its version, as the machine gives it.
//!
//! A reading starts the manager's own query, which needs no root and
//! writes nothing, and parses what it printed with a pure function. A
//! line of it that is no package and version fails the reading by name:
//! a list is whole or it is none.
//!
//! A manager is added in three places: a variant of [`PackageManager`],
//! its operations' arm in [`PackageManager::of`], and its reading's arm
//! in [`PackageManager::versions`], which calls one function of the
//! manager's own module.

use std::collections::BTreeMap;
use std::fmt::Display;

use lusid_operation::Operation;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::resources::{
    apt::{self, AptStateError},
    pacman::{self, PacmanStateError},
};

/// The packages of one version list: each package's name, as its manager
/// names it, with the version that is installed. dpkg holds one name
/// once for each architecture, so a package of dpkg's is named with its
/// architecture, as `curl:amd64`.
pub type Versions = BTreeMap<String, String>;

/// What an upgrade's change names for one package: the version that is
/// installed and the version the upgrade installs.
///
/// Its `Display` is in the words of a version list's reader:
/// `8.14.1-1 -> 8.14.1-2`, and `added at 1.0` for a package the upgrade
/// adds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionStep {
    /// The version that is installed, and `None` for a package the
    /// upgrade adds.
    pub from: Option<String>,

    /// The version the upgrade installs.
    pub to: String,
}

impl Display for VersionStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let VersionStep { from, to } = self;
        match from {
            Some(from) => write!(f, "{from} -> {to}"),
            None => write!(f, "added at {to}"),
        }
    }
}

/// The packages of one upgrade's change: each package's name, as its
/// manager names it, with what the change names for it.
pub type VersionSteps = BTreeMap<String, VersionStep>;

/// A package manager lusid reads a version list of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PackageManager {
    /// dpkg's database, which apt installs into.
    Apt,

    /// pacman's database. A package an AUR helper built is held there
    /// too.
    Pacman,
}

impl PackageManager {
    /// The manager whose packages `operation` may change, and `None`
    /// for an operation that changes no package of a manager lusid reads
    /// a list of. It goes by the operation's family: an `apt-get update`
    /// changes no package, and is an operation of apt's all the same.
    //
    // TODO(cc): an operation of `Brew` and of `Winget` changes a package,
    // and neither manager has a reading yet.
    pub fn of(operation: &Operation) -> Option<Self> {
        match operation {
            Operation::Apt(_) => Some(Self::Apt),
            Operation::Pacman(_) | Operation::Aur(_) => Some(Self::Pacman),
            // Every other family, by name, so that the compiler asks
            // where a new one goes.
            Operation::AptRepo(_)
            | Operation::Podman(_)
            | Operation::Brew(_)
            | Operation::Defaults(_)
            | Operation::Registry(_)
            | Operation::Winget(_)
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
    /// and writes nothing. In a root the worker was started inside it
    /// reads that root's database, which needs no machine that is
    /// booted.
    pub async fn versions(self) -> Result<Versions, VersionsError> {
        match self {
            Self::Apt => apt::versions().await,
            Self::Pacman => pacman::versions().await,
        }
    }

    /// The manager's name, as a person reads it.
    pub fn word(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Pacman => "pacman",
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
        apt::AptOperation, apt_repo::AptRepoOperation, aur::AurOperation, pacman::PacmanOperation,
    };

    use super::*;

    /// An operation of apt's or of pacman's is its manager's, whatever it
    /// does, an AUR helper's install is pacman's, and an operation of any
    /// other family is no manager's.
    #[test]
    fn an_operation_is_of_the_manager_whose_packages_its_family_changes() {
        let update = Operation::Apt(AptOperation::Update);
        assert_eq!(PackageManager::of(&update), Some(PackageManager::Apt));
        let upgrade = Operation::Pacman(PacmanOperation::Upgrade);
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
