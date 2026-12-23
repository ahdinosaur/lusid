//! A machine's lock: the file of its project that says which version of
//! each package the machine is held to.
//!
//! `docs/reference/lock.md` has the format. A [`Lock`] is the file as
//! read, and [`Lock::parse`] is the one reading. On a locked machine the
//! worker tells each apt atom that wants its package installed what the
//! lock holds for it, and adds one atom of its own, of no item, for the
//! lock's packages no item names ([`hold`]). What the machine has
//! installed is held against the lock as the run begins, in the core
//! (`Run::held_to`).
//!
//! A preview told to write the lock reads one off the machine
//! ([`read_off_the_machine`]): it fetches apt's lists, and changes
//! nothing else. The worker writes no file. It sends the lock in its
//! stream, and whoever started it writes the file in the project.

use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_apply_stdio::WrittenLock;
use lusid_cmd::CommandError;
use lusid_ctx::{Locked, LockedFile};
use lusid_operation::operations::apt::pin::{self, At, PinError, Pinned};
use lusid_plan::{Atom, PlanMeta, PlanTree};
use lusid_resource::{
    Resource,
    apt::{AptResource, AptStateError, Held, Installed, installed},
};
use lusid_system::{Arch, NoWindowsCase, OsKind};

use crate::sources::{Source, SourcesError};

/// The version of the lock's format this lusid reads and writes.
pub const LOCK_VERSION: u32 = 1;

/// A machine's lock, as its file holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    /// The version of the format: [`LOCK_VERSION`].
    pub version: u32,

    /// Each source of apt's the lock holds, each `[[source]]`.
    #[serde(default, rename = "source", skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<LockedSource>,

    /// Each package the machine is to hold, each `[[package]]`.
    #[serde(default, rename = "package", skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<LockedPackage>,
}

/// One source of apt's, and the instant it is read at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedSource {
    /// The archive, as a source's `URIs` names it.
    pub uri: String,

    /// The suite, as a source's `Suites` names it.
    pub suite: String,

    /// The instant the source is read at, as apt writes a snapshot's ID:
    /// `YYYYMMDDTHHMMSSZ`, in UTC, the value of a source's `Snapshot`
    /// (`sources.list(5)` of apt 3.0.4). None for a source with no
    /// snapshot service, whose packages are held by version and digest
    /// all the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
}

/// One package the machine is to hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedPackage {
    /// The package's name.
    pub name: String,

    /// The version, as dpkg writes it.
    pub version: String,

    /// The architecture, as dpkg writes it: `amd64`, `arm64`, `all`.
    pub arch: String,

    /// The SHA-256 of the package's file, in lowercase hex.
    pub sha256: String,
}

impl LockedPackage {
    /// The package as an apt atom holds it.
    pub fn held(&self) -> Held {
        Held {
            package: self.name.clone(),
            version: self.version.clone(),
            arch: self.arch.clone(),
        }
    }
}

/// Why a file is no lock.
#[derive(Debug, Error)]
pub enum NotALock {
    /// The text is no TOML, or holds a key a lock does not, or lacks one
    /// it needs.
    #[error("{0}")]
    Toml(#[from] toml::de::Error),

    /// The file is of a version this lusid does not read.
    #[error("it is of version {found}, and this lusid reads version {LOCK_VERSION}")]
    Version { found: u32 },

    /// A source's `uri` or `suite` is empty.
    #[error("a source has an empty `{key}`")]
    SourceKeyEmpty { key: &'static str },

    /// A source's `snapshot` is not written as apt writes an ID.
    #[error(
        "the snapshot {snapshot:?} of the source {uri} {suite} is no instant: one is written as apt writes a snapshot's ID, YYYYMMDDTHHMMSSZ, as 20261201T000000Z"
    )]
    Snapshot {
        uri: String,
        suite: String,
        snapshot: String,
    },

    /// One source is held twice.
    #[error("it holds the source {uri} {suite} twice")]
    SourceTwice { uri: String, suite: String },

