//! An upgrade of every package Homebrew holds, held to the versions that
//! were approved. `docs/reference/resources.md`, `@resource/brew-upgrade`,
//! has what a plan's author is promised.
//!
//! What waits is what `brew outdated --json=v2` names ([`outdated`]),
//! read at Homebrew 7.0.11 (`c6069d2`) in `Library/Homebrew/cmd/outdated.rb`
//! and run on a Mac, macOS 26.6.2 on arm64:
//!
//! - It prints one object of two lists, `formulae` and `casks`, each
//!   entry with `name`, `installed_versions`, `current_version`, `pinned`
//!   and `pinned_version` (`json_info`). A formula's `name` is its full
//!   name, with its tap where that is not Homebrew's own, and a cask's is
//!   its token.
//! - A formula is named where Homebrew counts none of its installed
//!   versions as current: none is the version its package data holds
//!   or a newer one, or that one is there and not linked
//!   (`Formula#outdated_kegs` in `formula.rb`).
//! - A pinned formula that is behind is named, with `pinned` set, and
//!   `brew upgrade` leaves it (`upgrade`, in the manual: "Upgrade
//!   outdated, unpinned packages").
//! - A cask whose version is `latest` is never named: Homebrew tells one
//!   that is behind only by downloading it, under `--greedy`
//!   (`Cask#outdated_version` in `cask/cask.rb`).
//! - A cask that updates itself (`auto_updates true`) is named where the
//!   version in its application is older than the version Homebrew
//!   holds, and not where Homebrew's record alone is behind. A Homebrew
//!   told `HOMEBREW_NO_UPGRADE_AUTO_UPDATES_CASKS` names none.
//! - The order of two versions is Homebrew's, which holds a scheme
//!   beside each (`Formula#outdated_kegs` in `formula.rb`), so the
//!   version that waits may read as the older one: the Mac named
//!   `openssl@3` at 3.6.4 with 3.5.10 waiting. Lusid compares no two
//!   versions of Homebrew's.
//!
//! It refreshes nothing: under [`QUIET`](super::QUIET), and with no
//! `HOMEBREW_FORCE_API_AUTO_UPDATE`, which the builder of every `brew`
//! takes out, Homebrew neither updates itself nor fetches its package
//! data again, where its cache holds that data (`fetch_api_files!` and
//! `skip_download?` in `api.rb`). Where the cache holds none, Homebrew
//! downloads it.
//!
//! Homebrew installs no named version, so an upgrade is held to its
//! versions by a second reading, made just before its commands
//! ([`does_more`]).
//!
//! Note(cc): no reading gives, as data, a formula that a new version
//! depends on and Homebrew does not hold yet. `brew upgrade` installs
//! one, and no change names it: the run's two version lists do. Trigger:
//! a reading of Homebrew's that names what an upgrade would install.
//!
//! Note(cc): `brew outdated` names packages that `brew upgrade` does
//! not then take to the version named, and lusid reads each as waiting.
//! None was on the Mac, so each is read in the source alone, and the
//! list may not be whole:
//!
//! - A cask Homebrew has disabled is skipped with a warning, and `brew`
//!   exits 0 (`outdated_casks` in `cask/upgrade.rb`). Its item then
//!   reads as a change on every run.
//! - A cask whose installer is manual fails the command, by Homebrew's
//!   own words (`upgrade_casks!` there), and so does one whose new
//!   version asks for another macOS or architecture than the Mac's.
//! - A formula Homebrew has disabled fails the command too
//!   (`formula_installer.rb`).
//! - A formula installed by an alias that has come to name another
//!   formula may be upgraded to that other one, where the reading gives
//!   the version of the one installed (`latest_formula` in
//!   `formula.rb`).
//!
//! Trigger to read them, from `brew info --json=v2 --installed`, which
//! holds a package's `disabled` and a cask's artifacts: the first report
//! of one.

use std::collections::BTreeMap;

use lusid_cmd::Command;
use serde::Deserialize;
use thiserror::Error;

use super::{BrewApplyError, brew, kind, kind_flag, names};
use crate::Waiting;

