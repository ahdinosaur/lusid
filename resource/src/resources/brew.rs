use std::fmt::Display;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::CommandError;
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::brew::{BrewOperation, brew},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use lusid_system::OsKind;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::pacman::parse_packages;
use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo, UndoReach,
};

/// The params of a `brew` item: Homebrew packages, named as an `apt` and
/// a `pacman` item name theirs, by `package` or `packages` with a
/// `state`. `cask` says the names are casks, and they are formulae where
/// it is left out.
///
/// Note(cc): a tap is no param. A package of a tap the machine does not
/// hold is named by its full name, as `hashicorp/tap/terraform`, which
/// has `brew install` add the tap. Trigger for a `tap` resource: a plan
/// that needs a tap for something other than one package's install.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrewParams {
    pub packages: Vec<String>,
    pub cask: bool,
    pub absent: bool,
}

impl DeclaredParams for BrewParams {
    const MEANS: &'static str =
        "Homebrew packages on macOS, formulae or casks, installed with brew as the run's user.";

    const SHAPES: &'static [Shape] = {
        const STATE: Param = Param::new(
            "state",
            Kind::String,
            "`\"present\"` to have each package installed, which it is where the word is left out. `\"absent\"` to have each uninstalled, and nothing with it: a package that an installed formula or cask depends on is refused by brew.",
        );
        const CASK: Param = Param::new(
            "cask",
            Kind::Boolean,
            "True where the names are casks. False where it is left out: the names are formulae.",
        );
        &[
            Shape::of(
                &[Param::new(
                    "package",
                    Kind::String,
                    "The formula or the cask to install, or to uninstall, by the name `brew info` gives it.",
                )],
                &[STATE, CASK],
            ),
            Shape::of(
                &[Param::new(
                    "packages",
                    Kind::StringList,
                    "The formulae or the casks to install, or to uninstall, each an atom of its own.",
                )],
                &[STATE, CASK],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let (packages, absent) = parse_packages(fields)?;
        let cask = fields.optional_bool("cask")?.unwrap_or(false);
        Ok(BrewParams {
            packages,
            cask,
            absent,
        })
    }
}

impl Display for BrewParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = BrewKind::of_cask(self.cask).plural();
        write!(f, "Brew({kind} = [{}]", self.packages.join(", "))?;
        if self.absent {
            write!(f, ", state = absent")?;
        }
        write!(f, ")")
    }
}

/// Which of Homebrew's two kinds a package is. One name can be both, as
/// `docker` is a formula and a cask, and the two are two things on one
/// machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrewKind {
    Formula,
    Cask,
}

impl BrewKind {
    fn of_cask(cask: bool) -> Self {
        if cask {
            BrewKind::Cask
        } else {
            BrewKind::Formula
        }
    }

    fn is_cask(self) -> bool {
        self == BrewKind::Cask
    }

    /// The kind as a key's name opens with it.
    fn word(self) -> &'static str {
        match self {
            BrewKind::Formula => "formula",
            BrewKind::Cask => "cask",
        }
    }

    fn plural(self) -> &'static str {
        match self {
            BrewKind::Formula => "formulae",
            BrewKind::Cask => "casks",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrewResource {
    /// The package is installed.
    Present { package: String, kind: BrewKind },

    /// The package is not installed: an item's `state: "absent"`, and
    /// the undo of a package lusid installed.
    Absent { package: String, kind: BrewKind },
}

impl BrewResource {
    fn named(&self) -> (&str, BrewKind) {
        let (BrewResource::Present { package, kind } | BrewResource::Absent { package, kind }) =
            self;
        (package, *kind)
    }
}

impl Display for BrewResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (package, kind) = self.named();
        let kind = kind.word();
        match self {
            BrewResource::Present { .. } => write!(f, "Brew({kind} = {package})"),
            BrewResource::Absent { .. } => write!(f, "Brew::Absent({kind} = {package})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrewState {
    NotInstalled,
    Installed,
}

impl Display for BrewState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BrewState::NotInstalled => write!(f, "Brew::NotInstalled"),
            BrewState::Installed => write!(f, "Brew::Installed"),
        }
    }
}

#[derive(Error, Debug)]
pub enum BrewStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    /// What `brew info --json=v2 --installed` printed is not the
    /// inventory lusid reads: no JSON, or JSON of another shape.
    #[error("brew's inventory did not read (`brew info --json=v2 --installed`): {0}")]
    Inventory(#[from] InventoryError),
}

