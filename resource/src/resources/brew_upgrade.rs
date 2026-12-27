//! An upgrade of every package Homebrew holds, as one item of a plan
//! for a Mac.
//!
//! The item names no package: it is one atom, `brew-upgrade:packages`,
//! whose change names each formula and each cask that waits, with the
//! version that is installed and the version the upgrade installs.
//! Nothing waiting is no change.
//! `operation/src/operations/brew/upgrade.rs` has the reading of what
//! waits, the commands and the check that holds them to the change.
//!
//! The probe asks Homebrew what waits and refreshes nothing: its answer
//! is as old as the package data Homebrew has. A package someone pinned
//! is one the upgrade leaves where it is ([`BrewUpgrade::leaves`]).

use std::fmt::Display;

use async_trait::async_trait;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::CommandError;
use lusid_ctx::Context;
use lusid_operation::{
    LeftPackage, Operation, Waiting,
    operations::brew::{
        BrewOperation,
        upgrade::{Outdated, OutdatedError, outdated, read_outdated},
    },
};
use lusid_params::{DeclaredParams, ParseError, Shape, StructFields};
use lusid_system::OsKind;

use crate::{
    AtomKey, ChangeKind, Fetch, First, Left, Made, NotPinned, Offline, ResourceChangeTrait,
    ResourceType, Undo, UndoReach,
    resources::brew::{self, BrewVersionsError},
    versions::{Refreshed, VersionStep, VersionSteps, Versions, VersionsError},
};

/// The params of a `brew-upgrade` item: none. The item acts on every
/// package Homebrew holds, and there is no upgrade of one package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrewUpgradeParams {}

impl DeclaredParams for BrewUpgradeParams {
    const MEANS: &'static str = "Every formula and every cask Homebrew holds on a Mac, upgraded to the version Homebrew's package data holds, with `brew upgrade` as the run's user. It leaves a pinned package, and refreshes nothing.";

    const SHAPES: &'static [Shape] = &[Shape::of(&[], &[])];

    fn parse_fields(_fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        Ok(BrewUpgradeParams {})
    }
}

impl Display for BrewUpgradeParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BrewUpgrade")
    }
}

/// The one atom of a `brew-upgrade` item: every package Homebrew holds
/// is at the version Homebrew's package data holds, but one that
/// someone pinned. It holds nothing, so two of them always agree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrewUpgradeResource {}

impl Display for BrewUpgradeResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BrewUpgrade")
    }
}

/// What an upgrade would move, as Homebrew's package data stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrewUpgradeState {
    /// Each package that waits, in the order of the names.
    pub waits: Vec<Waiting>,
    /// Each package the upgrade leaves where it is, though a newer
    /// version waits: someone pinned it. In the order of the names.
    pub left: Vec<LeftPackage>,
    /// How old that answer is.
    pub refreshed: Refreshed,
}

impl Display for BrewUpgradeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let by = match self.refreshed {
            Refreshed::CannotTell => {
                "by Homebrew's package data as it is: Homebrew does not tell when it was last refreshed"
            }
            Refreshed::ByTheReading => "by package data this reading fetched itself",
        };
        write!(
            f,
            "BrewUpgrade::Waiting({} package(s), and {} pinned and left where they are, {by})",
            self.waits.len(),
            self.left.len()
        )
    }
}