/// The variables that have Homebrew name more casks as waiting, and
/// download each one whose version is `latest` to tell
/// (`HOMEBREW_UPGRADE_GREEDY` and `HOMEBREW_UPGRADE_GREEDY_CASKS`, in the
/// manual's "Environment"). Lusid takes both out of what it gives
/// `brew outdated` and `brew upgrade`, so that a probe downloads no
/// cask, whatever shell started the run, and the upgrade is of what the
/// probe named. A line of a `brew.env` file is Homebrew's own to read,
/// and still counts (`export_homebrew_env_file` in `bin/brew`).
const GREEDY: [&str; 2] = ["HOMEBREW_UPGRADE_GREEDY", "HOMEBREW_UPGRADE_GREEDY_CASKS"];

/// A `brew` with `words` as its arguments, as [`brew`] builds one, with
/// [`GREEDY`] taken out of its environment: the reading and each
/// upgrade.
fn not_greedy<const N: usize>(words: [&str; N]) -> Command {
    let mut command = brew(words);
    for name in GREEDY {
        command.env_remove(name);
    }
    command
}

/// The `brew` that says what waits, as the worker's user. It installs
/// nothing and takes no flag that widens what Homebrew names.
pub fn outdated() -> Command {
    not_greedy(["outdated", "--json=v2"])
}

/// The `brew` that upgrades `packages`, each by its own name with no
/// tap, which are formulae, or casks where `cask` is set. The names come
/// after `--`, as an install's do.
fn command(packages: &[&str], cask: bool) -> Command {
    let mut command = not_greedy(["upgrade", kind_flag(cask), "--"]);
    command.args(packages);
    command
}

/// The commands of an upgrade whose change named `approved`, where
/// `now` is a reading made just before it runs: one `brew upgrade` for
/// the formulae, then one for the casks, each naming the packages that
/// wait and are not pinned. An error, and so no command, where `now`
/// would have the upgrade do more than was approved ([`does_more`]).
///
/// A package is named by its own name, with no tap
/// ([`Outdated::own_name`]). Homebrew finds an installed formula of that
/// name by its directory (`Formulary.resolve` in `formulary.rb`), and
/// the reading names a cask by its token, which holds no tap. A full
/// name with a tap would have `brew upgrade` write the formula into the
/// person's trust store (`trust_fully_qualified_items!` in `trust.rb`),
/// and whom Homebrew trusts is the person's to say. Read at Homebrew
/// 7.0.11: the Mac held no tap.
///
/// A kind with no such package has no command, and nothing waiting has
/// none at all: a `brew upgrade` that names no package upgrades every
/// one.
pub(super) fn commands(
    approved: &[Waiting],
    now: &[Outdated],
) -> Result<Vec<Command>, BrewApplyError> {
    if let Some(more) = does_more(approved, now) {
        return Err(more);
    }
    let moves = now.iter().filter(|outdated| !outdated.pinned);
    let (casks, formulae): (Vec<&Outdated>, Vec<&Outdated>) =
        moves.partition(|outdated| outdated.cask);
    let of_a_kind = |packages: Vec<&Outdated>, cask: bool| {
        let names: Vec<&str> = packages.into_iter().map(Outdated::own_name).collect();
        (!names.is_empty()).then(|| command(&names, cask))
    };
    let commands = [of_a_kind(formulae, false), of_a_kind(casks, true)];
    Ok(commands.into_iter().flatten().collect())
}

/// Why what `brew outdated --json=v2` printed did not read.
#[derive(Error, Debug)]
pub enum OutdatedError {
    /// It is no JSON, or JSON of another shape.
    #[error("what `brew outdated --json=v2` printed is no list of formulae and casks: {0}")]
    List(#[from] serde_json::Error),

    /// An entry is no package at a version: it has no name, or no
    /// version that waits.
    #[error(
        "`brew outdated --json=v2` holds an entry that is no package with a version that waits: \
         the {kind} {name:?} with the version {current:?}"
    )]
    NotAPackage {
        kind: &'static str,
        name: String,
        current: String,
    },
}

/// What `brew outdated --json=v2` prints. Only the keys that name a
/// package, give the version that waits and say whether it is pinned
/// are read, and every other key is passed over.
#[derive(Debug, Deserialize)]
struct Printed {
    formulae: Vec<PrintedFormula>,
    casks: Vec<PrintedCask>,
}

/// A formula of the reading. Each says whether it is pinned: one that
/// does not is no entry lusid reads.
#[derive(Debug, Deserialize)]
struct PrintedFormula {
    name: String,
    current_version: String,
    pinned: bool,
}