/// Why a reading is no inventory.
#[derive(Error, Debug)]
#[error(transparent)]
pub struct InventoryError(#[from] serde_json::Error);

/// What Homebrew holds as installed, as `brew info --json=v2 --installed`
/// prints it: "print JSON for installed formulae and, with `--json=v2`,
/// installed casks" (`https://docs.brew.sh/Manpage`, `info`), the reading
/// `https://docs.brew.sh/Querying-Brew` names for an inventory.
///
/// The object's two lists are `print_json`'s in
/// `Library/Homebrew/cmd/info.rb`, and each entry's keys are those of
/// `Formula#to_hash` (`Library/Homebrew/formula.rb`) and `Cask#to_h`
/// (`Library/Homebrew/cask/cask.rb`), at Homebrew 7.0.21 (`013bf00`). Only the keys
/// that name a package and say it is installed are read, and every other
/// key is passed over, so a key Homebrew adds changes nothing here.
#[derive(Debug, Clone, Deserialize)]
pub struct Inventory {
    formulae: Vec<InstalledFormula>,
    casks: Vec<InstalledCask>,
}

/// A formula of the inventory. `aliases` and `oldnames` are other names
/// `brew install` takes for it, so an item that names it by one finds it
/// installed. `installed` holds an entry for each installed version.
#[derive(Debug, Clone, Deserialize)]
struct InstalledFormula {
    name: String,
    full_name: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    oldnames: Vec<String>,
    installed: Vec<serde::de::IgnoredAny>,
}

/// A cask of the inventory. `installed` is the installed version, or
/// `null` for a cask that is not installed.
#[derive(Debug, Clone, Deserialize)]
struct InstalledCask {
    token: String,
    full_token: String,
    #[serde(default)]
    old_tokens: Vec<String>,
    installed: Option<String>,
}

impl Inventory {
    /// The inventory `stdout` holds, where it is one.
    pub fn read(stdout: &[u8]) -> Result<Self, InventoryError> {
        Ok(serde_json::from_slice(stdout)?)
    }

    /// Whether the inventory holds `package` of `kind` as installed, by
    /// any of the names Homebrew gives it. A formula and a cask of one
    /// name are looked up apart.
    ///
    /// Note(cc): an atom's key is the name its item wrote, so two items
    /// that name one package by two of its names have two keys, and are
    /// no key conflict where they differ. The pages say to name a
    /// package one way. Matching the one name alone would have an item
    /// that names an alias, as `python`, install on every apply.
    /// Trigger to key by Homebrew's own name: a probe that runs before
    /// the keys are made.
    pub fn holds(&self, package: &str, kind: BrewKind) -> bool {
        let is = |name: &String| name == package;
        match kind {
            BrewKind::Formula => self.formulae.iter().any(|formula| {
                let mut other_names = formula.aliases.iter().chain(&formula.oldnames);
                let named = is(&formula.name) || is(&formula.full_name) || other_names.any(is);
                named && !formula.installed.is_empty()
            }),
            BrewKind::Cask => self.casks.iter().any(|cask| {
                let named =
                    is(&cask.token) || is(&cask.full_token) || cask.old_tokens.iter().any(is);
                named && cask.installed.is_some()
            }),
        }
    }

    /// What an atom of `resource` finds in the inventory.
    pub fn state_of(&self, resource: &BrewResource) -> BrewState {
        let (package, kind) = resource.named();
        match self.holds(package, kind) {
            true => BrewState::Installed,
            false => BrewState::NotInstalled,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BrewChange {
    Install { package: String, kind: BrewKind },
    Uninstall { package: String, kind: BrewKind },
}

impl Display for BrewChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BrewChange::Install { package, kind } => {
                write!(f, "Brew::Install({} = {package})", kind.word())
            }
            BrewChange::Uninstall { package, kind } => {
                write!(f, "Brew::Uninstall({} = {package})", kind.word())
            }
        }
    }
}

impl ResourceChangeTrait for BrewChange {
    fn kind(&self) -> ChangeKind {
        match self {
            BrewChange::Install { .. } => ChangeKind::Added,
            BrewChange::Uninstall { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Brew;

#[async_trait]
impl ResourceType for Brew {
    const ID: &'static str = "brew";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Macos];

    type Params = BrewParams;
    type Resource = BrewResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let BrewParams {
            packages,
            cask,
            absent,
        } = params;
        let kind = BrewKind::of_cask(cask);
        let atom = |package| match absent {
            true => BrewResource::Absent { package, kind },
            false => BrewResource::Present { package, kind },
        };
        let leaf = |package| CausalityTree::leaf(CausalityMeta::default(), atom(package));
        packages.into_iter().map(leaf).collect()
    }

    /// `brew` runs on a booted Mac, as a user who is signed in to it.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// No lock holds a Homebrew package, so an install is never pinned:
    /// it takes the version Homebrew serves that day.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource {
            BrewResource::Present { .. } => {
                crate::Fetch::NotPinned(crate::NotPinned::PackageOfNoLock)
            }
            BrewResource::Absent { .. } => crate::Fetch::Nothing,
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the package is not installed.
        let nothing_there = matches!(state, BrewState::NotInstalled);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A package lusid installed is uninstalled, by the atom that wants
    /// it gone: the package alone. A formula's dependencies that its
    /// install added stay, since no entry records them, and so does what
    /// a cask's application wrote for the user. A key whose name says no
    /// kind is none this type made, and waits.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        if !made.first.made() {
            return Undo::Wait;
        }
        let Some((kind, package)) = made.key.name().split_once('/') else {
            return Undo::Wait;
        };
        let kind = [BrewKind::Formula, BrewKind::Cask]
            .into_iter()
            .find(|of| of.word() == kind);
        match kind {
            Some(kind) => Undo::Remove(BrewResource::Absent {
                package: package.to_owned(),
                kind,
            }),
            None => Undo::Wait,
        }
    }

    /// `brew uninstall` deletes each file the package installed.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The package's kind, then its name: `formula/docker` and
    /// `cask/docker` are two things on one machine.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let (package, kind) = resource.named();
        AtomKey::new(Self::ID, format!("{}/{package}", kind.word()))
    }

    type State = BrewState;
    type StateError = BrewStateError;

    /// The probe starts `brew`, which lusid does not install: on a
    /// machine without it the atom cannot be probed yet.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, BrewStateError::Command(error) if error.program_not_found())
    }

    /// Read Homebrew's inventory of what is installed, and look the
    /// atom's package up in it ([`Inventory`]). It runs as the worker's
    /// user, never under `sudo`.
    ///
    /// Note(cc): no test of the suite holds that the probe leaves the
    /// machine as it was, since the suite runs on no Mac's Homebrew. The
    /// one check is the macos example (`examples/macos`), whose second
    /// apply on a Mac reads the inventory again and finds the formula as
    /// the first left it. Trigger: a suite with a Homebrew of its own.
    ///
    /// Note(cc): each atom reads the inventory itself, since a probe is
    /// handed nothing that outlives it. Trigger for one reading an epoch:
    /// a probe that the run hands a cache it empties after each
    /// operation.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let stdout = brew(["info", "--json=v2", "--installed"]).run().await?;
        Ok(Inventory::read(&stdout)?.state_of(resource))
    }

    type Change = BrewChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (BrewResource::Present { .. }, BrewState::Installed)
            | (BrewResource::Absent { .. }, BrewState::NotInstalled) => None,
            (BrewResource::Present { package, kind }, BrewState::NotInstalled) => {
                Some(BrewChange::Install {
                    package: package.clone(),
                    kind: *kind,
                })
            }
            (BrewResource::Absent { package, kind }, BrewState::Installed) => {
                Some(BrewChange::Uninstall {
                    package: package.clone(),
                    kind: *kind,
                })
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let operation = match change {
            BrewChange::Install { package, kind } => BrewOperation::Install {
                packages: vec![package],
                cask: kind.is_cask(),
            },
            BrewChange::Uninstall { package, kind } => BrewOperation::Uninstall {
                packages: vec![package],
                cask: kind.is_cask(),
            },
        };
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Brew(operation),
        )]
    }
}

