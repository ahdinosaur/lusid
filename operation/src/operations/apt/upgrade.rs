//! An upgrade of every package apt holds, held to the versions that
//! were approved. `docs/reference/resources.md`, `@resource/apt-upgrade`,
//! has what a plan's author is promised.
//!
//! The command is `apt-get upgrade --with-new-pkgs`, never
//! `dist-upgrade`. Read in `apt-get(8)` of apt 3.0.4: under `upgrade`
//! "under no circumstances are currently installed packages removed",
//! and a new version that "cannot be upgraded without changing the
//! install status of another package will be left at" its current
//! version. `--with-new-pkgs` lets it add a package a new version
//! depends on, and "will never remove packages, only allow adding new
//! ones".
//!
//! Told to take what is unused, apt removes in an `upgrade` all the
//! same: over a scratch root, apt 3.0.4 removed an unused package under
//! `--auto-remove`, and under `-o APT::Get::AutomaticRemove=true`. The
//! same setting in a configuration file did not. So every upgrade,
//! simulated or run, is told [`REMOVES_NO_MORE`], as a removal is, and
//! a simulation that names a removal is refused by its reader.
//!
//! It refreshes nothing: no `apt-get update` runs for it, so it reads
//! the lists apt has.
//!
//! A package apt keeps back has no line in a simulation: apt 3.0.4
//! names it only in its prose, under "The following packages have been
//! kept back:". A simulated `dist-upgrade` gives a line to some of them
//! and not to all: it keeps a package back too where it rates what the
//! upgrade would remove above it, and where someone holds the package.
//! So the packages an upgrade leaves are read off each installed
//! package's candidate, the version apt would install, which `apt-cache
//! show --no-all-versions` gives as a record of the archive's index
//! ([`candidates`], [`read_candidates`]).

use std::{collections::BTreeMap, fmt::Display};

use serde::{Deserialize, Serialize};

use lusid_cmd::Command;

use super::{
    AptApplyError, REMOVES_NO_MORE, Simulated,
    locked::unpacks,
    pin::{KEEPS_NO_CACHE, field, records},
    simulation,
};

/// One package that waits for an upgrade: what a change names, and what
/// an operation is held to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// The package, named as dpkg's version list names it, with its
    /// architecture: `curl:amd64`.
    pub package: String,
    /// The version that is installed, as the version list holds it, and
    /// `None` for a package the upgrade adds.
    pub from: Option<String>,
    /// The version the upgrade installs.
    pub to: String,
}

/// As a reader of a run's version lists words a package that moved:
/// `curl:amd64 8.14.1-1 -> 8.14.1-2`, and `libnew:amd64 added at 1.0`.
impl Display for Waiting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Waiting { package, from, to } = self;
        match from {
            Some(from) => write!(f, "{package} {from} -> {to}"),
            None => write!(f, "{package} added at {to}"),
        }
    }
}

/// What follows `apt-get` in every upgrade, simulated or run.
const UPGRADE: [&str; 2] = ["upgrade", "--with-new-pkgs"];

/// What has dpkg ask nothing about a configuration file someone changed,
/// and keep the changed one. Read in `dpkg(1)` of dpkg 1.22.22:
/// `--force-confdef` chooses "the default action without prompting", and
/// where there is none `--force-confold` decides, which is to "keep the
/// old version". The package's version then lies beside the file, as
/// `<file>.dpkg-dist`.
const KEEPS_CHANGED_CONFIGURATION: [&str; 4] = [
    "-o",
    "Dpkg::Options::=--force-confdef",
    "-o",
    "Dpkg::Options::=--force-confold",
];

/// The `apt-get` that only says what an upgrade would do, and writes
/// nothing ([`simulation`]).
pub fn simulated() -> Command {
    let mut command = simulation();
    command.args(REMOVES_NO_MORE).args(UPGRADE);
    command
}

/// The `apt-cache` that prints the candidate of each of `packages`,
/// each named as dpkg's version list names one: the record of the
/// version apt would install, as the archive's index or dpkg's status
/// holds it. It reads apt's lists, fetches nothing and keeps no cache.
///
/// Read in `apt-cache(8)` of apt 3.0.4, under `--all-versions`: "If
/// --no-all-versions is specified, only the candidate version will be
/// displayed (the one which would be selected for installation)". Run
/// over a scratch root, it printed the record of the pinned version for
/// a package with a pin, and took a name with `:all` as dpkg writes it.
pub fn candidates(packages: &[String]) -> Command {
    let mut command = Command::new("apt-cache");
    command.args(KEEPS_NO_CACHE);
    command.args(["show", "--no-all-versions"]).args(packages);
    command
}

