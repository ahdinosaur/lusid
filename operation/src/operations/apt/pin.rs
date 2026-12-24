//! What a machine's lock would hold: every package the machine would
//! have, once each installed package is brought to what its sources
//! hold and what a plan names is added, with the SHA-256 of each
//! package's file. `docs/reference/lock.md` has the lock, and what
//! writes one.
//!
//! Nothing here installs or downloads a package. The fetch reads apt's
//! lists again ([`fetch`]). apt is then asked what it would install, by
//! a simulation, and each version and digest is read from the lists, by
//! `apt-cache show`.
//!
//! Read with apt 3.0.4 of Debian 13: `apt-get -s dist-upgrade <name>`
//! says what an upgrade of every installed package would unpack, and
//! adds each named package to it. `apt-cache show <name>:<arch>=<version>`
//! writes that version's paragraph of the archive's index, with its
//! `SHA256`, and for a version only dpkg's own status holds a paragraph
//! with none. A package the upgrade would remove is kept at the version
//! it is installed at: lusid removes none for a lock.

use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

use lusid_cmd::{Command, CommandError};

use super::locked::{NO_EXPIRY_CHECK, Unpacked, unpacks, word};
use super::simulation;

/// A package at a version: one dpkg holds as installed, or one a lock
/// would hold.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct At {
    /// The package's name, with no architecture.
    pub package: String,
    /// The version.
    pub version: String,
    /// The architecture, as `amd64` or `all`.
    pub arch: String,
}

impl At {
    /// The word that names it to apt.
    fn word(&self) -> String {
        word(&self.package, &self.version, &self.arch)
    }
}

/// A package a lock would hold: its version, and the SHA-256 of its
/// file as the archive's index gives it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pinned {
    /// The package at its version.
    pub at: At,
    /// The SHA-256 of the package's file, as the index writes it.
    pub sha256: String,
}

/// What a machine's lock would hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WouldHold {
    /// Each package with a file in an archive's index, in order of name
    /// and architecture.
    pub packages: Vec<Pinned>,
    /// Each package the machine would have that no index gives a
    /// SHA-256 for, as one installed by hand from a file: no lock can
    /// hold it.
    pub in_no_index: Vec<At>,
}

/// Why what a lock would hold could not be read.
#[derive(Debug, Error)]
pub enum PinError {
    /// The simulation or `apt-cache` could not be run, or failed: a
    /// package the plan names that apt knows none of ends the
    /// simulation so.
    #[error(transparent)]
    Command(#[from] CommandError),

    /// A line of the simulation opens as a step and reads as none.
    #[error("apt's simulation wrote a step that could not be read: {line:?}")]
    Unread { line: String },

    /// Two indexes give one package at one version two digests, so
    /// which file apt would fetch is not known.
    #[error(
        "{package} at {version} has two SHA-256s in apt's lists, {one} and {other}: two sources \
         hold different files under one version, so no lock can hold it"
    )]
    TwoDigests {
        package: String,
        version: String,
        one: String,
        other: String,
    },
}

/// What has apt keep no cache of the lists it read, which it writes
/// under `/var/cache/apt` where its user may write there. So a reading,
/// for a lock or for an upgrade's candidates, leaves nothing on the
/// machine but apt's own lists.
pub(super) const KEEPS_NO_CACHE: [&str; 4] = [
    "-o",
    "Dir::Cache::pkgcache=",
    "-o",
    "Dir::Cache::srcpkgcache=",
];

/// The command that reads apt's lists again, before `sudo`. The check
/// of an index's age is off where a source is read at an instant, whose
/// index is as old as the instant.
pub fn fetch(at_an_instant: bool) -> Command {
    let mut command = Command::new("apt-get");
    command.env("DEBIAN_FRONTEND", "noninteractive");
    command.args(KEEPS_NO_CACHE);
    if at_an_instant {
        command.args(NO_EXPIRY_CHECK);
    }
    command.arg("update");
    command
}

/// What the machine would have once apt had done `steps`, each a
/// package a simulation would unpack, over `installed`: by name and
/// architecture.
///
/// A step that replaces a package takes the place of what is installed
/// under its name, where the architecture is the same, or where either
/// is `all`: a package may move between `all` and the machine's own.
fn after(installed: &[At], steps: &[Unpacked]) -> Vec<At> {
    let mut held: BTreeMap<(String, String), String> = BTreeMap::new();
    for At {
        package,
        version,
        arch,
    } in installed
    {
        held.insert((package.clone(), arch.clone()), version.clone());
    }
    for step in steps {
        if step.replaces {
            held.retain(|(package, arch), _| {
                let moved = arch == "all" || step.arch == "all";
                package != &step.package || !(arch == &step.arch || moved)
            });
        }
        let key = (step.package.clone(), step.arch.clone());
        held.insert(key, step.version.clone());
    }
    let at = |((package, arch), version)| At {
        package,
        version,
        arch,
    };
    held.into_iter().map(at).collect()
}