/// Readings of `brew info --json=v2 --installed`, for the tests.
///
/// `FROM_A_MAC` is a part of what Homebrew 7.0.11 printed on a Mac, macOS
/// 26.6.2 on arm64, whose inventory held 53 formulae and 2 casks: one
/// formula and one cask, and of each the keys the probe reads and a few
/// it passes over, as they were printed.
///
/// Each other one is written from Homebrew's source and its pages. The
/// object and its two lists are `print_json`'s in
/// `Library/Homebrew/cmd/info.rb`, and the keys of an entry are a part of
/// those `Formula#to_hash` and `Cask#to_h` write, at Homebrew 7.0.21
/// (`013bf00`): the keys the probe reads, and a few it passes over.
#[cfg(test)]
mod readings {
    pub const FROM_A_MAC: &str = r#"{"formulae": [{"name": "hello", "full_name": "hello", "tap": "homebrew/core", "oldnames": [], "aliases": [], "versions": {"stable": "2.12.3", "head": null, "bottle": true}, "installed": [{"sbom": "/opt/homebrew/Cellar/hello/2.12.3/sbom.spdx.json", "version": "2.12.3", "used_options": [], "built_as_bottle": true, "poured_from_bottle": true, "time": 1797910714, "runtime_dependencies": [], "installed_on_request": true}], "linked_keg": "2.12.3", "pinned": false, "outdated": false}], "casks": [{"token": "font-lato", "full_token": "font-lato", "old_tokens": [], "tap": "homebrew/cask", "name": ["Lato"], "version": "latest", "installed": "latest", "outdated": false}]}"#;

