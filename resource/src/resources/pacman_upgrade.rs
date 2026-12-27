//! An upgrade of every package pacman holds, as one item of a plan for
//! an Arch Linux machine.
//!
//! The item names no package: it is one atom, `pacman-upgrade:packages`,
//! whose change names each package the upgrade installs, with the
//! version that is installed and the version to come. Nothing waiting
//! is no change. `operation/src/operations/pacman/upgrade.rs` has each
//! reading of pacman's, the command and the check that holds it to the
//! change.
//!
//! The probe fetches pacman's databases into a directory of lusid's
//! own, under `sudo`, and asks pacman what an upgrade would install by
//! them: its answer is as old as the probe, and the machine's own
//! databases are as they were
//! (`operation/src/operations/pacman/fetched.rs`). A
//! package the upgrade would replace, and one `pacman.conf` has pacman
//! ignore, is one the upgrade leaves where it is
//! ([`PacmanUpgrade::leaves`]). A package the upgrade installs that
//! conflicts with another fails the probe by both names.

use std::collections::BTreeSet;
use std::fmt::Display;

use async_trait::async_trait;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::CommandError;
use lusid_ctx::Context;
use lusid_operation::{
    LeftPackage, LeftReason, Operation, Waiting,
    operations::pacman::{
        PacmanOperation,
        fetched::{FetchError, Fetched},
        upgrade::{
            Conflicts, NotAList, Printed, ReadError, Reading, out_of_date, read, versions_to_come,
        },
    },
};
use lusid_params::{DeclaredParams, ParseError, Shape, StructFields};
use lusid_system::OsKind;

use crate::{
    AtomKey, ChangeKind, Fetch, First, Left, Made, NotPinned, Offline, ResourceChangeTrait,
    ResourceType, Undo, UndoReach,
    resources::pacman::{self, PacmanStateError},
    versions::{Refreshed, VersionStep, VersionSteps, Versions, VersionsError},
};

/// The params of a `pacman-upgrade` item: none. The item acts on every
/// package pacman holds, and there is no upgrade of one package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PacmanUpgradeParams {}

impl DeclaredParams for PacmanUpgradeParams {
    const MEANS: &'static str = "Every package pacman holds on an Arch Linux machine, upgraded to the version pacman's servers hold as the preview reads them. A preview fetches pacman's databases into a directory of lusid's own, under `sudo`, and leaves the machine's own as they were. An apply brings the machine's own up to date and runs `pacman -Su`. It replaces and removes no package, and leaves one `pacman.conf` has pacman ignore.";

    const SHAPES: &'static [Shape] = &[Shape::of(&[], &[])];

    fn parse_fields(_fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        Ok(PacmanUpgradeParams {})
    }
}

impl Display for PacmanUpgradeParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PacmanUpgrade")
    }
}

/// The one atom of a `pacman-upgrade` item: every package pacman holds
/// is at the version pacman's databases hold, but one the upgrade
/// leaves. It holds nothing, so two of them always agree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacmanUpgradeResource {}

impl Display for PacmanUpgradeResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PacmanUpgrade")
    }
}

/// What an upgrade would install, by databases the probe fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacmanUpgradeState {
    /// Each package the upgrade installs, in the order of the names: one
    /// that waits, and one a new version depends on that the machine
    /// does not hold.
    pub waits: Vec<Waiting>,
    /// Each package the upgrade leaves where it is, in the order of the
    /// names: one a package of the databases would replace, and one
    /// `pacman.conf` has pacman ignore though a newer version waits.
    pub left: Vec<LeftPackage>,
    /// How old that answer is.
    pub refreshed: Refreshed,
}

impl Display for PacmanUpgradeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let by = match self.refreshed {
            Refreshed::CannotTell => {
                "by pacman's databases as they are: pacman does not tell when they were last fetched"
            }
            Refreshed::ByTheReading => "by databases this reading fetched itself",
        };
        write!(
            f,
            "PacmanUpgrade::Waiting({} package(s), and {} left where they are, {by})",
            self.waits.len(),
            self.left.len()
        )
    }
}