/// The records of `shown`, what `apt-cache show` printed: one for each
/// version it shows, a blank line between them.
pub(super) fn records(shown: &str) -> impl Iterator<Item = &str> {
    shown.split("\n\n")
}

/// What `record`, one record of `apt-cache show`, holds under the field
/// `name`, written with its colon as `Version:`. `None` where the
/// record has no such field.
pub(super) fn field<'record>(record: &'record str, name: &str) -> Option<&'record str> {
    let mut values = record.lines().filter_map(|line| line.strip_prefix(name));
    values.next().map(str::trim)
}

/// Each package of `shown`, what `apt-cache show` printed, that its
/// paragraph gives a SHA-256 for, with that digest. A paragraph with
/// none, as dpkg's own status has for an installed package, gives
/// nothing. `Err` holds a package two paragraphs give two digests for.
fn digests(shown: &str) -> Result<BTreeMap<At, String>, PinError> {
    let mut read: BTreeMap<At, String> = BTreeMap::new();
    for paragraph in records(shown) {
        let field = |name: &str| field(paragraph, name).map(str::to_owned);
        let fields = (
            field("Package:"),
            field("Version:"),
            field("Architecture:"),
            field("SHA256:"),
        );
        let (Some(package), Some(version), Some(arch), Some(sha256)) = fields else {
            continue;
        };
        let at = At {
            package,
            version,
            arch,
        };
        match read.get(&at) {
            Some(one) if *one != sha256 => {
                return Err(PinError::TwoDigests {
                    package: at.package,
                    version: at.version,
                    one: one.clone(),
                    other: sha256,
                });
            }
            _ => {
                read.insert(at, sha256);
            }
        }
    }
    Ok(read)
}

/// Sort `packages`, what the machine would have, into those `digests`
/// gives a SHA-256 for and those it gives none.
fn held(packages: Vec<At>, digests: &BTreeMap<At, String>) -> WouldHold {
    let mut would = WouldHold::default();
    for at in packages {
        match digests.get(&at) {
            Some(sha256) => would.packages.push(Pinned {
                at,
                sha256: sha256.clone(),
            }),
            None => would.in_no_index.push(at),
        }
    }
    would
}

/// How many packages one `apt-cache show` is asked of, so that no
/// command line outgrows what the kernel takes.
pub const SHOWN_AT_ONCE: usize = 500;