#[derive(Error, Debug)]
pub enum BrewUpgradeStateError {
    /// `brew outdated` could not be run, or failed.
    #[error("Homebrew's list of what waits could not be read (`brew outdated --json=v2`): {0}")]
    Command(#[from] CommandError),

    /// Homebrew's version list, which gives each package's installed
    /// version, could not be read. The error names the list itself.
    #[error("{0}")]
    Versions(#[from] VersionsError),

    /// What `brew outdated` printed is no list of what waits.
    #[error("{0}")]
    Outdated(#[from] OutdatedError),

    /// Homebrew names `name` as behind, and its version list holds no
    /// `package`: lusid shows no installed version it has to guess.
    #[error(
        "Homebrew names {name} as waiting for an upgrade, and its version list holds no \
         {package}: lusid cannot tell which version the upgrade replaces, so none is offered"
    )]
    NotListed { name: String, package: String },
}

/// The packages that wait and the packages the upgrade leaves, read
/// from `outdated`, what Homebrew names as behind, and `versions`,
/// Homebrew's version list: each named as the list names it, with the
/// version the list holds it at and the version that waits, in the
/// order of the names. A pinned package is left, and every other waits.
///
/// The installed version is the list's: every version Homebrew holds of
/// the package, as a run's record has it. A package the list does not
/// hold fails the reading by its name.
fn read(
    outdated: &[Outdated],
    versions: &Versions,
) -> Result<(Vec<Waiting>, Vec<LeftPackage>), BrewUpgradeStateError> {
    let mut waits = Vec::new();
    let mut left = Vec::new();
    for one in outdated {
        let package = one.listed_as();
        let Some(at) = versions.get(&package).cloned() else {
            let name = one.name.clone();
            return Err(BrewUpgradeStateError::NotListed { name, package });
        };
        let current = one.current.clone();
        match one.pinned {
            true => left.push(LeftPackage {
                package,
                at,
                waits: current,
                reason: None,
            }),
            false => waits.push(Waiting {
                package,
                from: Some(at),
                to: current,
            }),
        }
    }
    waits.sort_by(|one, other| one.package.cmp(&other.package));
    left.sort_by(|one, other| one.package.cmp(&other.package));
    Ok((waits, left))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BrewUpgradeChange {
    /// Upgrade `packages`, each to the version it names, and no other:
    /// what an approval of the change covers. Never empty.
    Upgrade { packages: Vec<Waiting> },
}

/// One line that names every package, each with both versions. The
/// change is what an apply is held to, so the type leaves none out. A
/// surface with a bound of its own may still cut the line.
impl Display for BrewUpgradeChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let BrewUpgradeChange::Upgrade { packages } = self;
        let named: Vec<String> = packages.iter().map(Waiting::to_string).collect();
        write!(f, "BrewUpgrade::Upgrade({})", named.join(", "))
    }
}

impl BrewUpgradeChange {
    /// Each package the change names, with the version installed and
    /// the version the upgrade installs.
    pub fn steps(&self) -> VersionSteps {
        let BrewUpgradeChange::Upgrade { packages } = self;
        let steps = packages.iter().map(|Waiting { package, from, to }| {
            let step = VersionStep {
                from: from.clone(),
                to: to.clone(),
                left: false,
            };
            (package.clone(), step)
        });
        steps.collect()
    }
}

impl ResourceChangeTrait for BrewUpgradeChange {
    fn kind(&self) -> ChangeKind {
        ChangeKind::Modified
    }
}

/// What names the atom: every package Homebrew holds.
const NAME: &str = "packages";

#[derive(Debug, Clone)]
pub struct BrewUpgrade;

#[async_trait]
impl ResourceType for BrewUpgrade {
    const ID: &'static str = "brew-upgrade";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Macos];

    type Params = BrewUpgradeParams;
    type Resource = BrewUpgradeResource;