#[derive(Error, Debug)]
pub enum PacmanUpgradeStateError {
    /// pacman's databases could not be fetched into a directory of
    /// lusid's own. Where the fetch itself failed, it holds pacman's
    /// own words. Nothing was read after it.
    #[error("pacman's databases could not be fetched, so what waits was not read: {0}")]
    Fetch(#[from] FetchError),

    /// A `pacman` of the reading could not be run, or failed.
    #[error("what pacman would upgrade could not be read: {0}")]
    Command(#[from] CommandError),

    /// pacman's version list, which gives each package's installed
    /// version, could not be read. The error names the list itself.
    #[error("{0}")]
    Versions(#[from] VersionsError),

    /// What a `pacman --print` printed is no list of packages.
    #[error("what pacman would upgrade could not be read: {0}")]
    NotAList(#[from] NotAList),

    /// pacman names `package` as out of date, and gave no version that
    /// waits for it, or its version list holds no such package: lusid
    /// names no version it has to guess.
    #[error(
        "pacman names {package} as out of date, and lusid could not read both the version it is \
         at and the version that waits: the machine's packages changed while they were read. \
         Preview again"
    )]
    NoVersion { package: String },

    /// pacman cannot make the upgrade: a package it would install
    /// conflicts with another, and it removes none for that.
    #[error("{0}")]
    Conflicts(#[from] Conflicts),
}

impl From<ReadError> for PacmanUpgradeStateError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Command(error) => Self::Command(error),
            ReadError::NotAList(error) => Self::NotAList(error),
            ReadError::Conflicts(conflicts) => Self::Conflicts(conflicts),
        }
    }
}

/// The packages `out_of_date` names that the upgrade of `reading`
/// neither installs nor has pacman ignore for a replacement: those
/// `pacman.conf` holds back, by its `IgnorePkg` or its `IgnoreGroup`.
/// In the order given.
fn held_back(reading: &Reading, out_of_date: &[String]) -> Vec<String> {
    let installs: BTreeSet<&str> = reading
        .installs
        .iter()
        .map(|printed| printed.package.as_str())
        .collect();
    let held = out_of_date.iter().filter(|package| {
        !installs.contains(package.as_str()) && !reading.ignored.contains(*package)
    });
    held.cloned().collect()
}

/// The packages that wait and the packages the upgrade leaves, each in
/// the order of the names.
///
/// - Each package `reading` installs waits, with the version `versions`
///   holds it at, which is none for a package the upgrade adds.
/// - Each package `reading` has pacman ignore is left: a package of the
///   databases would replace it. What waits for it is that package,
///   named with its version, as `newother 2.0-1`.
/// - Each of `held`, the packages `pacman.conf` holds back, is left,
///   with the version `to_come` names for it.
///
/// A package that is left and that `versions` or `to_come` does not
/// hold fails the reading by its name.
fn found(
    reading: &Reading,
    versions: &Versions,
    held: &[String],
    to_come: &[Printed],
) -> Result<(Vec<Waiting>, Vec<LeftPackage>), PacmanUpgradeStateError> {
    let no_version = |package: &String| PacmanUpgradeStateError::NoVersion {
        package: package.clone(),
    };
    let at = |package: &String| versions.get(package).cloned().ok_or(no_version(package));
    let mut waits: Vec<Waiting> = reading
        .installs
        .iter()
        .map(|printed| Waiting {
            package: printed.package.clone(),
            from: versions.get(&printed.package).cloned(),
            to: printed.version.clone(),
        })
        .collect();
    let mut left = Vec::new();
    for (package, replacers) in &reading.replaced_by {
        left.push(LeftPackage {
            package: package.clone(),
            at: at(package)?,
            waits: replacers.join(" or "),
            reason: Some(LeftReason::Replaced),
        });
    }
    for package in held {
        let named = to_come.iter().find(|printed| printed.package == *package);
        left.push(LeftPackage {
            package: package.clone(),
            at: at(package)?,
            waits: named.ok_or(no_version(package))?.version.clone(),
            reason: Some(LeftReason::Ignored),
        });
    }
    waits.sort_by(|one, other| one.package.cmp(&other.package));
    left.sort_by(|one, other| one.package.cmp(&other.package));
    Ok((waits, left))
}