/// Each package of `shown`, what [`candidates`] printed, with its
/// candidate's version: the package named with its architecture, as
/// dpkg's version list names one. `Err` holds the first line of a
/// record that names no package, no version or no architecture.
pub fn read_candidates(shown: &str) -> Result<Vec<(String, String)>, String> {
    let mut read = Vec::new();
    for record in records(shown).filter(|record| !record.trim().is_empty()) {
        let field = |name: &str| field(record, name);
        let fields = (field("Package:"), field("Version:"), field("Architecture:"));
        let (Some(package), Some(version), Some(arch)) = fields else {
            return Err(record.trim().lines().next().unwrap_or_default().to_owned());
        };
        read.push((format!("{package}:{arch}"), version.to_owned()));
    }
    Ok(read)
}

/// The `apt-get` that upgrades, before `sudo`. It answers no prompt:
/// `DEBIAN_FRONTEND=noninteractive` keeps debconf from asking
/// (`debconf(7)`), `-y` answers apt's own question, and dpkg is told
/// [`KEEPS_CHANGED_CONFIGURATION`].
pub(super) fn command() -> Command {
    let mut command = Command::new("apt-get");
    command.env("DEBIAN_FRONTEND", "noninteractive");
    command
        .arg("-y")
        .args(REMOVES_NO_MORE)
        .args(KEEPS_CHANGED_CONFIGURATION)
        .args(UPGRADE);
    command
}

/// What a simulated upgrade says it would do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Steps {
    /// Each package it would unpack, named with its architecture as
    /// dpkg's version list names one, with the version it would unpack:
    /// an installed package at a newer version, and a package it adds.
    pub installs: Vec<(String, String)>,
    /// Each package it would remove. An upgrade removes none, so a
    /// reader refuses a simulation that names one.
    pub removes: Vec<String>,
}

impl Steps {
    /// Read `stdout`, what [`simulated`] printed. Each version is read
    /// off its `Inst` line, where it opens the parentheses, as a lock's
    /// reading has it (`unpacks`). The bracket ahead of them is not
    /// read: no page of apt's says what it holds. `Err` holds a line
    /// that opens as a step and reads as none.
    pub fn read(stdout: &str) -> Result<Self, String> {
        let installs = unpacks(stdout)?;
        let installs = installs.into_iter().map(|step| {
            let package = format!("{}:{}", step.package, step.arch);
            (package, step.version)
        });
        Ok(Self {
            installs: installs.collect(),
            removes: Simulated::read(stdout).removes,
        })
    }
}

/// What `now`, a simulation of an upgrade made just before it runs,
/// would do beyond `approved`, the packages its change named: a package
/// at another version than the one approved, a package the change did
/// not name, and a package removed. `None` where it does no more.
///
/// An upgrade that would do less is as approved: each version it
/// installs is one the change named.
pub(super) fn does_more(approved: &[Waiting], now: &Steps) -> Option<AptApplyError> {
    let approved: BTreeMap<&str, &str> = approved
        .iter()
        .map(|waiting| (waiting.package.as_str(), waiting.to.as_str()))
        .collect();
    let mut moved = Vec::new();
    let mut added = Vec::new();
    for (package, version) in &now.installs {
        match approved.get(package.as_str()) {
            Some(to) if to == version => {}
            Some(to) => moved.push(format!("{package} at {version}, where {to} was approved")),
            None => added.push(format!("{package} at {version}")),
        }
    }
    let removes = now.removes.clone();
    (!moved.is_empty() || !added.is_empty() || !removes.is_empty()).then_some(
        AptApplyError::UpgradeDoesMore {
            moved,
            added,
            removes,
        },
    )
}