    /// A Mac with nothing installed: both lists are there, and empty.
    pub const NOTHING: &str = r#"{"formulae":[],"casks":[]}"#;

    /// One formula, `wget`, with an alias and an old name of another
    /// formula's shape, and no cask.
    pub const A_FORMULA: &str = r#"{
  "formulae": [
    {
      "name": "wget",
      "full_name": "wget",
      "tap": "homebrew/core",
      "oldnames": [],
      "aliases": [],
      "desc": "Internet file retriever",
      "versions": { "stable": "1.25.0", "head": "HEAD", "bottle": true },
      "installed": [
        {
          "version": "1.25.0",
          "used_options": [],
          "built_as_bottle": true,
          "poured_from_bottle": true,
          "time": 1733900000,
          "runtime_dependencies": [],
          "installed_on_request": true
        }
      ],
      "linked_keg": "1.25.0",
      "pinned": false,
      "outdated": false
    },
    {
      "name": "python@3.13",
      "full_name": "python@3.13",
      "tap": "homebrew/core",
      "oldnames": ["python@3.12-next"],
      "aliases": ["python", "python3"],
      "installed": [{ "version": "3.13.1", "installed_on_request": false }],
      "linked_keg": "3.13.1",
      "pinned": false,
      "outdated": false
    },
    {
      "name": "terraform",
      "full_name": "hashicorp/tap/terraform",
      "tap": "hashicorp/tap",
      "oldnames": [],
      "aliases": [],
      "installed": [{ "version": "1.10.2", "installed_on_request": true }],
      "linked_keg": "1.10.2",
      "pinned": false,
      "outdated": false
    }
  ],
  "casks": []
}"#;

    /// One cask, `firefox`, and no formula.
    pub const A_CASK: &str = r#"{
  "formulae": [],
  "casks": [
    {
      "token": "firefox",
      "full_token": "firefox",
      "old_tokens": ["mozilla-firefox"],
      "tap": "homebrew/cask",
      "name": ["Mozilla Firefox"],
      "desc": "Web browser",
      "version": "133.0.3",
      "installed": "133.0.3",
      "installed_time": 1733900000,
      "outdated": false,
      "auto_updates": true
    }
  ]
}"#;

    /// A formula and a cask of one name, `docker`: the command line
    /// client and the desktop application.
    pub const A_FORMULA_AND_A_CASK_OF_ONE_NAME: &str = r#"{
  "formulae": [
    {
      "name": "docker",
      "full_name": "docker",
      "oldnames": [],
      "aliases": [],
      "installed": [{ "version": "27.4.0", "installed_on_request": true }]
    }
  ],
  "casks": [
    {
      "token": "docker",
      "full_token": "docker",
      "old_tokens": [],
      "version": "4.37.1,178610",
      "installed": "4.37.1,178610"
    }
  ]
}"#;

    /// A cask the inventory lists that is not installed, and a formula
    /// with no installed version: neither is installed.
    pub const LISTED_AND_NOT_INSTALLED: &str = r#"{
  "formulae": [{ "name": "jq", "full_name": "jq", "installed": [] }],
  "casks": [{ "token": "iterm2", "full_token": "iterm2", "installed": null }]
}"#;
}