/// The packages that wait and the packages the upgrade leaves, by the
/// databases of `fetched`: pacman's version list, its print of the
/// upgrade ([`read`]), and the names it counts as out of date, each as
/// the worker's user. Where `pacman.conf` holds a package back, one
/// more print names the version that waits for it. A conflict among
/// what the print names fails the reading by both packages: pacman
/// would fail on it, so it is no change to offer.
async fn waits_by(
    fetched: &Fetched,
) -> Result<(Vec<Waiting>, Vec<LeftPackage>), PacmanUpgradeStateError> {
    let versions = pacman::versions().await?;
    let installed: BTreeSet<String> = versions.keys().cloned().collect();
    let reading = read(&installed, fetched).await?;
    let held = held_back(&reading, &out_of_date(fetched).await?);
    let to_come = match held.is_empty() {
        true => Vec::new(),
        false => versions_to_come(&held, fetched).await?,
    };
    found(&reading, &versions, &held, &to_come)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PacmanUpgradeChange {
    /// Install `packages`, each at the version it names, and no other:
    /// what an approval of the change covers. Never empty.
    Upgrade { packages: Vec<Waiting> },
}

/// One line that names every package, each with both versions. The
/// change is what an apply is held to, so the type leaves none out. A
/// surface with a bound of its own may still cut the line.
impl Display for PacmanUpgradeChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let PacmanUpgradeChange::Upgrade { packages } = self;
        let named: Vec<String> = packages.iter().map(Waiting::to_string).collect();
        write!(f, "PacmanUpgrade::Upgrade({})", named.join(", "))
    }
}

impl PacmanUpgradeChange {
    /// Each package the change names, with the version installed and
    /// the version the upgrade installs.
    pub fn steps(&self) -> VersionSteps {
        let PacmanUpgradeChange::Upgrade { packages } = self;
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

impl ResourceChangeTrait for PacmanUpgradeChange {
    fn kind(&self) -> ChangeKind {
        ChangeKind::Modified
    }
}

/// What names the atom: every package pacman holds.
const NAME: &str = "packages";

#[derive(Debug, Clone)]
pub struct PacmanUpgrade;

#[async_trait]
impl ResourceType for PacmanUpgrade {
    const ID: &'static str = "pacman-upgrade";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = PacmanUpgradeParams;
    type Resource = PacmanUpgradeResource;

    fn resources(_params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            PacmanUpgradeResource {},
        )]
    }

    /// As a `pacman` atom: a plan error on a machine that is not booted.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// No lock holds a package of pacman's, so a locked machine refuses
    /// the item as it refuses a `pacman` install: an upgrade takes each
    /// package to the version pacman's databases hold that day.
    fn fetch(_resource: &Self::Resource) -> Fetch {
        Fetch::NotPinned(NotPinned::PackageOfNoLock)
    }