/// A cask of the reading. `pinned` is false where the entry has none: a
/// Homebrew that pins no cask prints none for one.
#[derive(Debug, Deserialize)]
struct PrintedCask {
    name: String,
    current_version: String,
    #[serde(default)]
    pinned: bool,
}

/// One package Homebrew names as behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outdated {
    /// Whether it is a cask. A formula where not.
    pub cask: bool,

    /// Homebrew's name of it, as the reading gives it: a formula's full
    /// name, with its tap where that is not Homebrew's own, or a cask's
    /// token.
    pub name: String,

    /// The version that waits.
    pub current: String,

    /// Whether someone pinned it, so that `brew upgrade` leaves it.
    pub pinned: bool,
}

impl Outdated {
    /// The package's own name, with no tap: the name of its directory
    /// in Homebrew's Cellar or Caskroom, and what `brew upgrade` is
    /// told. So `hashicorp/tap/terraform` is `terraform`.
    pub fn own_name(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or(&self.name)
    }

    /// The package as Homebrew's version list names it: its kind, then
    /// its own name. So `hashicorp/tap/terraform` is `formula/terraform`.
    pub fn listed_as(&self) -> String {
        names(self.cask, self.own_name())
    }
}

/// Each package of `stdout`, what [`outdated`] printed: the formulae,
/// then the casks, each in the order printed.
pub fn read_outdated(stdout: &[u8]) -> Result<Vec<Outdated>, OutdatedError> {
    let printed: Printed = serde_json::from_slice(stdout)?;
    let formulae = printed.formulae.into_iter().map(|formula| Outdated {
        cask: false,
        name: formula.name,
        current: formula.current_version,
        pinned: formula.pinned,
    });
    let casks = printed.casks.into_iter().map(|cask| Outdated {
        cask: true,
        name: cask.name,
        current: cask.current_version,
        pinned: cask.pinned,
    });
    let read = formulae.chain(casks).map(|outdated| {
        match outdated.name.is_empty() || outdated.current.is_empty() {
            true => Err(OutdatedError::NotAPackage {
                kind: kind(outdated.cask),
                name: outdated.name,
                current: outdated.current,
            }),
            false => Ok(outdated),
        }
    });
    read.collect()
}

/// What `now`, a reading made just before an upgrade runs, would have
/// it do beyond `approved`, the packages its change named: a package at
/// another version than the one approved, and a package the change did
/// not name. `None` where it does no more.
///
/// A package the change did not name refuses the upgrade though `brew`
/// is told names: `brew upgrade` also upgrades what depends on a package
/// it upgrades and what such a package depends on, so it may move any
/// package that waits. A pinned package is one it leaves.
///
/// An upgrade that would do less is as approved: each version it
/// installs is one the change named.
fn does_more(approved: &[Waiting], now: &[Outdated]) -> Option<BrewApplyError> {
    let approved: BTreeMap<&str, &str> = approved
        .iter()
        .map(|waiting| (waiting.package.as_str(), waiting.to.as_str()))
        .collect();
    let mut moved = Vec::new();
    let mut added = Vec::new();
    for outdated in now.iter().filter(|outdated| !outdated.pinned) {
        let (package, version) = (outdated.listed_as(), &outdated.current);
        match approved.get(package.as_str()) {
            Some(to) if to == version => {}
            Some(to) => moved.push(format!("{package} to {version}, where {to} was approved")),
            None => added.push(format!("{package} to {version}")),
        }
    }
    (!moved.is_empty() || !added.is_empty())
        .then_some(BrewApplyError::UpgradeDoesMore { moved, added })
}

pub(super) fn format_does_more(moved: &[String], added: &[String]) -> String {
    let mut more = Vec::new();
    if !moved.is_empty() {
        more.push(format!("upgrade {}", moved.join(", ")));
    }
    if !added.is_empty() {
        more.push(format!(
            "upgrade {}, which the upgrade's change did not name",
            added.join(", ")
        ));
    }
    format!(
        "Homebrew would now {}, so nothing was upgraded: Homebrew's package data or the \
         machine's packages have changed since the upgrade was read. Preview again",
        more.join(", and ")
    )
}