#[cfg(test)]
mod inventory_tests {
    use super::BrewKind::{Cask, Formula};
    use super::*;

    fn read(reading: &str) -> Inventory {
        Inventory::read(reading.as_bytes()).expect("the reading is an inventory")
    }

    #[test]
    fn an_inventory_a_mac_printed_holds_its_formula_and_its_cask_each_as_its_kind() {
        let inventory = read(readings::FROM_A_MAC);
        assert!(inventory.holds("hello", Formula));
        assert!(!inventory.holds("hello", Cask));
        assert!(inventory.holds("font-lato", Cask));
        assert!(!inventory.holds("font-lato", Formula));
    }

    #[test]
    fn an_inventory_of_nothing_installed_holds_no_formula_and_no_cask() {
        let inventory = read(readings::NOTHING);
        assert!(!inventory.holds("wget", Formula));
        assert!(!inventory.holds("firefox", Cask));
    }

    /// A formula is found by its name, its full name with its tap, an
    /// alias and an old name, and never as a cask.
    #[test]
    fn an_inventory_holds_a_formula_by_each_name_homebrew_gives_it_and_never_as_a_cask() {
        let inventory = read(readings::A_FORMULA);
        for name in [
            "wget",
            "python@3.13",
            "python",
            "python3",
            "python@3.12-next",
            "terraform",
            "hashicorp/tap/terraform",
        ] {
            assert!(inventory.holds(name, Formula), "{name}");
            assert!(!inventory.holds(name, Cask), "{name}");
        }
        assert!(!inventory.holds("curl", Formula));
        assert!(!inventory.holds("wge", Formula));
    }

    /// A cask is found by its token and an old token, and never as a
    /// formula.
    #[test]
    fn an_inventory_holds_a_cask_by_its_token_and_never_as_a_formula() {
        let inventory = read(readings::A_CASK);
        for name in ["firefox", "mozilla-firefox"] {
            assert!(inventory.holds(name, Cask), "{name}");
            assert!(!inventory.holds(name, Formula), "{name}");
        }
        assert!(!inventory.holds("Mozilla Firefox", Cask));
    }

    #[test]
    fn an_inventory_holds_a_formula_and_a_cask_of_one_name_as_two_things() {
        let inventory = read(readings::A_FORMULA_AND_A_CASK_OF_ONE_NAME);
        assert!(inventory.holds("docker", Formula));
        assert!(inventory.holds("docker", Cask));

        // One of the two alone answers for its own kind alone.
        let formula_alone = read(
            r#"{"formulae":[{"name":"docker","full_name":"docker","installed":[{"version":"27.4.0"}]}],"casks":[]}"#,
        );
        assert!(formula_alone.holds("docker", Formula));
        assert!(!formula_alone.holds("docker", Cask));
    }

    #[test]
    fn an_inventory_s_entry_with_no_installed_version_is_not_installed() {
        let inventory = read(readings::LISTED_AND_NOT_INSTALLED);
        assert!(!inventory.holds("jq", Formula));
        assert!(!inventory.holds("iterm2", Cask));
    }