    /// A package's name, version, architecture or digest is none.
    #[error("the package {name:?} has {why}")]
    Package { name: String, why: &'static str },

    /// One package is held twice for one architecture.
    #[error("it holds the package {name} ({arch}) twice")]
    PackageTwice { name: String, arch: String },
}

/// Why a machine's lock cannot be used.
#[derive(Debug, Error)]
pub enum LockError {
    /// The entry names a lock file that is not there.
    #[error(
        "the lock file {} is not there: the machine's entry names it as its `lock`, so the machine is locked, and a locked machine runs only against its lock. Write the lock, or take the `lock` key out of the entry to let the machine float",
        path.display()
    )]
    Missing { path: PathBuf },

    /// The lock file is there and could not be read.
    #[error("the lock file {} cannot be read: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The file reads, and is no lock.
    #[error("the file {} is no lock: {reason}", path.display())]
    NotALock {
        path: PathBuf,
        #[source]
        reason: NotALock,
    },

    /// The plan wants packages installed that the lock does not hold,
    /// so no version of them is the machine's to hold. `packages` is
    /// never empty.
    #[error(
        "the plan names {} package(s) that the machine's lock does not hold: {}. A locked machine installs a package only at the version its lock holds, so nothing was probed. Write the lock again, so that it holds them",
        packages.len(),
        packages.join(", ")
    )]
    NotHeld { packages: Vec<String> },

    /// What the machine has installed could not be read, so it cannot
    /// be held against the lock.
    #[error(
        "the machine's installed packages could not be read to hold them against its lock: {0}"
    )]
    Installed(#[source] AptStateError),

    /// The sources of apt's the machine holds could not be read, so
    /// they cannot be held against the lock.
    #[error("the machine's sources of apt's could not be read to hold them against its lock: {0}")]
    Sources(#[source] SourcesError),

    /// A lock was to be written, and apt's lists could not be fetched.
    #[error("apt's lists could not be fetched, so no lock was written: {0}")]
    Fetch(#[source] CommandError),

    /// A lock was to be written, and what it would hold could not be
    /// read from apt. A package the plan names that no source of the
    /// machine holds ends so, by apt's own words.
    #[error("what the lock would hold could not be read from apt, so no lock was written: {0}")]
    Pin(#[source] PinError),

    /// What was read off the machine makes no lock.
    #[error("what was read off the machine makes no lock, so none was written: {0}")]
    NotWritable(#[source] NotALock),
}

impl Lock {
    /// Read `text` as a lock. A text that is no lock is refused, and
    /// never read as a lock that holds less.
    pub fn parse(text: &str) -> Result<Self, NotALock> {
        let lock: Lock = toml::from_str(text)?;
        if lock.version != LOCK_VERSION {
            return Err(NotALock::Version {
                found: lock.version,
            });
        }
        let mut sources = BTreeSet::new();
        for LockedSource {
            uri,
            suite,
            snapshot,
        } in &lock.sources
        {
            for (key, value) in [("uri", uri), ("suite", suite)] {
                if value.is_empty() {
                    return Err(NotALock::SourceKeyEmpty { key });
                }
            }
            if let Some(snapshot) = snapshot
                && !is_instant(snapshot)
            {
                return Err(NotALock::Snapshot {
                    uri: uri.clone(),
                    suite: suite.clone(),
                    snapshot: snapshot.clone(),
                });
            }
            if !sources.insert((uri, suite)) {
                return Err(NotALock::SourceTwice {
                    uri: uri.clone(),
                    suite: suite.clone(),
                });
            }
        }
        let mut packages = BTreeSet::new();
        for LockedPackage {
            name,
            version,
            arch,
            sha256,
        } in &lock.packages
        {
            let why = if !is_package_name(name) {
                Some("a name that is no package's")
            } else if !is_version(version) {
                Some("a version that is none of dpkg's")
            } else if !is_word(arch) {
                Some("an architecture that is none of dpkg's")
            } else if !is_sha256(sha256) {
                Some("a `sha256` that is not 64 lowercase hex digits")
            } else {
                None
            };
            if let Some(why) = why {
                let name = name.clone();
                return Err(NotALock::Package { name, why });
            }
            if !packages.insert((name, arch)) {
                return Err(NotALock::PackageTwice {
                    name: name.clone(),
                    arch: arch.clone(),
                });
            }
        }
        Ok(lock)
    }

    /// Read the lock file at `path`. A file that is not there is said
    /// as that, by its path.
    pub fn read(path: &Path) -> Result<Self, LockError> {
        let path = || path.to_path_buf();
        let text = std::fs::read_to_string(path()).map_err(|source| match source.kind() {
            io::ErrorKind::NotFound => LockError::Missing { path: path() },
            _ => LockError::Read {
                path: path(),
                source,
            },
        })?;
        Self::parse(&text).map_err(|reason| LockError::NotALock {
            path: path(),
            reason,
        })
    }

    /// The lock of a machine that holds `sources` and would have
    /// `packages`: each source once, at the instant its own entry names,
    /// and each package with its digest.
    fn of(sources: &[Source], packages: &[Pinned]) -> Self {
        let source = |source: &Source| LockedSource {
            uri: source.uri.clone(),
            suite: source.suite.clone(),
            snapshot: source.snapshot.clone(),
        };
        let package = |pinned: &Pinned| LockedPackage {
            name: pinned.at.package.clone(),
            version: pinned.at.version.clone(),
            arch: pinned.at.arch.clone(),
            sha256: pinned.sha256.clone(),
        };
        Lock {
            version: LOCK_VERSION,
            sources: sources.iter().map(source).collect(),
            packages: packages.iter().map(package).collect(),
        }
    }

    /// What the lock holds, as an operation of a locked install reads
    /// it: each package's file, and whether a source is held at an
    /// instant.
    pub fn locked(&self) -> Locked {
        let file = |held: &LockedPackage| LockedFile {
            package: held.name.clone(),
            version: held.version.clone(),
            arch: held.arch.clone(),
            sha256: held.sha256.clone(),
        };
        Locked {
            files: self.packages.iter().map(file).collect(),
            at_an_instant: self.sources.iter().any(|held| held.snapshot.is_some()),
        }
    }

    /// The sources of `sources`, those the machine holds, that the lock
    /// does not hold, in their order. A source is held by its archive
    /// and its suite as written, but for a `/` at the archive's end,
    /// which apt reads the same with and without.
    pub fn not_held(&self, sources: &[Source]) -> Vec<Source> {
        let archive = |uri: &str| uri.trim_end_matches('/').to_owned();
        let holds = |source: &Source| {
            let mut held = self.sources.iter();
            held.any(|held| {
                archive(&held.uri) == archive(&source.uri) && held.suite == source.suite
            })
        };
        let not_held = sources.iter().filter(|source| !holds(source));
        not_held.cloned().collect()
    }

    /// What the lock holds for the package an item names as `name`, on
    /// a machine whose own architecture dpkg calls `native`: the package
    /// of that architecture, or the one that is the same on every
    /// machine.
    fn named(&self, name: &str, native: &str) -> Option<&LockedPackage> {
        let mut named = self.packages.iter().filter(|held| held.name == name);
        named.find(|held| held.arch == native || held.arch == "all")
    }
}

/// Whether `snapshot` is an instant as apt writes a snapshot's ID:
/// `YYYYMMDDTHHMMSSZ`.
pub(crate) fn is_instant(snapshot: &str) -> bool {
    let bytes = snapshot.as_bytes();
    bytes.len() == 16
        && bytes[8] == b'T'
        && bytes[15] == b'Z'
        && bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[9..15].iter().all(u8::is_ascii_digit)
}

/// Whether `name` can be a package's: lowercase letters, digits, `+`,
/// `-` and `.`, two or more, the first a letter or a digit
/// (`deb-src-control(5)` of dpkg 1.22.22, `Source`, whose rule a binary package's name follows).
fn is_package_name(name: &str) -> bool {
    let is_in =
        |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"+-.".contains(byte);
    let bytes = name.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphanumeric() && bytes.iter().all(is_in)
}

/// Whether `version` can be a package's, by `deb-version(7)` of dpkg
/// 1.22.22: `[epoch:]upstream-version[-debian-revision]`.
///
/// - The epoch is a number that fits dpkg's own, a signed 32 bits.
/// - The revision is what follows the last hyphen, and is not empty:
///   letters, digits and `+.~`.
/// - The upstream version starts with a digit and holds letters, digits
///   and `.+~`, a hyphen where there is a revision, and a `:` where
///   there is an epoch.
fn is_version(version: &str) -> bool {
    let (epoch, rest) = match version.split_once(':') {
        Some((epoch, rest)) => (Some(epoch), rest),
        None => (None, version),
    };
    let is_number = |epoch: &str| {
        epoch.bytes().all(|byte| byte.is_ascii_digit()) && epoch.parse::<i32>().is_ok()
    };
    let (upstream, revision) = match rest.rsplit_once('-') {
        Some((upstream, revision)) => (upstream, Some(revision)),
        None => (rest, None),
    };
    let in_revision = |byte: u8| byte.is_ascii_alphanumeric() || b"+.~".contains(&byte);
    let in_upstream = |byte: u8| {
        in_revision(byte)
            || (revision.is_some() && byte == b'-')
            || (epoch.is_some() && byte == b':')
    };
    epoch.is_none_or(is_number)
        && upstream.starts_with(|first: char| first.is_ascii_digit())
        && upstream.bytes().all(in_upstream)
        && revision.is_none_or(|revision| !revision.is_empty() && revision.bytes().all(in_revision))
}

/// Whether `word` can be an architecture's name: lowercase letters,
/// digits and `-`.
fn is_word(word: &str) -> bool {
    let is_in = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    !word.is_empty() && word.bytes().all(is_in)
}

fn is_sha256(digest: &str) -> bool {
    let is_in = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    digest.len() == 64 && digest.bytes().all(is_in)
}

/// What dpkg calls the architecture a machine's entry declares.
pub(crate) fn dpkg_arch(arch: Arch) -> &'static str {
    match arch {
        Arch::X86_64 => "amd64",
        Arch::Aarch64 => "arm64",
    }
}

/// Every atom of `tree`, in the tree's order.
fn atoms(tree: &PlanTree<Atom>) -> Vec<&Atom> {
    match tree {
        PlanTree::Leaf { node, .. } => vec![node],
        PlanTree::Branch { children, .. } => children.iter().flat_map(atoms).collect(),
    }
}

/// Every package the atoms of `tree` hold to the lock, once [`hold`] has
/// told them: that of each atom that wants its package installed, then
/// those of the lock's own atom. A package an item wants gone is none
/// of them, so it is held to no version.
pub(crate) fn held_in(tree: &PlanTree<Atom>) -> Vec<Held> {
    let held = |atom: &Atom| match &atom.resource {
        Resource::Apt(AptResource::PresentAt(held)) => vec![held.clone()],
        Resource::Apt(AptResource::Held { packages }) => packages.clone(),
        _ => Vec::new(),
    };
    atoms(tree).into_iter().flat_map(held).collect()
}

/// The packages the atoms of `tree` want installed, on a machine that
/// is told of no lock: what a lock has to hold beside what is installed.
pub(crate) fn wanted_in(tree: &PlanTree<Atom>) -> Vec<String> {
    let wanted = |atom: &Atom| match &atom.resource {
        Resource::Apt(AptResource::Present { package }) => Some(package.clone()),
        _ => None,
    };
    atoms(tree).into_iter().filter_map(wanted).collect()
}

/// What a preview that writes a lock sends: the lock of a machine that
/// holds `sources` and would have `would`, as its file's text, with the
/// sources it holds at no instant and the packages it cannot hold.
fn written(sources: &[Source], would: &pin::WouldHold) -> Result<WrittenLock, LockError> {
    let lock = Lock::of(sources, &would.packages);
    let text = toml::to_string(&lock).expect("a lock is written as TOML");
    // The file is read by the one reading, so what is written is held
    // to it here: a name or a version it refuses is said now.
    Lock::parse(&text).map_err(LockError::NotWritable)?;
    let no_instant = sources.iter().filter(|source| source.snapshot.is_none());
    let unheld = |at: &At| format!("{} ({}) at {}", at.package, at.arch, at.version);
    Ok(WrittenLock {
        lock: text,
        no_instant: no_instant.map(Source::to_string).collect(),
        in_no_index: would.in_no_index.iter().map(unheld).collect(),
    })
}

/// Whether a worker built for `os` reads a machine's lock off its
/// machine. A lock holds apt's packages and sources, and the read
/// fetches apt's lists under `sudo`, so a worker built for Windows is
/// refused it by name, before it reads its rights or the plan: no run
/// there starts `sudo`.
pub(crate) fn is_read_off_a_machine_by_a_worker_for(os: OsKind) -> Result<(), NoWindowsCase> {
    match os {
        OsKind::Linux | OsKind::Macos => Ok(()),
        OsKind::Windows => Err(NoWindowsCase {
            piece: "a machine's lock read off the machine",
        }),
    }
}

/// Read the machine's lock off the machine, for a plan that wants
/// `wanted` installed: every source of apt's the machine holds, and
/// every package it would have once each installed package is brought
/// to what those sources hold and `wanted` is added.
///
/// It fetches apt's lists, under `sudo`, and changes nothing else: what
/// apt would install is read from a simulation, and each version and
/// digest from the lists. A source is read as its own entry has it, at
/// an instant where the entry names one. The check of an index's age is
/// off for the fetch where any source is at an instant, as it is for a
/// locked install.
pub(crate) async fn read_off_the_machine(wanted: &[String]) -> Result<WrittenLock, LockError> {
    let sources = crate::sources::of_the_machine()
        .await
        .map_err(LockError::Sources)?;
    let at_an_instant = sources.iter().any(|source| source.snapshot.is_some());
    let fetched = pin::fetch(at_an_instant).sudo().run().await;
    fetched.map_err(LockError::Fetch)?;
    let installed = installed().await.map_err(LockError::Installed)?;
    let at = |held: &Installed| At {
        package: held.package.clone(),
        version: held.version.clone(),
        arch: held.arch.clone(),
    };
    let installed: Vec<At> = installed.iter().map(at).collect();
    let would = pin::would_hold(wanted, &installed)
        .await
        .map_err(LockError::Pin)?;
    written(&sources, &would)
}

/// Hold the atoms of `tree` to `lock`, on a machine whose own
/// architecture dpkg calls `native`.
///
/// Each apt atom that wants its package installed is told what the lock
/// holds for it. One whose package the lock does not hold refuses the
/// plan, by each such package's name: no version of it is the
/// machine's to hold.
///
/// The tree then gains one atom more, of no item, so with no path: the
/// packages of the lock that no apt atom of the plan names, each held
/// to the lock where it is installed. It is the last child of the
/// tree's root, so no other atom's place moves, and it requires
/// nothing.
pub(crate) fn hold(
    tree: PlanTree<Atom>,
    lock: &Lock,
    native: &str,
) -> Result<PlanTree<Atom>, LockError> {
    let package_of = |atom: &Atom| match &atom.resource {
        Resource::Apt(AptResource::Present { package }) => Some((package.clone(), true)),
        Resource::Apt(AptResource::Absent { package, .. }) => Some((package.clone(), false)),
        _ => None,
    };
    let named: Vec<(String, bool)> = atoms(&tree).into_iter().filter_map(package_of).collect();
    let not_held: Vec<String> = named
        .iter()
        .filter(|(package, wanted)| *wanted && lock.named(package, native).is_none())
        .map(|(package, _)| package.clone())
        .collect();
    if !not_held.is_empty() {
        return Err(LockError::NotHeld { packages: not_held });
    }
    let told = tree.map(|atom: Atom| {
        let Resource::Apt(apt @ AptResource::Present { package }) = &atom.resource else {
            return atom;
        };
        let held = lock
            .named(package, native)
            .expect("every package the plan wants is held, by the check above")
            .held();
        Atom {
            resource: Resource::Apt(apt.clone().held_to(held)),
            ..atom
        }
    });
    // A package an item wants gone is named by the plan too, whatever
    // its architecture: the lock's atom leaves it to that item.
    let is_named = |held: &LockedPackage| {
        named.iter().any(|(package, wanted)| {
            *package == held.name
                && (!wanted || lock.named(package, native).is_some_and(|it| it == held))
        })
    };
    let packages: Vec<Held> = lock
        .packages
        .iter()
        .filter(|held| !is_named(held))
        .map(LockedPackage::held)
        .collect();
    let resource = Resource::Apt(AptResource::Held { packages });
    let lock_s = PlanTree::Leaf {
        meta: PlanMeta::default(),
        node: Atom {
            key: resource.key(&""),
            paths: Vec::new(),
            resource,
        },
    };
    Ok(match told {
        PlanTree::Branch { meta, mut children } => {
            children.push(lock_s);
            PlanTree::Branch { meta, children }
        }
        leaf @ PlanTree::Leaf { .. } => PlanTree::branch(PlanMeta::default(), [leaf, lock_s]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_built_for_windows_is_refused_a_lock_read_off_its_machine_by_name() {
        for os in [OsKind::Linux, OsKind::Macos] {
            assert_eq!(is_read_off_a_machine_by_a_worker_for(os), Ok(()), "{os}");
        }
        let refused = is_read_off_a_machine_by_a_worker_for(OsKind::Windows).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "lusid has no Windows case of a machine's lock read off the machine yet"
        );
    }

    const DIGEST: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

    fn lock_text() -> String {
        format!(
            r#"version = 1

[[source]]
uri = "http://deb.debian.org/debian"
suite = "trixie"
snapshot = "20261201T000000Z"

[[source]]
uri = "https://apt.example.com/tools"
suite = "stable"

[[package]]
name = "curl"
version = "8.14.1-2"
arch = "amd64"
sha256 = "{DIGEST}"

[[package]]
name = "tzdata"
version = "2025b-4+deb13u1"
arch = "all"
sha256 = "{DIGEST}"
"#
        )
    }

    /// What an operation reads of a lock: each package's file with its
    /// SHA-256, and that a source is held at an instant where one is.
    #[test]
    fn a_lock_hands_an_operation_each_package_s_file_and_whether_a_source_is_at_an_instant() {
        let locked = Lock::parse(&lock_text()).expect("the lock reads").locked();
        assert!(locked.at_an_instant);
        let curl = locked.file("curl", "amd64").expect("the lock holds curl");
        assert_eq!(
            (curl.version.as_str(), curl.sha256.as_str()),
            ("8.14.1-2", DIGEST)
        );
        assert_eq!(locked.file("curl", "arm64"), None);

        let floats = lock_text().replace("snapshot = \"20261201T000000Z\"\n", "");
        let locked = Lock::parse(&floats).expect("the lock reads").locked();
        assert!(!locked.at_an_instant);
    }

    /// The lock of [`lock_text`] holds Debian's `trixie` and the tools'
    /// `stable`. A source the machine holds is held by its archive and
    /// its suite: another suite of a held archive is not, and neither
    /// is another archive of a held suite.
    #[test]
    fn an_apt_source_the_lock_does_not_hold_is_told_from_one_it_holds() {
        let lock = Lock::parse(&lock_text()).expect("a lock");
        let source = |uri: &str, suite: &str| Source {
            uri: uri.into(),
            suite: suite.into(),
            snapshot: None,
        };
        let held = [
            source("http://deb.debian.org/debian", "trixie"),
            source("http://deb.debian.org/debian/", "trixie"),
            source("https://apt.example.com/tools", "stable"),
        ];
        assert_eq!(lock.not_held(&held), []);

        let not_held = [
            source("http://deb.debian.org/debian", "trixie-backports"),
            source("https://apt.example.org/tools", "stable"),
            source("http://deb.debian.org/debian/extra", "trixie"),
        ];
        let mut machine = held.to_vec();
        machine.extend(not_held.iter().cloned());
        assert_eq!(lock.not_held(&machine), not_held);

        // A lock that holds no source holds none of the machine's.
        let empty = Lock::parse("version = 1\n").expect("a lock");
        assert_eq!(empty.not_held(&held), held);
    }

    /// A lock file reads back each source's instant, and each package's
    /// name, version, architecture and SHA-256. It is written again as
    /// it was read.
    #[test]
    fn a_lock_file_reads_back_each_source_s_instant_and_each_package() {
        let lock = Lock::parse(&lock_text()).expect("the lock reads");

        let sources: Vec<(&str, &str, Option<&str>)> = lock
            .sources
            .iter()
            .map(|source| {
                (
                    source.uri.as_str(),
                    source.suite.as_str(),
                    source.snapshot.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            sources,
            [
                (
                    "http://deb.debian.org/debian",
                    "trixie",
                    Some("20261201T000000Z")
                ),
                ("https://apt.example.com/tools", "stable", None),
            ]
        );
        let packages: Vec<(&str, &str, &str, &str)> = lock
            .packages
            .iter()
            .map(|package| {
                (
                    package.name.as_str(),
                    package.version.as_str(),
                    package.arch.as_str(),
                    package.sha256.as_str(),
                )
            })
            .collect();
        assert_eq!(
            packages,
            [
                ("curl", "8.14.1-2", "amd64", DIGEST),
                ("tzdata", "2025b-4+deb13u1", "all", DIGEST),
            ]
        );

        let written = toml::to_string(&lock).expect("a lock is written");
        assert_eq!(Lock::parse(&written).expect("it reads again"), lock);
    }

    /// A file that is no lock is refused by its name, with why, and one
    /// that is not there is said to be missing.
    #[test]
    fn a_file_that_is_no_lock_is_refused_by_name() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let path = dir.path().join("web.lock");
        let refused = |text: &str| {
            std::fs::write(&path, text).expect("write the file");
            let error = Lock::read(&path).expect_err("the file is no lock");
            assert!(matches!(error, LockError::NotALock { .. }), "{error}");
            let message = error.to_string();
            assert!(message.contains("web.lock"), "{message}");
            assert!(message.contains("is no lock"), "{message}");
            message
        };
        let good = lock_text();

        refused("packages: [curl]");
        // A plan file, and a lock with no version.
        refused("setup: (params, system) => []");
        refused("[[package]]\nname = \"curl\"");
        let later = refused(&good.replace("version = 1", "version = 2"));
        assert!(later.contains("version 2"), "{later}");
        let key = refused(&good.replace("suite = \"stable\"", "suite = \"stable\"\npin = 1"));
        assert!(key.contains("pin"), "{key}");
        let instant = refused(&good.replace("20261201T000000Z", "2026-12-01"));
        assert!(instant.contains("2026-12-01"), "{instant}");
        let digest = refused(&good.replacen(DIGEST, "abc", 1));
        assert!(
            digest.contains("curl") && digest.contains("sha256"),
            "{digest}"
        );
        for bad in [
            "latest",
            "a:1.0",
            ":1.0",
            "2147483648:1.0",
            "1.0-",
            "1:1.0-1:2",
        ] {
            let version = refused(&good.replace("8.14.1-2", bad));
            assert!(version.contains("curl"), "{version}");
        }
        let twice = refused(&format!(
            "{good}\n[[package]]\nname = \"curl\"\nversion = \"9\"\narch = \"amd64\"\nsha256 = \"{DIGEST}\"\n"
        ));
        assert!(twice.contains("curl (amd64) twice"), "{twice}");

        // A version dpkg takes, each with a part the plain form lacks.
        for good_version in ["1:2:3-4", "2.41-9+deb13u1", "1.0~rc1", "1.0-1-2"] {
            let text = good.replace("8.14.1-2", good_version);
            Lock::parse(&text).unwrap_or_else(|error| panic!("{good_version}: {error}"));
        }

        std::fs::remove_file(&path).expect("remove the file");
        let missing = Lock::read(&path).expect_err("the file is not there");
        assert!(matches!(missing, LockError::Missing { .. }), "{missing}");
        assert!(missing.to_string().contains("web.lock"), "{missing}");
    }

    fn leaf(resource: Resource, path: &str) -> PlanTree<Atom> {
        PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: Atom::of(resource, path.parse().expect("the test's path is one")),
        }
    }

    fn present(package: &str) -> Resource {
        Resource::Apt(AptResource::Present {
            package: package.into(),
        })
    }

    /// The atom of an item's package is told what the lock holds for it,
    /// and the lock's own atom holds every package no item names, under
    /// its own key and with no path. A package an item wants gone is
    /// left to that item.
    #[test]
    fn a_locked_plan_s_packages_are_told_their_versions_and_the_rest_are_the_lock_s_own_atom() {
        let lock = Lock::parse(&lock_text()).expect("the lock reads");
        let tree = PlanTree::branch(PlanMeta::default(), [leaf(present("curl"), "tools")]);

        let held = hold(tree, &lock, "amd64").expect("the lock holds the plan's package");

        let atoms = atoms(&held);
        let [curl, lock_s] = atoms[..] else {
            panic!("the item's atom, then the lock's: {atoms:?}");
        };
        assert_eq!(curl.key.to_string(), "apt:curl");
        assert_eq!(curl.paths.len(), 1);
        assert_eq!(
            curl.resource,
            Resource::Apt(AptResource::PresentAt(Held {
                package: "curl".into(),
                version: "8.14.1-2".into(),
                arch: "amd64".into(),
            }))
        );
        assert_eq!(lock_s.key.to_string(), "apt.lock:packages");
        assert!(lock_s.paths.is_empty());
        let Resource::Apt(AptResource::Held { packages }) = &lock_s.resource else {
            panic!("the lock's atom: {lock_s:?}");
        };
        let names: Vec<&str> = packages.iter().map(|held| held.package.as_str()).collect();
        assert_eq!(names, ["tzdata"]);

        // A package an item wants gone is not the lock's to hold.
        let gone = Resource::Apt(AptResource::Absent {
            package: "tzdata".into(),
            with: Vec::new(),
        });
        let tree = PlanTree::branch(PlanMeta::default(), [leaf(gone.clone(), "old")]);
        let held = hold(tree, &lock, "amd64").expect("nothing the plan wants is unheld");
        let [old, lock_s] = super::atoms(&held)[..] else {
            panic!("the item's atom, then the lock's");
        };
        assert_eq!(old.resource, gone);
        let Resource::Apt(AptResource::Held { packages }) = &lock_s.resource else {
            panic!("the lock's atom: {lock_s:?}");
        };
        let names: Vec<&str> = packages.iter().map(|held| held.package.as_str()).collect();
        assert_eq!(names, ["curl"]);
        // So the machine is held to nothing for it.
        let names: Vec<String> = held_in(&held)
            .into_iter()
            .map(|held| held.package)
            .collect();
        assert_eq!(names, ["curl"]);
    }

    /// A package the plan wants that the lock does not hold refuses the
    /// plan by the package's name, and so does one the lock holds for
    /// another architecture alone.
    #[test]
    fn a_package_the_plan_wants_that_the_lock_does_not_hold_is_refused_by_name() {
        let lock = Lock::parse(&lock_text()).expect("the lock reads");
        let tree = || {
            PlanTree::branch(
                PlanMeta::default(),
                [
                    leaf(present("curl"), "tools"),
                    leaf(present("git"), "tools"),
                ],
            )
        };

        let error = hold(tree(), &lock, "amd64").expect_err("git is not held");
        let LockError::NotHeld { packages } = &error else {
            panic!("{error}");
        };
        assert_eq!(packages, &["git"]);
        assert!(
            error.to_string().contains("Write the lock again"),
            "{error}"
        );

        let error = hold(tree(), &lock, "arm64").expect_err("curl is held for amd64 alone");
        let LockError::NotHeld { packages } = &error else {
            panic!("{error}");
        };
        assert_eq!(packages, &["curl", "git"]);
    }

    /// What a preview that writes a lock sends is a lock its own parse
    /// reads back: each source at the instant its entry names, and each
    /// package with its digest. A source its entry pins to no instant
    /// is named, and so is a package no index gives a digest for.
    #[test]
    fn a_written_lock_reads_back_and_a_source_that_can_be_pinned_to_no_instant_is_named() {
        let source = |uri: &str, suite: &str, snapshot: Option<&str>| Source {
            uri: uri.into(),
            suite: suite.into(),
            snapshot: snapshot.map(str::to_owned),
        };
        let sources = [
            source(
                "http://deb.debian.org/debian",
                "trixie",
                Some("20261201T000000Z"),
            ),
            source("https://apt.example.com/tools", "stable", None),
        ];
        let at = |package: &str, version: &str, arch: &str| At {
            package: package.into(),
            version: version.into(),
            arch: arch.into(),
        };
        let pinned = |at: At| Pinned {
            at,
            sha256: DIGEST.into(),
        };
        let would = pin::WouldHold {
            packages: vec![
                pinned(at("curl", "8.14.1-2", "amd64")),
                pinned(at("tzdata", "2025b-4+deb13u1", "all")),
            ],
            in_no_index: vec![at("by-hand", "0.1", "amd64")],
        };

        let sent = written(&sources, &would).expect("it makes a lock");

        assert_eq!(
            Lock::parse(&sent.lock).expect("the lock's own parse reads it back"),
            Lock::parse(&lock_text()).expect("a lock")
        );
        assert_eq!(sent.no_instant, ["https://apt.example.com/tools stable"]);
        assert_eq!(sent.in_no_index, ["by-hand (amd64) at 0.1"]);

        // A name the lock's reading refuses is said as the lock is
        // made, and never written.
        let bad = pin::WouldHold {
            packages: vec![pinned(at("Not A Name", "1.0", "all"))],
            in_no_index: Vec::new(),
        };
        let refused = written(&sources, &bad).expect_err("no lock");
        assert!(matches!(refused, LockError::NotWritable(_)), "{refused}");
    }
}