    /// The packages are there before lusid: the atom finds nothing
    /// waiting, or changes what is installed. It never reads as made.
    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        First::thing(Self::change(resource, state).is_none(), false)
    }

    /// Nothing undoes an upgrade: lusid takes no package back to an
    /// older version, and the atom is never made.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Wait
    }

    /// No removal comes of the type.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The packages the upgrade does not move, and `None` where it
    /// leaves none. They are beside the atom's change, and beside no
    /// change where nothing else waits, so the atom never reads as one
    /// whose machine is up to date.
    fn leaves(state: &Self::State) -> Option<Left> {
        (!state.left.is_empty()).then(|| Left::Packages(state.left.clone()))
    }

    /// One key for the machine: pacman holds one set of packages.
    fn key(_resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, NAME)
    }

    type State = PacmanUpgradeState;
    type StateError = PacmanUpgradeStateError;

    /// The probe starts `pacman-conf` and `pacman`, and `sudo`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        match error {
            PacmanUpgradeStateError::Fetch(FetchError::Command(error))
            | PacmanUpgradeStateError::Command(error)
            | PacmanUpgradeStateError::Versions(VersionsError::Pacman(
                PacmanStateError::Command(error),
            )) => error.program_not_found(),
            PacmanUpgradeStateError::Fetch(_)
            | PacmanUpgradeStateError::Versions(_)
            | PacmanUpgradeStateError::NotAList(_)
            | PacmanUpgradeStateError::NoVersion { .. }
            | PacmanUpgradeStateError::Conflicts(_) => false,
        }
    }

    /// What an upgrade would install, and what it would leave, by
    /// databases this probe fetches: a fetch into a directory of its
    /// own, under `sudo`, and then each reading ([`waits_by`]), by
    /// [`Fetched::with`]. A fetch that fails ends the probe, and nothing
    /// is read after it. The directory is removed however the readings
    /// ended. The machine's own databases are never written, and the
    /// state says that its databases were fetched by this reading.
    async fn state(
        _ctx: &mut Context,
        _resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let (waits, left) = Fetched::with(waits_by).await?;
        Ok(PacmanUpgradeState {
            waits,
            left,
            refreshed: Refreshed::ByTheReading,
        })
    }

    type Change = PacmanUpgradeChange;

    fn change(_resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        (!state.waits.is_empty()).then(|| PacmanUpgradeChange::Upgrade {
            packages: state.waits.clone(),
        })
    }

    /// One operation, of pacman's own family, so a run takes pacman's
    /// version list before it and after. Nothing is made for a package
    /// the upgrade leaves.
    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let PacmanUpgradeChange::Upgrade { packages } = change;
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Pacman(PacmanOperation::Upgrade { packages }),
        )]
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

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

    fn parsed(fields: &[(&str, Value)]) -> Result<PacmanUpgradeParams, ParseError> {
        let project = ParamsContext::new("/project", OsKind::Linux);
        PacmanUpgradeParams::parse_params(item(fields), &project).map_err(Spanned::into_inner)
    }

    fn waiting(package: &str, from: Option<&str>, to: &str) -> Waiting {
        Waiting {
            package: package.to_owned(),
            from: from.map(str::to_owned),
            to: to.to_owned(),
        }
    }

    fn left(package: &str, at: &str, waits: &str, reason: LeftReason) -> LeftPackage {
        LeftPackage {
            package: package.to_owned(),
            at: at.to_owned(),
            waits: waits.to_owned(),
            reason: Some(reason),
        }
    }

    fn versions(held: &[(&str, &str)]) -> Versions {
        held.iter()
            .map(|(package, version)| ((*package).to_owned(), (*version).to_owned()))
            .collect()
    }

    fn printed(package: &str, version: &str) -> Printed {
        Printed {
            package: package.to_owned(),
            version: version.to_owned(),
            ..Printed::default()
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// A reading of an upgrade that installs `installs` and has pacman
    /// ignore each of `replaced`, with the package that would replace
    /// it.
    fn reading(installs: &[(&str, &str)], replaced: &[(&str, &str)]) -> Reading {
        let by = |(package, by): &(&str, &str)| ((*package).to_owned(), vec![(*by).to_owned()]);
        Reading {
            installs: installs
                .iter()
                .map(|(package, version)| printed(package, version))
                .collect(),
            ignored: replaced
                .iter()
                .map(|(package, _)| (*package).to_owned())
                .collect(),
            replaced_by: replaced.iter().map(by).collect::<BTreeMap<_, _>>(),
            unmet: BTreeSet::new(),
        }
    }

    fn state(waits: Vec<Waiting>) -> PacmanUpgradeState {
        PacmanUpgradeState {
            waits,
            left: Vec::new(),
            refreshed: Refreshed::ByTheReading,
        }
    }

    /// The machine the readings were taken over: three packages, each
    /// at 1.0-1.
    fn held() -> Versions {
        versions(&[("app", "1.0-1"), ("lib-a", "1.0-1"), ("other", "1.0-1")])
    }

    /// The item takes no param, so it names no package, and makes one
    /// atom. Its key is the one word for every package pacman holds,
    /// with no scope and no aspect.
    #[test]
    fn a_pacman_upgrade_item_takes_no_param_and_makes_one_atom_of_the_key_pacman_upgrade_packages()
    {
        let params = parsed(&[]).expect("an item with no param reads");
        assert_eq!(params.to_string(), "PacmanUpgrade");
        assert_eq!(
            written_keys::<PacmanUpgrade>(params),
            ["pacman-upgrade:packages"]
        );

        // There is no upgrade of one package, and no word that fetches
        // the databases or leaves a package out.
        for named in ["package", "packages", "refresh", "ignore", "latest"] {
            let error = parsed(&[(named, Value::String("app".into()))]).expect_err("refused");
            assert!(
                matches!(&error, ParseError::UnknownField { key, .. } if key == named),
                "{error}"
            );
        }
    }

    /// Two items are one atom: they always agree.
    #[test]
    fn two_pacman_upgrade_atoms_always_agree() {
        let item = || ResourceParams::PacmanUpgrade(PacmanUpgradeParams {});
        assert_eq!(
            agreement(item(), item()),
            ["pacman-upgrade:packages agrees"]
        );
    }

    /// The probe fetches pacman's databases under `sudo`, and the
    /// upgrade runs under `sudo`: a run that covers the atom
    /// authenticates as it starts, a preview too. The atom is the
    /// machine's side, as a `pacman` atom is.
    #[test]
    fn a_pacman_upgrade_atom_is_probed_under_sudo_and_changed_under_sudo() {
        let atom = PacmanUpgradeResource {};
        let waits = vec![waiting("app", Some("1.0-1"), "1.1-1")];
        let change = PacmanUpgrade::change(&atom, &state(waits)).expect("a change");
        for operation in leaves(PacmanUpgrade::operations(change)) {
            assert!(operation.under_sudo(), "{operation}");
        }
        let atom = Resource::PacmanUpgrade(atom);
        assert_eq!(
            atom.under_sudo(),
            UnderSudo {
                probe: true,
                change: true
            }
        );
        assert!(!atom.never_as_root());
    }

    /// The state for each reading pacman gave. Nothing printed is
    /// nothing waiting. Each package of a print waits, named as pacman's
    /// version list names it, with the list's version and the version to
    /// come, in the order of the names. A package a new version depends
    /// on, which the list does not hold, is one the upgrade adds.
    #[test]
    fn the_probe_s_reading_names_each_package_that_waits_with_the_version_list_s_version_and_the_one_to_come()
     {
        let none = found(&reading(&[], &[]), &held(), &[], &[]).expect("it reads");
        assert_eq!(none, (vec![], vec![]));

        // What pacman printed, in pacman's order: `lib-b` first, since
        // `app` at 1.1-1 depends on it.
        let two = reading(
            &[("lib-b", "1.0-1"), ("app", "1.1-1"), ("other", "1.0-2")],
            &[],
        );
        let (waits, left) = found(&two, &held(), &[], &[]).expect("it reads");
        assert_eq!(
            waits,
            [
                waiting("app", Some("1.0-1"), "1.1-1"),
                waiting("lib-b", None, "1.0-1"),
                waiting("other", Some("1.0-1"), "1.0-2"),
            ]
        );
        assert_eq!(left, []);
        assert_eq!(held_back(&two, &names(&["app", "other"])), [] as [&str; 0]);
    }

    /// A package the upgrade would replace is left where it is, and
    /// named with the version it stays at and the package that waits to
    /// replace it. It is no part of the change, which names the rest.
    /// An item that leaves one and moves none is no change.
    #[test]
    fn a_package_whose_upgrade_would_replace_it_is_left_and_named_and_is_no_part_of_the_change() {
        let replaced = reading(
            &[("lib-b", "1.0-1"), ("app", "1.1-1")],
            &[("other", "newother 2.0-1")],
        );
        // `other` has a newer version of its own too, which pacman
        // names as out of date: it is left for its replacement, once.
        let out_of_date = names(&["app", "other"]);
        assert_eq!(held_back(&replaced, &out_of_date), [] as [&str; 0]);
        let other = left("other", "1.0-1", "newother 2.0-1", LeftReason::Replaced);

        let (waits, left) = found(&replaced, &held(), &[], &[]).expect("it reads");

        assert_eq!(
            waits,
            [
                waiting("app", Some("1.0-1"), "1.1-1"),
                waiting("lib-b", None, "1.0-1")
            ]
        );
        assert_eq!(left, std::slice::from_ref(&other));
        let atom = PacmanUpgradeResource {};
        let found = PacmanUpgradeState {
            left: left.clone(),
            ..state(waits)
        };
        let change = PacmanUpgrade::change(&atom, &found).expect("a change");
        assert_eq!(
            change.to_string(),
            "PacmanUpgrade::Upgrade(app 1.0-1 -> 1.1-1, lib-b added at 1.0-1)"
        );
        let leaves = Resource::PacmanUpgrade(atom.clone())
            .leaves(&crate::ResourceState::PacmanUpgrade(found));
        assert_eq!(leaves, Some(Left::Packages(vec![other.clone()])));
        assert_eq!(
            leaves.expect("one is left").to_string(),
            "not upgraded: other stays at 1.0-1, where newother 2.0-1 waits to replace it"
        );

        let only_left = PacmanUpgradeState {
            left,
            ..state(Vec::new())
        };
        assert!(PacmanUpgrade::change(&atom, &only_left).is_none());
        assert_eq!(
            PacmanUpgrade::leaves(&only_left),
            Some(Left::Packages(vec![other]))
        );
        assert_eq!(PacmanUpgrade::leaves(&state(Vec::new())), None);
    }

    /// A package `pacman.conf` has pacman ignore is out of date and in
    /// no print of the upgrade: it is left, and named with the version
    /// that waits, which a print of its own gave. A package two others
    /// would replace names both.
    #[test]
    fn a_package_pacman_conf_holds_back_is_left_and_named_with_the_version_that_waits() {
        let ignored = reading(&[("other", "1.0-2")], &[]);
        let held_names = held_back(&ignored, &names(&["app", "other"]));
        assert_eq!(held_names, ["app"]);

        let to_come = [printed("app", "1.1-1")];
        let (waits, left_there) =
            found(&ignored, &held(), &held_names, &to_come).expect("it reads");

        assert_eq!(waits, [waiting("other", Some("1.0-1"), "1.0-2")]);
        assert_eq!(
            left_there,
            [left("app", "1.0-1", "1.1-1", LeftReason::Ignored)]
        );

        let mut two = reading(&[], &[("other", "multi 1:2.0-1")]);
        let replacers = two.replaced_by.get_mut("other").expect("it is replaced");
        replacers.push("newother 2.0-1".to_owned());
        let (_, left_there) = found(&two, &held(), &held_names, &to_come).expect("it reads");
        assert_eq!(
            left_there,
            [
                left("app", "1.0-1", "1.1-1", LeftReason::Ignored),
                left(
                    "other",
                    "1.0-1",
                    "multi 1:2.0-1 or newother 2.0-1",
                    LeftReason::Replaced
                ),
            ]
        );
    }

    /// A package that is left and whose version the readings do not
    /// hold fails the probe by its name: no version is guessed.
    #[test]
    fn a_package_that_is_left_and_whose_versions_the_readings_do_not_hold_fails_the_probe_by_name()
    {
        let ignored = reading(&[], &[]);
        let no_version = found(&ignored, &held(), &names(&["app"]), &[]).expect_err("no version");
        assert_eq!(
            no_version.to_string(),
            "pacman names app as out of date, and lusid could not read both the version it is at \
             and the version that waits: the machine's packages changed while they were read. \
             Preview again"
        );
        assert!(!PacmanUpgrade::cannot_probe_yet(&no_version));

        let gone = reading(&[], &[("removed", "newother 2.0-1")]);
        let not_listed = found(&gone, &held(), &[], &[]).expect_err("not listed");
        assert!(
            matches!(&not_listed, PacmanUpgradeStateError::NoVersion { package } if package == "removed"),
            "{not_listed}"
        );
    }

    /// Nothing waiting is no change. A change names each package with
    /// both versions, in one line, is a modification, and lowers to one
    /// operation of pacman's: the run then takes pacman's version list
    /// around it.
    #[test]
    fn nothing_waiting_is_no_change_and_a_change_names_each_package_with_its_old_version_and_its_new()
     {
        let atom = PacmanUpgradeResource {};
        assert!(PacmanUpgrade::change(&atom, &state(Vec::new())).is_none());

        let waits = vec![
            waiting("app", Some("1.0-1"), "1.1-1"),
            waiting("lib-b", None, "1.0-1"),
        ];
        let change = PacmanUpgrade::change(&atom, &state(waits.clone())).expect("a change");

        assert_eq!(change.kind(), ChangeKind::Modified);
        assert_eq!(
            change.to_string(),
            "PacmanUpgrade::Upgrade(app 1.0-1 -> 1.1-1, lib-b added at 1.0-1)"
        );
        assert_eq!(
            serde_json::to_value(crate::ResourceChange::PacmanUpgrade(change.clone()))
                .expect("encode"),
            serde_json::json!({ "PacmanUpgrade": { "Upgrade": { "packages": [
                { "package": "app", "from": "1.0-1", "to": "1.1-1" },
                { "package": "lib-b", "from": null, "to": "1.0-1" },
            ] } } })
        );
        // What a stop reads to name a package that is not as approved.
        let steps = crate::ResourceChange::PacmanUpgrade(change.clone()).upgrades();
        let steps: Vec<String> = steps
            .expect("an upgrade's change names its packages")
            .iter()
            .map(|(package, step)| format!("{package} {step}"))
            .collect();
        assert_eq!(steps, ["app 1.0-1 -> 1.1-1", "lib-b added at 1.0-1"]);
        let operations = leaves(PacmanUpgrade::operations(change));
        let [Operation::Pacman(PacmanOperation::Upgrade { packages })] = &operations[..] else {
            panic!("an upgrade is one operation of pacman's: {operations:?}");
        };
        assert_eq!(*packages, waits);
        assert_eq!(
            PackageManager::of(&operations[0]),
            Some(PackageManager::Pacman)
        );
    }

    /// The state says how many packages wait and how many are left, and
    /// that its databases were fetched by the reading itself.
    #[test]
    fn the_state_says_that_its_databases_were_fetched_by_the_reading_itself() {
        let state = state(vec![waiting("app", Some("1.0-1"), "1.1-1")]);
        assert_eq!(
            state.to_string(),
            "PacmanUpgrade::Waiting(1 package(s), and 0 left where they are, by databases this reading fetched itself)"
        );
        assert_eq!(
            serde_json::to_value(&state).expect("encode")["refreshed"],
            "ByTheReading"
        );
    }

    /// The atom finds nothing waiting or changes what is installed, and
    /// never reads as made. So no removal comes of it: its undo waits,
    /// whatever its entry says.
    #[test]
    fn a_pacman_upgrade_atom_reads_as_found_or_changed_and_never_as_made_and_nothing_undoes_it() {
        let atom = PacmanUpgradeResource {};
        assert_eq!(
            PacmanUpgrade::first(&atom, &state(Vec::new())),
            First::Thing(Did::Found)
        );
        let waits = vec![waiting("app", Some("1.0-1"), "1.1-1")];
        assert_eq!(
            PacmanUpgrade::first(&atom, &state(waits)),
            First::Thing(Did::Changed)
        );

        let key = PacmanUpgrade::key(&atom, &"");
        for did in [Did::Made, Did::Changed, Did::Found] {
            let undo = PacmanUpgrade::undo(&Made {
                key: &key,
                sudo: true,
                first: First::Thing(did),
                wrote: None,
                key_file: None,
                added: &[],
            });
            assert_eq!(undo, Undo::Wait);
        }
    }

    /// On a locked machine the item is refused by name: its fetch is
    /// not pinned, since no lock holds a package of pacman's.
    #[test]
    fn a_pacman_upgrade_atom_s_fetch_is_not_pinned_since_no_lock_holds_a_package_of_pacman_s() {
        let answers = fetch_answers::<PacmanUpgrade>(PacmanUpgradeParams {});
        assert_eq!(answers, [Fetch::NotPinned(NotPinned::PackageOfNoLock)]);
    }

    #[test]
    fn a_pacman_upgrade_atom_is_a_plan_error_offline() {
        assert_eq!(
            offline_answers::<PacmanUpgrade>(PacmanUpgradeParams {}),
            [Offline::PlanError]
        );
    }

    /// Lusid's probe starts `pacman`: a machine without it is one where
    /// the atom cannot be probed yet, whichever reading finds it gone,
    /// the fetch among them. A reading that is no list is one that was
    /// made, and so is a fetch that brought no database for a
    /// repository.
    #[tokio::test]
    async fn a_pacman_upgrade_atom_cannot_be_probed_yet_where_pacman_is_not_there() {
        cannot_probe_yet_without_its_program(|error| {
            PacmanUpgrade::cannot_probe_yet(&error.into())
        })
        .await;
        cannot_probe_yet_without_its_program(|error| {
            PacmanUpgrade::cannot_probe_yet(&FetchError::Command(error).into())
        })
        .await;
        let not_fetched = FetchError::NotFetched {
            repository: "extra".to_owned(),
        };
        assert!(!PacmanUpgrade::cannot_probe_yet(&not_fetched.into()));
        cannot_probe_yet_without_its_program(|error| {
            let list = VersionsError::Pacman(PacmanStateError::Command(error));
            PacmanUpgrade::cannot_probe_yet(&list.into())
        })
        .await;
        let no_list = NotAList {
            line: " there is nothing to do".to_owned(),
        };
        assert!(!PacmanUpgrade::cannot_probe_yet(&no_list.into()));
    }
}