    /// A reading that is no such JSON fails the probe by name: no text,
    /// text that is no JSON, JSON of the first schema, which is a list,
    /// and an object that lacks one of the two lists. None reads as a
    /// machine with nothing installed.
    #[test]
    fn a_reading_that_is_no_inventory_fails_the_probe_by_name() {
        for reading in [
            "",
            "Error: No available formula",
            "[]",
            r#"{"formulae":[]}"#,
            r#"{"casks":[]}"#,
            r#"{"formulae":[{"name":"wget"}],"casks":[]}"#,
            r#"{"formulae":{},"casks":[]}"#,
        ] {
            let error = Inventory::read(reading.as_bytes()).expect_err(reading);
            let error = BrewStateError::from(error);
            assert!(
                matches!(error, BrewStateError::Inventory(_)),
                "{reading}: {error}"
            );
            assert!(
                error.to_string().starts_with(
                    "brew's inventory did not read (`brew info --json=v2 --installed`): "
                ),
                "{reading}: {error}"
            );
            // The probe has failed: it is not one to wait on.
            assert!(!Brew::cannot_probe_yet(&error), "{reading}");
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    fn params(packages: &[&str], cask: bool, absent: bool) -> BrewParams {
        BrewParams {
            packages: packages.iter().map(|name| (*name).to_owned()).collect(),
            cask,
            absent,
        }
    }

    /// The key holds the kind, so a formula and a cask of one name are
    /// two keys, and what the item wants of the package is no part of
    /// it.
    #[test]
    fn a_brew_atom_s_key_is_its_package_s_kind_and_name_and_a_formula_and_a_cask_of_one_name_are_two_keys()
     {
        let formula = written_keys::<Brew>(params(&["docker", "wget"], false, false));
        assert_eq!(formula, ["brew:formula/docker", "brew:formula/wget"]);
        let cask = written_keys::<Brew>(params(&["docker"], true, false));
        assert_eq!(cask, ["brew:cask/docker"]);
        assert_ne!(formula[0], cask[0]);

        assert_eq!(
            written_keys::<Brew>(params(&["docker"], false, true)),
            ["brew:formula/docker"]
        );
        assert_eq!(
            written_keys::<Brew>(params(&["docker"], true, true)),
            ["brew:cask/docker"]
        );
        // A formula of a tap keeps its full name.
        assert_eq!(
            written_keys::<Brew>(params(&["hashicorp/tap/terraform"], false, false)),
            ["brew:formula/hashicorp/tap/terraform"]
        );
    }

    #[test]
    fn two_brew_atoms_of_one_key_agree_where_both_want_the_package_installed_and_differ_where_one_wants_it_gone()
     {
        let item =
            |packages: &[&str], absent| ResourceParams::Brew(params(packages, false, absent));
        let key = "brew:formula/wget";
        assert_eq!(
            agreement(item(&["wget"], false), item(&["jq", "wget"], false)),
            [format!("{key} agrees")]
        );
        assert_eq!(
            agreement(item(&["wget"], false), item(&["wget"], true)),
            [format!("{key} differs")]
        );
    }
}

#[cfg(test)]
mod word_tests {
    use indexmap::IndexMap;
    use rimu::{SourceId, Span, Value};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn parsed(fields: &[(&str, Value)]) -> Result<BrewParams, ParseError> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        BrewParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .map_err(Spanned::into_inner)
    }

    fn atoms(params: BrewParams) -> Vec<String> {
        let leaves = crate::key::leaves(Brew::resources(params));
        leaves.iter().map(BrewResource::to_string).collect()
    }

    /// An item names its packages as an `apt` and a `pacman` item do, by
    /// `package` or `packages`, each an atom of its own. They are
    /// formulae unless `cask` is true, and wanted installed unless
    /// `state` is `"absent"`.
    #[test]
    fn a_brew_item_names_formulae_unless_it_says_cask_and_wants_them_installed_unless_it_says_absent()
     {
        let wget = ("package", Value::String("wget".into()));
        let both = (
            "packages",
            Value::List(vec![
                s(Value::String("firefox".into())),
                s(Value::String("iterm2".into())),
            ]),
        );
        let cask = |cask| ("cask", Value::Boolean(cask));
        let state = |word: &str| ("state", Value::String(word.into()));

        for formula in [
            vec![wget.clone()],
            vec![wget.clone(), cask(false), state("present")],
        ] {
            let params = parsed(&formula).expect("the item parses");
            assert_eq!(params.to_string(), "Brew(formulae = [wget])");
            assert_eq!(atoms(params), ["Brew(formula = wget)"]);
        }
        let casks = parsed(&[both.clone(), cask(true)]).expect("the item parses");
        assert_eq!(casks.to_string(), "Brew(casks = [firefox, iterm2])");
        assert_eq!(
            atoms(casks),
            ["Brew(cask = firefox)", "Brew(cask = iterm2)"]
        );
        let gone = parsed(&[both, cask(true), state("absent")]).expect("the item parses");
        assert_eq!(
            gone.to_string(),
            "Brew(casks = [firefox, iterm2], state = absent)"
        );
        assert_eq!(
            atoms(gone),
            [
                "Brew::Absent(cask = firefox)",
                "Brew::Absent(cask = iterm2)"
            ]
        );
        let gone = parsed(&[wget.clone(), state("absent")]).expect("the item parses");
        assert_eq!(atoms(gone), ["Brew::Absent(formula = wget)"]);

        for refused in [state("zapped"), ("cask", Value::String("yes".into()))] {
            let name = refused.0;
            let error = parsed(&[wget.clone(), refused]).expect_err("refused");
            let ParseError::Field { key, .. } = error else {
                panic!("the error is the field's: {error}");
            };
            assert_eq!(key, name);
        }
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;

    fn atom(package: &str, kind: BrewKind, absent: bool) -> BrewResource {
        let package = package.to_owned();
        match absent {
            true => BrewResource::Absent { package, kind },
            false => BrewResource::Present { package, kind },
        }
    }

    /// Each pair of wanted and found, for a formula and for a cask: an
    /// install where a wanted package is not installed, an uninstall
    /// where one wanted gone is, and none for the other two. Each change
    /// is one operation, of the package alone and of its kind.
    #[test]
    fn a_brew_atom_s_change_is_an_install_an_uninstall_or_none_for_each_pair_of_wanted_and_found() {
        use BrewState::{Installed, NotInstalled};
        for (kind, word, plural) in [
            (BrewKind::Formula, "formula", "formulae"),
            (BrewKind::Cask, "cask", "casks"),
        ] {
            let change =
                |absent, state: BrewState| Brew::change(&atom("docker", kind, absent), &state);
            assert!(change(false, Installed).is_none());
            assert!(change(true, NotInstalled).is_none());

            let install = change(false, NotInstalled).expect("an install");
            assert_eq!(install.kind(), ChangeKind::Added);
            assert_eq!(
                install.to_string(),
                format!("Brew::Install({word} = docker)")
            );
            let operations = crate::key::leaves(Brew::operations(install));
            let said: Vec<String> = operations.iter().map(Operation::to_string).collect();
            assert_eq!(said, [format!("Brew::Install({plural} = [docker])")]);

            let uninstall = change(true, Installed).expect("an uninstall");
            assert_eq!(uninstall.kind(), ChangeKind::Removed);
            assert_eq!(
                uninstall.to_string(),
                format!("Brew::Uninstall({word} = docker)")
            );
            let operations = crate::key::leaves(Brew::operations(uninstall));
            let said: Vec<String> = operations.iter().map(Operation::to_string).collect();
            assert_eq!(said, [format!("Brew::Uninstall({plural} = [docker])")]);
        }
    }

    /// An atom's state is read from the inventory by its own kind: on a
    /// Mac with the formula `docker` alone, the cask `docker` is to
    /// install and the formula is as wanted.
    #[test]
    fn a_brew_atom_s_state_is_read_from_the_inventory_by_its_own_kind() {
        let inventory = Inventory::read(
            br#"{"formulae":[{"name":"docker","full_name":"docker","installed":[{"version":"27.4.0"}]}],"casks":[]}"#,
        )
        .expect("an inventory");
        let formula = atom("docker", BrewKind::Formula, false);
        let cask = atom("docker", BrewKind::Cask, false);
        assert_eq!(inventory.state_of(&formula), BrewState::Installed);
        assert_eq!(inventory.state_of(&cask), BrewState::NotInstalled);
        assert!(Brew::change(&formula, &inventory.state_of(&formula)).is_none());
        assert!(Brew::change(&cask, &inventory.state_of(&cask)).is_some());

        let whole = Inventory::read(readings::A_FORMULA_AND_A_CASK_OF_ONE_NAME.as_bytes())
            .expect("an inventory");
        assert_eq!(whole.state_of(&cask), BrewState::Installed);
        let gone = atom("docker", BrewKind::Cask, true);
        assert!(Brew::change(&gone, &whole.state_of(&gone)).is_some());
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;
    use crate::{Resource, UnderSudo};

    /// The atom starts no `sudo`, for its probe or for its change, and
    /// neither do its operations: Homebrew refuses root. It is the one
    /// kind of atom a worker that is root never touches.
    #[test]
    fn a_brew_atom_starts_no_sudo_and_is_never_a_root_worker_s() {
        for (kind, absent) in [
            (BrewKind::Formula, false),
            (BrewKind::Cask, false),
            (BrewKind::Cask, true),
        ] {
            let package = "docker".to_owned();
            let atom = match absent {
                true => BrewResource::Absent { package, kind },
                false => BrewResource::Present { package, kind },
            };
            let state = match absent {
                true => BrewState::Installed,
                false => BrewState::NotInstalled,
            };
            let change = Brew::change(&atom, &state).expect("a change");
            for operation in crate::key::leaves(Brew::operations(change)) {
                assert!(!operation.under_sudo(), "{operation}");
            }
            let atom = Resource::Brew(atom);
            let UnderSudo { probe, change } = atom.under_sudo();
            assert_eq!((probe, change), (false, false), "{atom}");
            assert!(atom.never_as_root(), "{atom}");
        }
    }

    /// Lusid does not install Homebrew: a machine without `brew` is one
    /// where the atom cannot be probed yet.
    #[tokio::test]
    async fn a_brew_atom_cannot_be_probed_yet_where_brew_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Brew::cannot_probe_yet(&error.into())).await;
    }

    #[test]
    fn a_brew_atom_is_a_plan_error_offline() {
        let params = BrewParams {
            packages: vec!["wget".into()],
            cask: false,
            absent: false,
        };
        assert_eq!(
            crate::key::offline_answers::<Brew>(params),
            [Offline::PlanError]
        );
    }

    #[test]
    fn a_brew_atom_s_fetch_is_not_pinned_and_one_that_wants_its_package_gone_fetches_nothing() {
        for kind in [BrewKind::Formula, BrewKind::Cask] {
            let package = "docker".to_owned();
            let present = BrewResource::Present {
                package: package.clone(),
                kind,
            };
            assert_eq!(
                Brew::fetch(&present),
                crate::Fetch::NotPinned(crate::NotPinned::PackageOfNoLock)
            );
            let gone = BrewResource::Absent { package, kind };
            assert_eq!(Brew::fetch(&gone), crate::Fetch::Nothing);
        }
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_brew_package_that_is_not_installed_reads_as_made_and_one_installed_as_found() {
        let package = "firefox".to_owned();
        let kind = BrewKind::Cask;
        let wanted = BrewResource::Present {
            package: package.clone(),
            kind,
        };
        assert_eq!(
            Brew::first(&wanted, &BrewState::NotInstalled),
            First::Thing(Did::Made)
        );
        assert_eq!(
            Brew::first(&wanted, &BrewState::Installed),
            First::Thing(Did::Found)
        );

        // An atom that wants the package gone is never made.
        let gone = BrewResource::Absent { package, kind };
        assert_eq!(
            Brew::first(&gone, &BrewState::Installed),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Brew::first(&gone, &BrewState::NotInstalled),
            First::Thing(Did::Found)
        );
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;

    fn undo_of(key: &AtomKey, did: Did) -> Undo<BrewResource> {
        Brew::undo(&Made {
            key,
            sudo: false,
            first: First::Thing(did),
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    /// A package lusid installed is uninstalled by the atom that wants
    /// it gone, of the key's own kind and of the package alone. One
    /// lusid found has no undo, and neither has a key with no kind.
    #[test]
    fn the_undo_of_a_brew_package_lusid_installed_wants_it_gone_by_its_own_kind_and_takes_nothing_with_it()
     {
        for (name, package, kind, uninstall) in [
            (
                "formula/docker",
                "docker",
                BrewKind::Formula,
                "Brew::Uninstall(formulae = [docker])",
            ),
            (
                "cask/docker",
                "docker",
                BrewKind::Cask,
                "Brew::Uninstall(casks = [docker])",
            ),
            (
                "formula/hashicorp/tap/terraform",
                "hashicorp/tap/terraform",
                BrewKind::Formula,
                "Brew::Uninstall(formulae = [hashicorp/tap/terraform])",
            ),
        ] {
            let key = AtomKey::new("brew", name);
            let Undo::Remove(undo) = undo_of(&key, Did::Made) else {
                panic!("{name}: a package lusid installed has an undo");
            };
            let package = package.to_owned();
            assert_eq!(undo, BrewResource::Absent { package, kind });
            assert_eq!(Brew::key(&undo, &""), key);
            let change = Brew::change(&undo, &BrewState::Installed).expect("an installed one goes");
            assert_eq!(change.kind(), ChangeKind::Removed);
            let operations = crate::key::leaves(Brew::operations(change));
            let said: Vec<String> = operations.iter().map(Operation::to_string).collect();
            assert_eq!(said, [uninstall]);
            assert!(Brew::change(&undo, &BrewState::NotInstalled).is_none());
            for did in [Did::Found, Did::Changed] {
                assert_eq!(undo_of(&key, did), Undo::Wait, "{name}");
            }
        }
        for name in ["docker", "tap/docker", "formula"] {
            let key = AtomKey::new("brew", name);
            assert_eq!(undo_of(&key, Did::Made), Undo::Wait, "{name}");
        }
    }
}