/// What the machine's lock would hold, read from apt's lists as they
/// stand: every package of `installed`, what dpkg holds, at the version
/// an upgrade would bring it to, and every package the install of
/// `wanted`, the packages a plan names, would add. It changes nothing.
///
/// A package of `wanted` that apt knows none of fails the simulation,
/// by apt's own words.
pub async fn would_hold(wanted: &[String], installed: &[At]) -> Result<WouldHold, PinError> {
    let wanted: BTreeSet<&String> = wanted.iter().collect();
    let said = simulation().arg("dist-upgrade").args(wanted).run().await?;
    let said = String::from_utf8_lossy(&said);
    let steps = unpacks(&said).map_err(|line| PinError::Unread { line })?;
    let packages = after(installed, &steps);

    let mut read = BTreeMap::new();
    for some in packages.chunks(SHOWN_AT_ONCE) {
        // apt knows each of these by name, from dpkg's status or from
        // the simulation, and for a version the lists do not hold it
        // prints nothing and exits well (apt 3.0.4). So an `apt-cache`
        // that fails could not read, and no lock is made of what it
        // left out.
        let shown = Command::new("apt-cache")
            .args(KEEPS_NO_CACHE)
            .arg("show")
            .args(some.iter().map(At::word))
            .run()
            .await?;
        read.extend(digests(&String::from_utf8_lossy(&shown))?);
    }
    Ok(held(packages, &read))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(package: &str, version: &str, arch: &str) -> At {
        At {
            package: package.to_owned(),
            version: version.to_owned(),
            arch: arch.to_owned(),
        }
    }

    /// What `apt-get -s dist-upgrade app` of apt 3.0.4 writes, for a
    /// machine that holds `curl` and `tzdata`.
    const UPGRADE: &str = "\
Reading package lists...
Building dependency tree...
Calculating upgrade...
The following NEW packages will be installed:
  app lib-a
The following packages will be upgraded:
  curl
Inst lib-a (1:0.5 localhost [all])
Inst app (1.0 localhost [amd64])
Inst curl [8.14.1-1] (8.14.1-2 Debian:13.1/stable [amd64])
Conf lib-a (1:0.5 localhost [all])
Conf app (1.0 localhost [amd64])
Conf curl (8.14.1-2 Debian:13.1/stable [amd64])
";

    /// What `apt-cache show` writes for those four: a paragraph of an
    /// index for each, and for `tzdata` the one dpkg's status holds,
    /// which has no file and no digest.
    const SHOWN: &str = "\
Package: app
Version: 1.0
Architecture: amd64
Filename: pool/app_1.0_amd64.deb
SHA256: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
Description: an app

Package: curl
Version: 8.14.1-2
Architecture: amd64
SHA256: bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
MD5sum: 0123

Package: lib-a
Version: 1:0.5
Architecture: all
SHA256: cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc

Package: tzdata
Status: install ok installed
Version: 2025b-4
Architecture: all
";

    #[test]
    fn the_reading_of_apt_s_answer_and_of_an_index_gives_each_package_s_name_version_architecture_and_sha256()
     {
        let installed = [
            at("curl", "8.14.1-1", "amd64"),
            at("tzdata", "2025b-4", "all"),
        ];
        let steps = unpacks(UPGRADE).expect("each step reads");
        let packages = after(&installed, &steps);
        assert_eq!(
            packages,
            [
                at("app", "1.0", "amd64"),
                at("curl", "8.14.1-2", "amd64"),
                at("lib-a", "1:0.5", "all"),
                at("tzdata", "2025b-4", "all"),
            ],
            "an installed package is at what the upgrade brings it to, and a new one is added"
        );

        let would = held(
            packages,
            &digests(SHOWN).expect("no package has two digests"),
        );
        let pinned = |package: &str, version: &str, arch: &str, digit: &str| Pinned {
            at: at(package, version, arch),
            sha256: digit.repeat(64),
        };
        assert_eq!(
            would.packages,
            [
                pinned("app", "1.0", "amd64", "a"),
                pinned("curl", "8.14.1-2", "amd64", "b"),
                pinned("lib-a", "1:0.5", "all", "c"),
            ]
        );
        assert_eq!(
            would.in_no_index,
            [at("tzdata", "2025b-4", "all")],
            "a package only dpkg's status holds has no digest, and is named"
        );
    }

    #[test]
    fn a_package_that_moves_between_all_and_the_machine_s_architecture_is_held_once() {
        let installed = [at("tool", "1.0", "all"), at("libc6", "2.41-1", "i386")];
        let steps = unpacks(
            "Inst tool [1.0] (2.0 localhost [amd64])\nInst libc6 [2.41-1] (2.41-2 localhost [amd64])\n",
        )
        .expect("each step reads");
        assert_eq!(
            after(&installed, &steps),
            [
                at("libc6", "2.41-2", "amd64"),
                at("libc6", "2.41-1", "i386"),
                at("tool", "2.0", "amd64"),
            ],
            "a package of another architecture is one of its own, and stays"
        );
    }

    #[test]
    fn a_package_two_indexes_give_two_digests_for_is_refused_by_its_name() {
        let paragraph = |digit: &str| {
            format!(
                "Package: app\nVersion: 1.0\nArchitecture: all\nSHA256: {}\n",
                digit.repeat(64)
            )
        };
        let same = format!("{}\n{}", paragraph("a"), paragraph("a"));
        assert_eq!(digests(&same).expect("one digest").len(), 1);
        let differ = format!("{}\n{}", paragraph("a"), paragraph("b"));
        let refused = digests(&differ).expect_err("two digests");
        assert!(
            refused
                .to_string()
                .starts_with("app at 1.0 has two SHA-256s"),
            "{refused}"
        );
    }

    #[test]
    fn the_fetch_of_a_source_at_an_instant_has_its_expiry_check_off_and_no_other_does() {
        assert_eq!(
            fetch(true).to_string(),
            "apt-get -o 'Dir::Cache::pkgcache=' -o 'Dir::Cache::srcpkgcache=' -o \
             'Acquire::Check-Valid-Until=false' update"
        );
        assert_eq!(
            fetch(false).to_string(),
            "apt-get -o 'Dir::Cache::pkgcache=' -o 'Dir::Cache::srcpkgcache=' update"
        );
    }
}