    fn resources(_params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            BrewUpgradeResource {},
        )]
    }

    /// As a `brew` atom: `brew` runs on a booted Mac, as a user who is
    /// signed in to it.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// No lock holds a package of Homebrew's, so a locked machine
    /// refuses the item as it refuses a `brew` install: an upgrade
    /// takes each package to the version Homebrew serves that day.
    fn fetch(_resource: &Self::Resource) -> Fetch {
        Fetch::NotPinned(NotPinned::PackageOfNoLock)
    }

    /// The packages are there before lusid: the atom finds nothing
    /// waiting, or changes what is installed. It never reads as made.
    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        First::thing(Self::change(resource, state).is_none(), false)
    }

    /// Nothing undoes an upgrade: Homebrew installs no older version of
    /// a package, and the atom is never made.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Wait
    }

    /// No removal comes of the type.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The packages the upgrade does not move, and `None` where it
    /// leaves none: each one someone pinned. They are beside the atom's
    /// change, and beside no change where nothing else waits, so the
    /// atom never reads as one whose machine is up to date.
    fn leaves(state: &Self::State) -> Option<Left> {
        (!state.left.is_empty()).then(|| Left::Packages(state.left.clone()))
    }

    /// One key for the run's user: Homebrew holds one set of packages.
    fn key(_resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, NAME)
    }

    type State = BrewUpgradeState;
    type StateError = BrewUpgradeStateError;

    /// The probe starts `brew`, which lusid does not install.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        match error {
            BrewUpgradeStateError::Command(error)
            | BrewUpgradeStateError::Versions(VersionsError::Brew(BrewVersionsError::Command(
                error,
            ))) => error.program_not_found(),
            BrewUpgradeStateError::Versions(_)
            | BrewUpgradeStateError::Outdated(_)
            | BrewUpgradeStateError::NotListed { .. } => false,
        }
    }

    /// What an upgrade would move, and what it would leave: Homebrew's
    /// version list, then its list of what waits ([`outdated`]), each
    /// as the worker's user and never under `sudo`. It runs no `brew
    /// update`, so it reads the package data Homebrew has, and says that
    /// Homebrew does not tell how old that is.
    async fn state(
        _ctx: &mut Context,
        _resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let versions = brew::versions().await?;
        let outdated = read_outdated(&outdated().run().await?)?;
        let (waits, left) = read(&outdated, &versions)?;
        Ok(BrewUpgradeState {
            waits,
            left,
            refreshed: Refreshed::CannotTell,
        })
    }

    type Change = BrewUpgradeChange;

    fn change(_resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        (!state.waits.is_empty()).then(|| BrewUpgradeChange::Upgrade {
            packages: state.waits.clone(),
        })
    }

    /// One operation, of Homebrew's own family, so a run takes
    /// Homebrew's version list before it and after. Nothing is made for
    /// a package the upgrade leaves.
    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let BrewUpgradeChange::Upgrade { packages } = change;
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Brew(BrewOperation::Upgrade { packages }),
        )]
    }
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;
    use rimu::{SourceId, Span, Value};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;
    use crate::key::{agreement, fetch_answers, leaves, offline_answers, written_keys};
    use crate::probe::cannot_probe_yet_without_its_program;
    use crate::{Did, PackageManager, Resource, ResourceParams, UnderSudo};

    fn item(fields: &[(&str, Value)]) -> Spanned<Value> {
        let spanned = |value| Spanned::new(value, Span::new(SourceId::empty(), 0, 0));
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), spanned(value.clone()));
        }
        spanned(Value::Object(map))
    }

    fn parsed(fields: &[(&str, Value)]) -> Result<BrewUpgradeParams, ParseError> {
        let project = ParamsContext::new("/project", OsKind::Macos);
        BrewUpgradeParams::parse_params(item(fields), &project).map_err(Spanned::into_inner)
    }

    fn waiting(package: &str, from: &str, to: &str) -> Waiting {
        Waiting {
            package: package.to_owned(),
            from: Some(from.to_owned()),
            to: to.to_owned(),
        }
    }

    fn versions(held: &[(&str, &str)]) -> Versions {
        held.iter()
            .map(|(package, version)| ((*package).to_owned(), (*version).to_owned()))
            .collect()
    }

    fn outdated(cask: bool, name: &str, current: &str, pinned: bool) -> Outdated {
        Outdated {
            cask,
            name: name.to_owned(),
            current: current.to_owned(),
            pinned,
        }
    }

    fn state(waits: Vec<Waiting>) -> BrewUpgradeState {
        BrewUpgradeState {
            waits,
            left: Vec::new(),
            refreshed: Refreshed::CannotTell,
        }
    }

    /// The item takes no param, so it names no package, and makes one
    /// atom. Its key is the one word for every package Homebrew holds,
    /// with no scope and no aspect.
    #[test]
    fn a_brew_upgrade_item_takes_no_param_and_makes_one_atom_of_the_key_brew_upgrade_packages() {
        let params = parsed(&[]).expect("an item with no param reads");
        assert_eq!(params.to_string(), "BrewUpgrade");
        assert_eq!(
            written_keys::<BrewUpgrade>(params),
            ["brew-upgrade:packages"]
        );

        // There is no upgrade of one package, and no word that widens
        // what waits.
        for named in ["package", "packages", "cask", "greedy", "latest"] {
            let error = parsed(&[(named, Value::String("xz".into()))]).expect_err("refused");
            assert!(
                matches!(&error, ParseError::UnknownField { key, .. } if key == named),
                "{error}"
            );
        }
    }

    /// Two items are one atom: they always agree.
    #[test]
    fn two_brew_upgrade_atoms_always_agree() {
        let item = || ResourceParams::BrewUpgrade(BrewUpgradeParams {});
        assert_eq!(agreement(item(), item()), ["brew-upgrade:packages agrees"]);
    }

    /// The atom starts no `sudo`, for its probe or for its change, and
    /// neither does its operation: Homebrew refuses root. So it is the
    /// user's side, and a worker that is root never touches it.
    #[test]
    fn a_brew_upgrade_atom_starts_no_sudo_is_the_user_s_side_and_is_never_a_root_worker_s() {
        let atom = BrewUpgradeResource {};
        let waits = vec![waiting("formula/xz", "5.8.4", "5.8.5")];
        let change = BrewUpgrade::change(&atom, &state(waits)).expect("a change");
        for operation in leaves(BrewUpgrade::operations(change)) {
            assert!(!operation.under_sudo(), "{operation}");
        }
        let atom = Resource::BrewUpgrade(atom);
        assert_eq!(
            atom.under_sudo(),
            UnderSudo {
                probe: false,
                change: false
            }
        );
        assert!(atom.never_as_root());
    }

    /// The change for each pair of what is installed and what waits: a
    /// formula and a cask that wait are each named as Homebrew's version
    /// list names them, with the list's version and the one that waits,
    /// in the order of the names. A formula held at two versions is
    /// named with both, as the list has them, and one whose version to
    /// come reads as older is named as Homebrew gave it. A formula of a
    /// tap is found in the list by its own name.
    #[test]
    fn the_probe_s_reading_names_each_formula_and_each_cask_that_waits_with_the_version_list_s_version_and_the_one_to_come()
     {
        let held = versions(&[
            ("cask/font-lato", "latest"),
            ("cask/rustdesk", "1.4.9"),
            ("formula/bash", "5.3.20"),
            ("formula/openssl@3", "3.6.4"),
            ("formula/terraform", "1.10.2"),
            ("formula/xz", "5.8.3 5.8.4"),
        ]);
        let named = [
            outdated(false, "openssl@3", "3.5.10", false),
            outdated(false, "xz", "5.8.5", false),
            outdated(false, "hashicorp/tap/terraform", "1.10.3", false),
            outdated(true, "rustdesk", "1.5.4", false),
        ];

        let (waits, left) = read(&named, &held).expect("it reads");

        assert_eq!(
            waits,
            [
                waiting("cask/rustdesk", "1.4.9", "1.5.4"),
                waiting("formula/openssl@3", "3.6.4", "3.5.10"),
                waiting("formula/terraform", "1.10.2", "1.10.3"),
                waiting("formula/xz", "5.8.3 5.8.4", "5.8.5"),
            ]
        );
        assert_eq!(left, []);

        // Nothing named, nothing waits, whatever is installed.
        assert_eq!(read(&[], &held).expect("it reads"), (vec![], vec![]));
        // A formula and a cask of one name are two packages.
        let both = versions(&[("cask/docker", "4.37.1"), ("formula/docker", "27.4.0")]);
        let cask = [outdated(true, "docker", "4.38.0", false)];
        let (waits, _) = read(&cask, &both).expect("it reads");
        assert_eq!(waits, [waiting("cask/docker", "4.37.1", "4.38.0")]);
    }

    /// A pinned formula is left and named, with the version it stays at
    /// and the version that waits, and is no part of the change. An
    /// item that leaves one and moves none is no change.
    #[test]
    fn a_pinned_formula_is_left_and_named_and_is_no_part_of_the_change() {
        let held = versions(&[("formula/terraform", "1.10.2"), ("formula/xz", "5.8.4")]);
        let named = [
            outdated(false, "hashicorp/tap/terraform", "1.10.3", true),
            outdated(false, "xz", "5.8.5", false),
        ];
        let terraform = LeftPackage {
            package: "formula/terraform".to_owned(),
            at: "1.10.2".to_owned(),
            waits: "1.10.3".to_owned(),
            reason: None,
        };

        let (waits, left) = read(&named, &held).expect("it reads");

        assert_eq!(waits, [waiting("formula/xz", "5.8.4", "5.8.5")]);
        assert_eq!(left, std::slice::from_ref(&terraform));
        let atom = BrewUpgradeResource {};
        let found = BrewUpgradeState {
            left: left.clone(),
            ..state(waits)
        };
        let change = BrewUpgrade::change(&atom, &found).expect("a change");
        assert_eq!(
            change.to_string(),
            "BrewUpgrade::Upgrade(formula/xz 5.8.4 -> 5.8.5)"
        );
        let leaves =
            Resource::BrewUpgrade(atom.clone()).leaves(&crate::ResourceState::BrewUpgrade(found));
        assert_eq!(leaves, Some(Left::Packages(vec![terraform.clone()])));
        assert_eq!(
            leaves.expect("one is left").to_string(),
            "not upgraded: formula/terraform stays at 1.10.2, where 1.10.3 waits"
        );

        let only_pinned = BrewUpgradeState {
            left,
            ..state(Vec::new())
        };
        assert!(BrewUpgrade::change(&atom, &only_pinned).is_none());
        assert_eq!(
            BrewUpgrade::leaves(&only_pinned),
            Some(Left::Packages(vec![terraform]))
        );
        assert_eq!(BrewUpgrade::leaves(&state(Vec::new())), None);
    }

    /// A package Homebrew names as behind and its version list does not
    /// hold fails the probe by both names: no old version is guessed.
    #[test]
    fn a_package_that_waits_and_that_the_version_list_does_not_hold_fails_the_probe_by_name() {
        let held = versions(&[("cask/xz", "5.8.4")]);
        let error = read(
            &[outdated(false, "homebrew/core/xz", "5.8.5", false)],
            &held,
        )
        .expect_err("the list holds no such formula");
        assert_eq!(
            error.to_string(),
            "Homebrew names homebrew/core/xz as waiting for an upgrade, and its version list \
             holds no formula/xz: lusid cannot tell which version the upgrade replaces, so none \
             is offered"
        );
        assert!(!BrewUpgrade::cannot_probe_yet(&error));
    }

    /// Nothing waiting is no change. A change names each package with
    /// both versions, in one line, is a modification, and lowers to one
    /// operation of Homebrew's: the run then takes Homebrew's version
    /// list around it.
    #[test]
    fn nothing_waiting_is_no_change_and_a_change_names_each_package_with_its_old_version_and_its_new()
     {
        let atom = BrewUpgradeResource {};
        assert!(BrewUpgrade::change(&atom, &state(Vec::new())).is_none());

        let waits = vec![
            waiting("cask/rustdesk", "1.4.9", "1.5.4"),
            waiting("formula/xz", "5.8.3 5.8.4", "5.8.5"),
        ];
        let change = BrewUpgrade::change(&atom, &state(waits.clone())).expect("a change");

        assert_eq!(change.kind(), ChangeKind::Modified);
        assert_eq!(
            change.to_string(),
            "BrewUpgrade::Upgrade(cask/rustdesk 1.4.9 -> 1.5.4, formula/xz 5.8.3 5.8.4 -> 5.8.5)"
        );
        assert_eq!(
            serde_json::to_value(crate::ResourceChange::BrewUpgrade(change.clone()))
                .expect("encode"),
            serde_json::json!({ "BrewUpgrade": { "Upgrade": { "packages": [
                { "package": "cask/rustdesk", "from": "1.4.9", "to": "1.5.4" },
                { "package": "formula/xz", "from": "5.8.3 5.8.4", "to": "5.8.5" },
            ] } } })
        );
        // What a stop reads to name a package that is not as approved.
        let steps = crate::ResourceChange::BrewUpgrade(change.clone()).upgrades();
        let steps: Vec<String> = steps
            .expect("an upgrade's change names its packages")
            .iter()
            .map(|(package, step)| format!("{package} {step}"))
            .collect();
        assert_eq!(
            steps,
            [
                "cask/rustdesk 1.4.9 -> 1.5.4",
                "formula/xz 5.8.3 5.8.4 -> 5.8.5"
            ]
        );
        let operations = leaves(BrewUpgrade::operations(change));
        let [Operation::Brew(BrewOperation::Upgrade { packages })] = &operations[..] else {
            panic!("an upgrade is one operation of Homebrew's: {operations:?}");
        };
        assert_eq!(*packages, waits);
        assert_eq!(
            PackageManager::of(&operations[0]),
            Some(PackageManager::Brew)
        );
    }

    /// The state says how many packages wait and how many are left, and
    /// that Homebrew does not tell how old its package data is.
    #[test]
    fn the_state_says_that_homebrew_does_not_tell_how_old_its_answer_is() {
        let state = state(vec![waiting("formula/xz", "5.8.4", "5.8.5")]);
        assert_eq!(
            state.to_string(),
            "BrewUpgrade::Waiting(1 package(s), and 0 pinned and left where they are, by Homebrew's package data as it is: Homebrew does not tell when it was last refreshed)"
        );
        assert_eq!(
            serde_json::to_value(&state).expect("encode")["refreshed"],
            "CannotTell"
        );
    }

    /// The atom finds nothing waiting or changes what is installed, and
    /// never reads as made. So no removal comes of it: its undo waits,
    /// whatever its entry says.
    #[test]
    fn a_brew_upgrade_atom_reads_as_found_or_changed_and_never_as_made_and_nothing_undoes_it() {
        let atom = BrewUpgradeResource {};
        assert_eq!(
            BrewUpgrade::first(&atom, &state(Vec::new())),
            First::Thing(Did::Found)
        );
        let waits = vec![waiting("formula/xz", "5.8.4", "5.8.5")];
        assert_eq!(
            BrewUpgrade::first(&atom, &state(waits)),
            First::Thing(Did::Changed)
        );

        let key = BrewUpgrade::key(&atom, &"");
        for did in [Did::Made, Did::Changed, Did::Found] {
            let undo = BrewUpgrade::undo(&Made {
                key: &key,
                sudo: false,
                first: First::Thing(did),
                wrote: None,
                key_file: None,
                added: &[],
            });
            assert_eq!(undo, Undo::Wait);
        }
    }

    /// On a locked machine the item is refused by name: its fetch is
    /// not pinned, since no lock holds a package of Homebrew's.
    #[test]
    fn a_brew_upgrade_atom_s_fetch_is_not_pinned_since_no_lock_holds_a_package_of_homebrew_s() {
        let answers = fetch_answers::<BrewUpgrade>(BrewUpgradeParams {});
        assert_eq!(answers, [Fetch::NotPinned(NotPinned::PackageOfNoLock)]);
    }

    #[test]
    fn a_brew_upgrade_atom_is_a_plan_error_offline() {
        assert_eq!(
            offline_answers::<BrewUpgrade>(BrewUpgradeParams {}),
            [Offline::PlanError]
        );
    }

    /// Lusid does not install Homebrew: a machine without `brew` is one
    /// where the atom cannot be probed yet, whichever of the probe's two
    /// readings finds it gone. A reading that is no list is one that
    /// was made.
    #[tokio::test]
    async fn a_brew_upgrade_atom_cannot_be_probed_yet_where_brew_is_not_there() {
        cannot_probe_yet_without_its_program(|error| BrewUpgrade::cannot_probe_yet(&error.into()))
            .await;
        cannot_probe_yet_without_its_program(|error| {
            let list = VersionsError::Brew(BrewVersionsError::Command(error));
            BrewUpgrade::cannot_probe_yet(&list.into())
        })
        .await;
        let no_list = read_outdated(b"Error: Unknown command: outdated").expect_err("no list");
        assert!(!BrewUpgrade::cannot_probe_yet(&no_list.into()));
    }
}