/// Readings of `brew outdated --json=v2`, for the tests.
#[cfg(test)]
mod readings {
    /// A part of what Homebrew 7.0.11 printed on a Mac, macOS 26.6.2 on
    /// arm64, where 24 formulae and one cask waited: four of the
    /// formulae and the cask, as they were printed. `xz` is there at two
    /// versions, and `openssl@3` waits for a version that reads as
    /// older.
    pub const FROM_A_MAC: &str = r#"{
  "formulae": [
    {
      "name": "brotli",
      "installed_versions": [
        "1.2.0"
      ],
      "current_version": "1.2.1",
      "pinned": false,
      "pinned_version": null
    },
    {
      "name": "ca-certificates",
      "installed_versions": [
        "2026-08-13",
        "2026-10-20"
      ],
      "current_version": "2026-12-03",
      "pinned": false,
      "pinned_version": null
    },
    {
      "name": "openssl@3",
      "installed_versions": [
        "3.6.4"
      ],
      "current_version": "3.5.10",
      "pinned": false,
      "pinned_version": null
    },
    {
      "name": "xz",
      "installed_versions": [
        "5.8.3",
        "5.8.4"
      ],
      "current_version": "5.8.5",
      "pinned": false,
      "pinned_version": null
    }
  ],
  "casks": [
    {
      "name": "rustdesk",
      "installed_versions": [
        "1.4.9"
      ],
      "current_version": "1.5.4",
      "pinned": false,
      "pinned_version": null
    }
  ]
}
"#;

    /// What the same Homebrew printed there for `brew outdated --json=v2
    /// bash`, a formula that is up to date: the form of a reading where
    /// nothing waits.
    pub const NOTHING_WAITS: &str = "{\n  \"formulae\": [],\n  \"casks\": []\n}\n";

    /// One formula that waits and one that is pinned, of a tap that is
    /// not Homebrew's own. Written from Homebrew's source, `json_info`
    /// in `Library/Homebrew/cmd/outdated.rb` at 7.0.11 (`c6069d2`): no
    /// formula was pinned on the Mac, and it held no tap.
    pub const A_PINNED_FORMULA: &str = r#"{
  "formulae": [
    {
      "name": "hashicorp/tap/terraform",
      "installed_versions": ["1.10.2"],
      "current_version": "1.10.3",
      "pinned": true,
      "pinned_version": "1.10.2"
    },
    {
      "name": "xz",
      "installed_versions": ["5.8.4"],
      "current_version": "5.8.5",
      "pinned": false,
      "pinned_version": null
    }
  ],
  "casks": []
}"#;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(package: &str, from: &str, to: &str) -> Waiting {
        Waiting {
            package: package.to_owned(),
            from: Some(from.to_owned()),
            to: to.to_owned(),
        }
    }

    fn waits(cask: bool, name: &str, current: &str, pinned: bool) -> Outdated {
        Outdated {
            cask,
            name: name.to_owned(),
            current: current.to_owned(),
            pinned,
        }
    }

    /// A reading a Mac printed gives each formula, then each cask, by
    /// Homebrew's own name, with the version that waits. Each is named
    /// in the version list with its kind.
    #[test]
    fn a_reading_a_mac_printed_gives_each_formula_and_each_cask_that_waits_with_the_version_to_come()
     {
        let read = read_outdated(readings::FROM_A_MAC.as_bytes()).expect("it reads");
        assert_eq!(
            read,
            [
                waits(false, "brotli", "1.2.1", false),
                waits(false, "ca-certificates", "2026-12-03", false),
                waits(false, "openssl@3", "3.5.10", false),
                waits(false, "xz", "5.8.5", false),
                waits(true, "rustdesk", "1.5.4", false),
            ]
        );
        let listed: Vec<String> = read.iter().map(Outdated::listed_as).collect();
        assert_eq!(
            listed,
            [
                "formula/brotli",
                "formula/ca-certificates",
                "formula/openssl@3",
                "formula/xz",
                "cask/rustdesk"
            ]
        );
    }

    /// Nothing waiting reads as no package. A pinned formula is read
    /// with its pin, and a formula of a tap is named in the version list
    /// by its own name alone.
    #[test]
    fn a_reading_where_nothing_waits_names_no_package_and_a_pinned_formula_is_read_with_its_pin() {
        assert_eq!(
            read_outdated(readings::NOTHING_WAITS.as_bytes()).expect("it reads"),
            []
        );
        let read = read_outdated(readings::A_PINNED_FORMULA.as_bytes()).expect("it reads");
        assert_eq!(
            read,
            [
                waits(false, "hashicorp/tap/terraform", "1.10.3", true),
                waits(false, "xz", "5.8.5", false),
            ]
        );
        assert_eq!(read[0].listed_as(), "formula/terraform");
        // A Homebrew that pins no cask prints no `pinned` for one.
        let no_pin = r#"{"formulae":[],"casks":[{"name":"firefox","current_version":"134.0"}]}"#;
        assert_eq!(
            read_outdated(no_pin.as_bytes()).expect("it reads"),
            [waits(true, "firefox", "134.0", false)]
        );
    }

    /// What is no such JSON fails the reading by name: prose, a list of
    /// another shape, and an entry with no version that waits.
    #[test]
    fn a_reading_that_is_no_list_of_what_waits_fails_by_name() {
        let said = |reading: &str| {
            let error = read_outdated(reading.as_bytes()).expect_err("it is no reading");
            error.to_string()
        };
        let no_list = "what `brew outdated --json=v2` printed is no list of formulae and casks: ";
        for reading in [
            "Error: Unknown command: outdated",
            "",
            r#"{"formulae": []}"#,
            r#"[{"name": "xz", "current_version": "5.8.5"}]"#,
            r#"{"formulae": [{"name": "xz"}], "casks": []}"#,
            r#"{"formulae": [{"name": "xz", "current_version": "5.8.5"}], "casks": []}"#,
        ] {
            assert!(said(reading).starts_with(no_list), "{reading}");
        }
        assert_eq!(
            said(
                r#"{"formulae": [{"name": "xz", "current_version": "", "pinned": false}], "casks": []}"#
            ),
            "`brew outdated --json=v2` holds an entry that is no package with a version that \
             waits: the formula \"xz\" with the version \"\""
        );
        assert_eq!(
            said(r#"{"formulae": [], "casks": [{"name": "", "current_version": "1.0"}]}"#),
            "`brew outdated --json=v2` holds an entry that is no package with a version that \
             waits: the cask \"\" with the version \"1.0\""
        );
    }

    /// What `command` gives or denies its program's environment, in the
    /// order of the names.
    fn environment(command: &Command) -> Vec<(String, Option<String>)> {
        let mut environment = command.get_envs();
        environment.sort();
        environment
    }

    /// The reading and each upgrade are a `brew` kept from asking, from
    /// updating itself, from cleaning up and from sending anything, with
    /// no helper for a `sudo` it may start, and with no word of the
    /// person's that refreshes or that widens what waits. An upgrade
    /// says the kind of its packages and names them after the options,
    /// each by its own name with no tap, and takes no `--greedy` and no
    /// `--force`.
    #[test]
    fn the_reading_and_each_upgrade_are_a_brew_that_is_kept_from_asking_and_from_updating_itself_and_an_upgrade_names_its_packages()
     {
        let kept = [
            ("HOMEBREW_FORCE_API_AUTO_UPDATE", None),
            ("HOMEBREW_NO_ANALYTICS", Some("1")),
            ("HOMEBREW_NO_ASK", Some("1")),
            ("HOMEBREW_NO_AUTOREMOVE", Some("1")),
            ("HOMEBREW_NO_AUTO_UPDATE", Some("1")),
            ("HOMEBREW_NO_ENV_HINTS", Some("1")),
            ("HOMEBREW_NO_INSTALL_CLEANUP", Some("1")),
            ("HOMEBREW_UPGRADE_GREEDY", None),
            ("HOMEBREW_UPGRADE_GREEDY_CASKS", None),
            ("SUDO_ASKPASS", None),
        ]
        .map(|(name, value)| (name.to_owned(), value.map(str::to_owned)));
        let approved = [
            waiting("formula/xz", "5.8.4", "5.8.5"),
            waiting("cask/rustdesk", "1.4.9", "1.5.4"),
            waiting("formula/terraform", "1.10.2", "1.10.3"),
        ];
        let now = [
            waits(false, "xz", "5.8.5", false),
            waits(true, "rustdesk", "1.5.4", false),
            waits(false, "hashicorp/tap/terraform", "1.10.3", false),
        ];
        let upgrades = commands(&approved, &now).expect("as approved");

        assert_eq!(outdated().to_string(), "brew outdated '--json=v2'");
        let said: Vec<String> = upgrades.iter().map(Command::to_string).collect();
        assert_eq!(
            said,
            [
                "brew upgrade --formula -- xz terraform",
                "brew upgrade --cask -- rustdesk"
            ]
        );
        for command in upgrades.iter().chain([&outdated()]) {
            assert_eq!(environment(command), kept, "{command}");
        }
    }

    /// No `brew upgrade` names no package, which would upgrade every
    /// one: a kind with nothing to upgrade has no command, a pinned
    /// package is named to none, and nothing waiting starts nothing.
    #[test]
    fn no_brew_upgrade_is_started_that_names_no_package() {
        let approved = [
            waiting("formula/xz", "5.8.4", "5.8.5"),
            waiting("cask/rustdesk", "1.4.9", "1.5.4"),
        ];
        let said = |now: &[Outdated]| -> Vec<String> {
            let commands = commands(&approved, now).expect("as approved");
            commands.iter().map(Command::to_string).collect()
        };
        assert_eq!(said(&[]), [] as [&str; 0]);
        assert_eq!(said(&[waits(false, "xz", "5.8.5", true)]), [] as [&str; 0]);
        assert_eq!(
            said(&[waits(true, "rustdesk", "1.5.4", false)]),
            ["brew upgrade --cask -- rustdesk"]
        );
        assert_eq!(
            said(&[
                waits(false, "xz", "5.8.5", false),
                waits(true, "rustdesk", "1.5.4", true)
            ]),
            ["brew upgrade --formula -- xz"]
        );
    }

    /// An upgrade runs only where a reading made just before it names no
    /// version the change did not: a newer version of a package it
    /// named and a package it did not name each run nothing. A package
    /// that waits no longer, and one someone pinned since, are no
    /// difference.
    #[test]
    fn an_upgrade_that_would_now_install_another_version_or_move_a_package_its_change_did_not_name_runs_nothing()
     {
        let approved = [
            waiting("formula/xz", "5.8.4", "5.8.5"),
            waiting("cask/rustdesk", "1.4.9", "1.5.4"),
        ];
        let xz = waits(false, "xz", "5.8.5", false);
        let rustdesk = waits(true, "rustdesk", "1.5.4", false);

        let runs = |now: &[Outdated]| -> Vec<String> {
            let commands = commands(&approved, now).expect("as approved");
            commands.iter().map(Command::to_string).collect()
        };
        assert_eq!(
            runs(&[xz.clone(), rustdesk.clone()]),
            [
                "brew upgrade --formula -- xz",
                "brew upgrade --cask -- rustdesk"
            ]
        );
        // Someone upgraded `xz` since: what is left is as approved.
        assert_eq!(
            runs(std::slice::from_ref(&rustdesk)),
            ["brew upgrade --cask -- rustdesk"]
        );
        assert_eq!(runs(&[]), [] as [&str; 0]);
        // Someone pinned `xz` since: the upgrade leaves it, and names it
        // to no `brew`.
        assert_eq!(
            runs(&[waits(false, "xz", "5.8.6", true), rustdesk.clone()]),
            ["brew upgrade --cask -- rustdesk"]
        );

        // What would do more gives no command, and its error says why.
        let said = |now: &[Outdated]| {
            let error = commands(&approved, now).expect_err("refused");
            error.to_string()
        };
        assert_eq!(
            said(&[waits(false, "xz", "5.8.6", false), rustdesk.clone()]),
            "Homebrew would now upgrade formula/xz to 5.8.6, where 5.8.5 was approved, so \
             nothing was upgraded: Homebrew's package data or the machine's packages have \
             changed since the upgrade was read. Preview again"
        );
        let added = said(&[
            xz.clone(),
            waits(false, "homebrew/core/zstd", "1.6.0", false),
        ]);
        assert!(
            added.starts_with(
                "Homebrew would now upgrade formula/zstd to 1.6.0, which the upgrade's change \
                 did not name, so nothing was upgraded"
            ),
            "{added}"
        );
        // A formula and a cask of one name are two packages.
        let other_kind = said(&[waits(true, "xz", "5.8.5", false)]);
        assert!(
            other_kind.starts_with("Homebrew would now upgrade cask/xz to 5.8.5, which"),
            "{other_kind}"
        );
    }
}