pub(super) fn format_does_more(moved: &[String], added: &[String], removes: &[String]) -> String {
    let mut more = Vec::new();
    if !moved.is_empty() {
        more.push(format!("install {}", moved.join(", ")));
    }
    if !added.is_empty() {
        more.push(format!(
            "install {}, which the upgrade's change did not name",
            added.join(", ")
        ));
    }
    if !removes.is_empty() {
        more.push(format!("remove {}", removes.join(", ")));
    }
    format!(
        "apt would now {}, so nothing was upgraded: apt's lists or the machine's packages have \
         changed since the upgrade was read. Preview again",
        more.join(", and ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `apt-get -s --no-auto-remove --no-purge upgrade
    /// --with-new-pkgs` printed, with apt 3.0.4 of Debian 13, run as a
    /// user over a scratch archive and a scratch root that holds `app`,
    /// `lib-a`, `lib-shared` and `other` at 1.0. The archive holds 2.0 of
    /// the first three: `app` 2.0 depends on a new package, `lib-new`,
    /// and `lib-shared` 2.0 conflicts with `other`, so apt keeps it
    /// back.
    const UPGRADE_WITH_A_NEW_PACKAGE_AND_ONE_KEPT_BACK: &str = "\
NOTE: This is only a simulation!
      apt-get needs root privileges for real execution.
      Keep also in mind that locking is deactivated,
      so don't depend on the relevance to the real current situation!
Reading package lists...
Building dependency tree...
Reading state information...
Calculating upgrade...
The following NEW packages will be installed:
  lib-new
The following packages have been kept back:
  lib-shared
The following packages will be upgraded:
  app lib-a
2 upgraded, 1 newly installed, 0 to remove and 1 not upgraded.
Inst lib-a [1.0] (2.0 localhost [all])
Inst lib-new (1.0 localhost [all])
Inst app [1.0] (2.0 localhost [all])
Conf lib-a (2.0 localhost [all])
Conf lib-new (1.0 localhost [all])
Conf app (2.0 localhost [all])
";

    /// What the same command printed there with nothing waiting.
    const NOTHING_WAITS: &str = "\
Reading package lists...
Building dependency tree...
Reading state information...
Calculating upgrade...
0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
";

    fn step(package: &str, version: &str) -> (String, String) {
        (package.to_owned(), version.to_owned())
    }

    fn waiting(package: &str, from: Option<&str>, to: &str) -> Waiting {
        Waiting {
            package: package.to_owned(),
            from: from.map(str::to_owned),
            to: to.to_owned(),
        }
    }

    /// The reading names each package the upgrade would unpack with its
    /// architecture and its new version, a package it adds among them,
    /// and none it keeps back. Where nothing waits it names none.
    #[test]
    fn the_reading_of_a_simulated_upgrade_gives_each_package_it_would_unpack_with_its_new_version_and_none_it_keeps_back()
     {
        let steps = Steps::read(UPGRADE_WITH_A_NEW_PACKAGE_AND_ONE_KEPT_BACK).expect("it reads");
        assert_eq!(
            steps.installs,
            [
                step("lib-a:all", "2.0"),
                step("lib-new:all", "1.0"),
                step("app:all", "2.0"),
            ]
        );
        assert!(steps.removes.is_empty());

        assert_eq!(
            Steps::read(NOTHING_WAITS).expect("it reads"),
            Steps::default()
        );

        // A package of an architecture that is not the machine's own is
        // named with it, as dpkg's version list names it.
        let foreign = "Inst libc6:i386 [2.41-12] (2.41-12+deb13u1 Debian:13.1/stable [i386])\n";
        assert_eq!(
            Steps::read(foreign).expect("it reads").installs,
            [step("libc6:i386", "2.41-12+deb13u1")]
        );

        // A removal is read too, so that a reader can refuse it.
        let removes = "Remv lib-a [1.0]\nInst lib-shared [1.0] (2.0 localhost [all])\n";
        assert_eq!(Steps::read(removes).expect("it reads").removes, ["lib-a"]);

        // A line that opens as a step and reads as none is the error.
        assert_eq!(
            Steps::read("Inst lib-a\n"),
            Err("Inst lib-a".to_owned()),
            "a step with no version is refused"
        );
    }

    /// The reading of the candidates names each package with its
    /// architecture, as dpkg's version list names one, and the version
    /// apt would install. Nothing printed is no candidate. A record
    /// that names no version is the error, by its first line.
    #[test]
    fn the_reading_of_the_candidates_gives_each_package_with_its_architecture_and_the_version_apt_would_install()
     {
        // Two records as apt writes them, a blank line between: the
        // fields are read by name, wherever a record holds them.
        let shown = "Package: lib-a\nVersion: 1.0\nArchitecture: all\nSize: 752\n\n\
                     Package: lib-shared\nVersion: 2.0\nArchitecture: all\nConflicts: lib-a\n\n";
        assert_eq!(
            read_candidates(shown).expect("it reads"),
            [step("lib-a:all", "1.0"), step("lib-shared:all", "2.0")]
        );
        assert_eq!(read_candidates("").expect("it reads"), []);

        let foreign = "Package: libc6\nArchitecture: i386\nVersion: 2.41-12+deb13u1\n";
        assert_eq!(
            read_candidates(foreign).expect("it reads"),
            [step("libc6:i386", "2.41-12+deb13u1")]
        );

        assert_eq!(
            read_candidates("Package: lib-a\nArchitecture: all\n"),
            Err("Package: lib-a".to_owned()),
            "a record with no version is refused"
        );
    }

    /// The upgrade is `upgrade --with-new-pkgs`, never `dist-upgrade`.
    /// It is told to take no unused package and no configuration,
    /// whatever the machine's own apt configuration says, and its run
    /// answers no prompt and keeps a configuration file someone changed.
    /// The simulation writes nothing.
    #[test]
    fn an_upgrade_s_command_is_upgrade_with_new_packages_that_removes_none_answers_no_prompt_and_keeps_a_changed_configuration_file()
     {
        assert_eq!(
            simulated().to_string(),
            "apt-get -s -o 'Debug::NoLocking=true' -o 'Dir::Cache::pkgcache=' -o \
             'Dir::Cache::srcpkgcache=' -o 'Dir::Log::Planner=' --no-auto-remove --no-purge \
             upgrade --with-new-pkgs"
        );
        // The candidates are read with no cache kept.
        let packages = ["lib-a:all".to_owned(), "curl:amd64".to_owned()];
        assert_eq!(
            candidates(&packages).to_string(),
            "apt-cache -o 'Dir::Cache::pkgcache=' -o 'Dir::Cache::srcpkgcache=' show \
             --no-all-versions lib-a:all curl:amd64"
        );
        let command = command();
        assert_eq!(
            command.to_string(),
            "apt-get -y --no-auto-remove --no-purge -o 'Dpkg::Options::=--force-confdef' -o \
             'Dpkg::Options::=--force-confold' upgrade --with-new-pkgs"
        );
        assert_eq!(
            command.get_envs(),
            [(
                "DEBIAN_FRONTEND".to_owned(),
                Some("noninteractive".to_owned())
            )]
        );
    }

    /// An upgrade runs only where a simulation of it, made just before
    /// it, installs no version the change did not name: a newer version
    /// of a package it named, a package it did not name and a removal
    /// each run nothing. A package that waits no longer is no
    /// difference.
    #[test]
    fn an_upgrade_that_would_now_install_another_version_add_another_package_or_remove_one_runs_nothing()
     {
        let approved = [
            waiting("lib-a:all", Some("1.0"), "2.0"),
            waiting("lib-new:all", None, "1.0"),
        ];
        let now = |installs: &[(&str, &str)], removes: &[&str]| Steps {
            installs: installs
                .iter()
                .map(|(package, version)| step(package, version))
                .collect(),
            removes: removes
                .iter()
                .map(|package| (*package).to_owned())
                .collect(),
        };

        let as_approved = now(&[("lib-a:all", "2.0"), ("lib-new:all", "1.0")], &[]);
        assert!(does_more(&approved, &as_approved).is_none());
        // Someone upgraded `lib-a` since: what is left is as approved.
        assert!(does_more(&approved, &now(&[("lib-new:all", "1.0")], &[])).is_none());
        assert!(does_more(&approved, &Steps::default()).is_none());

        let said = |steps: Steps| {
            let error = does_more(&approved, &steps).expect("refused");
            error.to_string()
        };
        assert_eq!(
            said(now(&[("lib-a:all", "3.0"), ("lib-new:all", "1.0")], &[])),
            "apt would now install lib-a:all at 3.0, where 2.0 was approved, so nothing was \
             upgraded: apt's lists or the machine's packages have changed since the upgrade \
             was read. Preview again"
        );
        let added = said(now(&[("lib-a:all", "2.0"), ("other:all", "2.0")], &[]));
        assert!(
            added.starts_with(
                "apt would now install other:all at 2.0, which the upgrade's change did not \
                 name, so nothing was upgraded"
            ),
            "{added}"
        );
        // A package of another architecture is another package.
        let foreign = said(now(&[("lib-a:i386", "2.0")], &[]));
        assert!(
            foreign.starts_with("apt would now install lib-a:i386 at 2.0, which"),
            "{foreign}"
        );
        let removes = said(now(&[("lib-a:all", "2.0")], &["other"]));
        assert!(
            removes.starts_with("apt would now remove other, so nothing was upgraded"),
            "{removes}"
        );
    }
}