// Rests on a Mac's own Homebrew: `brew` is on no other system's `PATH`.
#[cfg(target_os = "macos")]
#[cfg(test)]
mod on_a_mac_tests {
    use std::time::Duration;

    use lusid_operation::operations::brew::brew;

    use super::*;

    /// Longer than four starts of `brew` take on a busy Mac.
    const BREW_TIMEOUT: Duration = Duration::from_secs(180);

    /// Homebrew's own list of what is installed, formulae and casks.
    async fn homebrew_s_own_list() -> String {
        let listed = brew(["list", "--versions"]).run().await;
        String::from_utf8(listed.expect("brew lists what is installed")).expect("text")
    }

    /// This Mac's own Homebrew, read as the item's probe reads it, gives
    /// a state: each package it names as waiting or as left is one of
    /// Homebrew's version list, at the list's version, and none is named
    /// twice. Homebrew's own list of what is installed is the same after
    /// the readings as before them. The test starts no worker, so it
    /// makes no directory of lusid's, and it upgrades nothing.
    #[tokio::test]
    async fn this_mac_s_own_homebrew_reads_as_a_state_of_what_waits_and_its_own_list_is_the_same_after()
     {
        let read = async {
            let before = homebrew_s_own_list().await;
            let versions = brew::versions()
                .await
                .expect("Homebrew's version list reads");
            let printed = outdated().run().await.expect("brew says what waits");
            let after = homebrew_s_own_list().await;
            (before, versions, printed, after)
        };
        let (before, versions, printed, after) = tokio::time::timeout(BREW_TIMEOUT, read)
            .await
            .expect("four starts of brew end in time");

        assert_eq!(after, before);
        let named = read_outdated(&printed).expect("what brew printed is a list of what waits");
        let (waits, left) = super::read(&named, &versions).expect("each package is listed");
        assert_eq!(waits.len() + left.len(), named.len());
        let mut packages: Vec<&String> = waits.iter().map(|waiting| &waiting.package).collect();
        packages.extend(left.iter().map(|left| &left.package));
        for package in &packages {
            assert!(versions.contains_key(*package), "{package}");
        }
        for waiting in &waits {
            assert_eq!(waiting.from.as_ref(), versions.get(&waiting.package));
        }
        packages.sort();
        packages.dedup();
        assert_eq!(packages.len(), named.len(), "no package is named twice");
    }
}
