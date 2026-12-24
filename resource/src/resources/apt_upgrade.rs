//! An upgrade of every package apt holds, as one item of a plan.
//!
//! The item names no package: it is one atom, `apt-upgrade:packages`,
//! whose change names each package that waits, with the version that is
//! installed and the version the upgrade installs. Nothing waiting is no
//! change. `operation/src/operations/apt/upgrade.rs` has the command.
//!
//! The probe asks apt what waits, by a simulation, and refreshes
//! nothing: its answer is as old as the lists apt has.

use std::{cmp::Ordering, fmt::Display};

use async_trait::async_trait;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::CommandError;
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::apt::{
        AptOperation,
        upgrade::{Steps, Waiting, simulated},
    },
};
use lusid_params::{DeclaredParams, ParseError, Shape, StructFields};
use lusid_system::OsKind;

use crate::{
    AtomKey, ChangeKind, Fetch, First, Made, NotPinned, Offline, ResourceChangeTrait, ResourceType,
    Undo, UndoReach,
    resources::apt::{self, AptStateError, compare_versions},
    versions::{VersionStep, VersionSteps, Versions, VersionsError},
};

/// The params of an `apt-upgrade` item: none. The item acts on every
/// package apt holds, and there is no upgrade of one package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AptUpgradeParams {}

impl DeclaredParams for AptUpgradeParams {
    const MEANS: &'static str = "Every package apt holds, upgraded to the version apt's lists hold, with `apt-get upgrade --with-new-pkgs`. It removes no package, and refreshes no list.";

    const SHAPES: &'static [Shape] = &[Shape::of(&[], &[])];

    fn parse_fields(_fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        Ok(AptUpgradeParams {})
    }
}

impl Display for AptUpgradeParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AptUpgrade")
    }
}

/// The one atom of an `apt-upgrade` item: every package apt holds is at
/// the version apt's lists hold, but one that only a larger upgrade
/// would move. It holds nothing, so two of them always agree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AptUpgradeResource {}

impl Display for AptUpgradeResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AptUpgrade")
    }
}

/// When apt's lists were last refreshed: what the probe of an upgrade
/// says of the lists it read, and the probe of a refresh
/// (`apt_refresh`) of the lists it would read again.
///
/// apt tells no such thing: no page of apt 3.0.4 gives a reading of when
/// `apt-get update` last ran. A list's `Date` is when its archive last
/// changed, and a list file's own time is the server's.
///
/// Note(cc): one variant, since apt is the one manager with an upgrade
/// item. The first manager whose own pages give a reading of its last
/// refresh adds the variant that holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Refreshed {
    /// The package manager does not tell, so the answer may be of any
    /// age.
    CannotTell,
}

/// What an upgrade would move, as apt's lists stand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AptUpgradeState {
    /// Each package that waits, in the order of the names.
    pub waits: Vec<Waiting>,
    /// How old that answer is.
    pub refreshed: Refreshed,
}

impl Display for AptUpgradeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Refreshed::CannotTell = self.refreshed;
        write!(
            f,
            "AptUpgrade::Waiting({} package(s), by apt's lists as they are: apt does not tell when they were last refreshed)",
            self.waits.len()
        )
    }
}

#[derive(Error, Debug)]
pub enum AptUpgradeStateError {
    /// The simulation could not be run, or failed.
    #[error("apt's simulated upgrade could not be run: {0}")]
    Command(#[from] CommandError),

    /// dpkg's version list, which gives each package's installed
    /// version, could not be read. The error names the list itself.
    #[error("{0}")]
    Versions(#[from] VersionsError),

    /// A line of the simulation opens as a step and reads as none.
    #[error("a line of apt's simulated upgrade could not be read: {line:?}")]
    Unread { line: String },

    /// The simulation would remove `packages`. An upgrade removes none,
    /// so lusid starts no upgrade that says it would.
    #[error(
        "apt's simulated upgrade would remove {}, and an upgrade is to remove no package, so none is offered",
        packages.join(", ")
    )]
    Removes { packages: Vec<String> },

    /// The simulation would take `packages` to an older version, as apt
    /// does for a pin above 1000 (`apt_preferences(5)`). An upgrade
    /// takes no package back, and `apt-get -y` refuses to, so lusid
    /// offers none that says it would.
    #[error(
        "apt's simulated upgrade would take {} back to an older version, and an upgrade is to take no package back, so none is offered. A pin of apt's above 1000 asks for that: `apt-cache policy <package>` shows it",
        packages.join(", ")
    )]
    TakesBack { packages: Vec<String> },

    /// The simulation names `package` under `all`, and dpkg holds that
    /// name under each architecture of `held`: lusid cannot tell which
    /// version the upgrade replaces, and shows no version it has to
    /// guess.
    #[error(
        "apt's simulated upgrade names {package}, and dpkg holds that name as {}: lusid cannot tell which the upgrade replaces, so none is offered",
        held.join(" and as ")
    )]
    Replaces { package: String, held: Vec<String> },
}

/// The version `versions`, dpkg's version list, holds `package` at,
/// `package` named with its architecture. `None` for a package the list
/// does not hold: one the upgrade adds.
///
/// A package may move between `all` and an architecture of the machine's
/// from one version to the next. So where the list holds none of that
/// name and architecture, the old version is that of the package of the
/// name the list holds under `all`, or under an architecture where the
/// new version is `all`'s. Where the list holds two such, neither is
/// taken: the reading fails by the package's name.
fn installed_at(
    versions: &Versions,
    package: &str,
) -> Result<Option<String>, AptUpgradeStateError> {
    if let Some(version) = versions.get(package) {
        return Ok(Some(version.clone()));
    }
    let Some((name, arch)) = package.rsplit_once(':') else {
        return Ok(None);
    };
    let moved: Vec<(&String, &String)> = versions
        .iter()
        .filter(|(held, _)| {
            let of_the_name = held.rsplit_once(':');
            of_the_name.is_some_and(|(held, held_arch)| {
                held == name && (arch == "all" || held_arch == "all")
            })
        })
        .collect();
    match &moved[..] {
        [] => Ok(None),
        [(_, version)] => Ok(Some((*version).clone())),
        many => Err(AptUpgradeStateError::Replaces {
            package: package.to_owned(),
            held: many.iter().map(|(held, _)| (*held).clone()).collect(),
        }),
    }
}

/// The packages that wait, read from `simulated`, what a simulated
/// upgrade printed, and `versions`, dpkg's version list: each package
/// the upgrade would unpack, with the version the list holds it at and
/// the version apt would install, in the order of the names.
///
/// The installed version is the list's, never the one apt prints in
/// brackets, which no page of apt's documents. A simulation that would
/// remove a package, or take one back to an older version, is refused:
/// an upgrade does neither.
fn waits(simulated: &str, versions: &Versions) -> Result<Vec<Waiting>, AptUpgradeStateError> {
    let Steps { installs, removes } =
        Steps::read(simulated).map_err(|line| AptUpgradeStateError::Unread { line })?;
    if !removes.is_empty() {
        return Err(AptUpgradeStateError::Removes { packages: removes });
    }
    let mut waits = Vec::new();
    for (package, to) in installs {
        let from = installed_at(versions, &package)?;
        waits.push(Waiting { package, from, to });
    }
    waits.sort_by(|one, other| one.package.cmp(&other.package));
    let takes_back: Vec<String> = waits
        .iter()
        .filter(|waiting| {
            let from = waiting.from.as_deref();
            from.is_some_and(|from| compare_versions(from, &waiting.to) == Ordering::Greater)
        })
        .map(Waiting::to_string)
        .collect();
    if !takes_back.is_empty() {
        return Err(AptUpgradeStateError::TakesBack {
            packages: takes_back,
        });
    }
    Ok(waits)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptUpgradeChange {
    /// Upgrade `packages`, each to the version it names, and no other:
    /// what an approval of the change covers. Never empty.
    Upgrade { packages: Vec<Waiting> },
}

/// One line that names every package, each with both versions. The
/// change is what an apply is held to, so the type leaves none out. A
/// surface with a bound of its own may still cut the line.
impl Display for AptUpgradeChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let AptUpgradeChange::Upgrade { packages } = self;
        let named: Vec<String> = packages.iter().map(Waiting::to_string).collect();
        write!(f, "AptUpgrade::Upgrade({})", named.join(", "))
    }
}

impl AptUpgradeChange {
    /// Each package the change names, with the version installed and
    /// the version the upgrade installs.
    pub fn steps(&self) -> VersionSteps {
        let AptUpgradeChange::Upgrade { packages } = self;
        let steps = packages.iter().map(|Waiting { package, from, to }| {
            let step = VersionStep {
                from: from.clone(),
                to: to.clone(),
            };
            (package.clone(), step)
        });
        steps.collect()
    }
}

impl ResourceChangeTrait for AptUpgradeChange {
    fn kind(&self) -> ChangeKind {
        ChangeKind::Modified
    }
}

/// What names the atom: every package apt holds.
const NAME: &str = "packages";

#[derive(Debug, Clone)]
pub struct AptUpgrade;

#[async_trait]
impl ResourceType for AptUpgrade {
    const ID: &'static str = "apt-upgrade";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = AptUpgradeParams;
    type Resource = AptUpgradeResource;

    fn resources(_params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            AptUpgradeResource {},
        )]
    }

    /// As an apt install: dpkg and apt read and write a root's own
    /// files.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    /// An upgrade takes each package to the newest version apt's lists
    /// hold, which no lock holds: on a locked machine an update is a new
    /// lock.
    fn fetch(_resource: &Self::Resource) -> Fetch {
        Fetch::NotPinned(NotPinned::Upgrade)
    }

    /// The packages are there before lusid: the atom finds nothing
    /// waiting, or changes what is installed. It never reads as made.
    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        First::thing(Self::change(resource, state).is_none(), false)
    }

    /// Nothing undoes an upgrade: lusid never takes a package back to
    /// an earlier version, and the atom is never made.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Wait
    }

    /// No removal comes of the type.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// One key for the machine: apt holds one set of packages.
    fn key(_resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, NAME)
    }

    type State = AptUpgradeState;
    type StateError = AptUpgradeStateError;

    /// The probe starts `dpkg-query` and `apt-get`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        match error {
            AptUpgradeStateError::Command(error)
            | AptUpgradeStateError::Versions(VersionsError::Apt(AptStateError::Command(error))) => {
                error.program_not_found()
            }
            AptUpgradeStateError::Versions(_)
            | AptUpgradeStateError::Unread { .. }
            | AptUpgradeStateError::Removes { .. }
            | AptUpgradeStateError::TakesBack { .. }
            | AptUpgradeStateError::Replaces { .. } => false,
        }
    }

    /// What an upgrade would move: dpkg's version list, then a
    /// simulation of the upgrade, which takes no lock and writes nothing
    /// ([`simulated`]). It runs no `apt-get update` and fetches nothing,
    /// so it reads the lists apt has, and says that apt does not tell
    /// how old those are.
    async fn state(
        _ctx: &mut Context,
        _resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let versions = apt::versions().await?;
        let said = simulated().run().await?;
        Ok(AptUpgradeState {
            waits: waits(&String::from_utf8_lossy(&said), &versions)?,
            refreshed: Refreshed::CannotTell,
        })
    }

    type Change = AptUpgradeChange;

    fn change(_resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        (!state.waits.is_empty()).then(|| AptUpgradeChange::Upgrade {
            packages: state.waits.clone(),
        })
    }

    /// One operation, of apt's own family, so a run takes dpkg's version
    /// list before it and after. No update comes with it.
    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let AptUpgradeChange::Upgrade { packages } = change;
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Apt(AptOperation::Upgrade { packages }),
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

    fn parsed(fields: &[(&str, Value)]) -> Result<AptUpgradeParams, ParseError> {
        let project = ParamsContext::new("/project", OsKind::Linux);
        AptUpgradeParams::parse_params(item(fields), &project).map_err(Spanned::into_inner)
    }

    fn waiting(package: &str, from: Option<&str>, to: &str) -> Waiting {
        Waiting {
            package: package.to_owned(),
            from: from.map(str::to_owned),
            to: to.to_owned(),
        }
    }

    fn versions(held: &[(&str, &str)]) -> Versions {
        held.iter()
            .map(|(package, version)| ((*package).to_owned(), (*version).to_owned()))
            .collect()
    }

    fn state(waits: Vec<Waiting>) -> AptUpgradeState {
        AptUpgradeState {
            waits,
            refreshed: Refreshed::CannotTell,
        }
    }

    /// The item takes no param, so it names no package, and makes one
    /// atom. Its key is the one word for every package apt holds, with
    /// no scope and no aspect, and it is the machine's side's: probed as
    /// the worker's user, and changed under `sudo`.
    #[test]
    fn an_apt_upgrade_item_takes_no_param_and_makes_one_atom_of_the_key_apt_upgrade_packages_on_the_machine_s_side()
     {
        let params = parsed(&[]).expect("an item with no param reads");
        assert_eq!(params.to_string(), "AptUpgrade");
        assert_eq!(
            written_keys::<AptUpgrade>(params.clone()),
            ["apt-upgrade:packages"]
        );
        let [atom] = &leaves(AptUpgrade::resources(params))[..] else {
            panic!("one item, one atom");
        };
        assert_eq!(
            Resource::AptUpgrade(atom.clone()).under_sudo(),
            UnderSudo {
                probe: false,
                change: true
            }
        );

        // There is no upgrade of one package.
        for named in ["package", "packages", "latest"] {
            let error = parsed(&[(named, Value::String("curl".into()))]).expect_err("refused");
            assert!(
                matches!(&error, ParseError::UnknownField { key, .. } if key == named),
                "{error}"
            );
        }
    }

    /// Two items are one atom: they always agree.
    #[test]
    fn two_apt_upgrade_atoms_always_agree() {
        let item = || ResourceParams::AptUpgrade(AptUpgradeParams {});
        assert_eq!(agreement(item(), item()), ["apt-upgrade:packages agrees"]);
    }

    /// What `apt-get -s --no-auto-remove --no-purge upgrade
    /// --with-new-pkgs` printed, with apt 3.0.4 of Debian 13, over a
    /// scratch root that holds `app`, `lib-a`, `lib-shared` and `other`
    /// at 1.0, and an archive that holds 2.0 of the first three: `app`
    /// 2.0 depends on a new package, and `lib-shared` 2.0 conflicts with
    /// `other`.
    const SIMULATED: &str = "\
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

    /// The probe's reading is a function of what the simulation printed
    /// and of dpkg's version list: each package that waits, with the
    /// version the list holds and the version apt would install, in the
    /// order of the names. A package the upgrade adds has no old
    /// version, and one apt keeps back does not wait.
    #[test]
    fn the_probe_s_reading_names_each_package_that_waits_with_the_version_list_s_version_and_the_new_one()
     {
        let held = versions(&[
            ("app:all", "1.0"),
            ("lib-a:all", "1.0"),
            ("lib-shared:all", "1.0"),
            ("other:all", "1.0"),
        ]);

        let waits = waits(SIMULATED, &held).expect("it reads");

        assert_eq!(
            waits,
            [
                waiting("app:all", Some("1.0"), "2.0"),
                waiting("lib-a:all", Some("1.0"), "2.0"),
                waiting("lib-new:all", None, "1.0"),
            ]
        );

        let nothing = "Reading package lists...\nCalculating upgrade...\n\
                       0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.\n";
        assert_eq!(super::waits(nothing, &held).expect("it reads"), []);
    }

    /// The old version is the version list's, whatever apt prints in the
    /// brackets of its line. A package that moves between `all` and the
    /// machine's architecture is found under its name, and one of two
    /// architectures is not guessed at.
    #[test]
    fn a_waiting_package_s_old_version_is_the_version_list_s_and_never_the_one_apt_prints_in_brackets()
     {
        let held = versions(&[
            ("curl:amd64", "8.14.1-1"),
            ("libc6:amd64", "2.41-11"),
            ("libc6:i386", "2.41-12"),
            ("tool:all", "1.0"),
        ]);
        let simulated = "\
Inst curl [0.0-bracket] (8.14.1-2 Debian:13.1/stable [amd64])
Inst libc6:i386 [2.41-12] (2.41-13 Debian:13.1/stable [i386])
Inst tool [1.0] (2.0 localhost [amd64])
Inst libc6-doc (2.41-13 localhost [all])
";

        let waits = waits(simulated, &held).expect("it reads");

        assert_eq!(
            waits,
            [
                waiting("curl:amd64", Some("8.14.1-1"), "8.14.1-2"),
                waiting("libc6-doc:all", None, "2.41-13"),
                waiting("libc6:i386", Some("2.41-12"), "2.41-13"),
                waiting("tool:amd64", Some("1.0"), "2.0"),
            ]
        );
        // A package that comes to `all`, held under two architectures:
        // neither is taken for its old version, and the package is not
        // read as one the upgrade adds. The probe fails by its name.
        let to_all = "Inst libc6 [2.41-11] (2.42-1 localhost [all])\n";
        let error = super::waits(to_all, &held).expect_err("two packages of the name are held");
        assert_eq!(
            error.to_string(),
            "apt's simulated upgrade names libc6:all, and dpkg holds that name as libc6:amd64 \
             and as libc6:i386: lusid cannot tell which the upgrade replaces, so none is offered"
        );
    }

    /// A simulation that would remove a package fails the probe by the
    /// package's name. So does one that would take a package back to an
    /// older version, as a pin above 1000 asks, and a step that cannot
    /// be read: no change is offered of any.
    #[test]
    fn a_simulated_upgrade_that_would_remove_a_package_or_take_one_back_or_that_cannot_be_read_fails_the_probe_by_name()
     {
        let held = versions(&[("lib-a:all", "1.0")]);
        let removes = "Remv lib-a [1.0]\nInst lib-shared [1.0] (2.0 localhost [all])\n";
        let error = waits(removes, &held).expect_err("the probe fails");
        assert_eq!(
            error.to_string(),
            "apt's simulated upgrade would remove lib-a, and an upgrade is to remove no package, so none is offered"
        );
        assert!(!AptUpgrade::cannot_probe_yet(&error));

        // Read off apt 3.0.4, with `lib-a` pinned to 0.5 at 1001.
        let takes_back =
            "Inst lib-a [1.0] (0.5 localhost [all])\nConf lib-a (0.5 localhost [all])\n";
        let error = waits(takes_back, &held).expect_err("the probe fails");
        assert_eq!(
            error.to_string(),
            "apt's simulated upgrade would take lib-a:all 1.0 -> 0.5 back to an older version, and an upgrade is to take no package back, so none is offered. A pin of apt's above 1000 asks for that: `apt-cache policy <package>` shows it"
        );
        assert!(!AptUpgrade::cannot_probe_yet(&error));

        let error = waits("Inst lib-a\n", &held).expect_err("the probe fails");
        assert_eq!(
            error.to_string(),
            "a line of apt's simulated upgrade could not be read: \"Inst lib-a\""
        );
        assert!(!AptUpgrade::cannot_probe_yet(&error));
    }

    /// Nothing waiting is no change. A change names each package with
    /// both versions, in one line, is a modification, and lowers to one
    /// operation of apt's, with no update: the run then takes dpkg's
    /// version list around it.
    #[test]
    fn nothing_waiting_is_no_change_and_a_change_names_each_package_with_its_old_version_and_its_new()
     {
        let atom = AptUpgradeResource {};
        assert!(AptUpgrade::change(&atom, &state(Vec::new())).is_none());

        let waits = vec![
            waiting("app:all", Some("1.0"), "2.0"),
            waiting("lib-new:all", None, "1.0"),
        ];
        let change = AptUpgrade::change(&atom, &state(waits.clone())).expect("a change");

        assert_eq!(change.kind(), ChangeKind::Modified);
        assert_eq!(
            change.to_string(),
            "AptUpgrade::Upgrade(app:all 1.0 -> 2.0, lib-new:all added at 1.0)"
        );
        assert_eq!(
            serde_json::to_value(crate::ResourceChange::AptUpgrade(change.clone()))
                .expect("encode"),
            serde_json::json!({ "AptUpgrade": { "Upgrade": { "packages": [
                { "package": "app:all", "from": "1.0", "to": "2.0" },
                { "package": "lib-new:all", "from": null, "to": "1.0" },
            ] } } })
        );
        // What a stop reads to name a package that is not as approved.
        let steps = crate::ResourceChange::AptUpgrade(change.clone()).upgrades();
        let steps: Vec<String> = steps
            .expect("an upgrade's change names its packages")
            .iter()
            .map(|(package, step)| format!("{package} {step}"))
            .collect();
        assert_eq!(steps, ["app:all 1.0 -> 2.0", "lib-new:all added at 1.0"]);
        let operations = leaves(AptUpgrade::operations(change));
        let [Operation::Apt(AptOperation::Upgrade { packages })] = &operations[..] else {
            panic!("an upgrade is one operation of apt's: {operations:?}");
        };
        assert_eq!(*packages, waits);
        assert_eq!(
            PackageManager::of(&operations[0]),
            Some(PackageManager::Apt)
        );
    }

    /// The state says how many packages wait, and that apt does not tell
    /// how old its lists are.
    #[test]
    fn the_state_says_that_apt_does_not_tell_how_old_its_answer_is() {
        let state = state(vec![waiting("app:all", Some("1.0"), "2.0")]);
        assert_eq!(
            state.to_string(),
            "AptUpgrade::Waiting(1 package(s), by apt's lists as they are: apt does not tell when they were last refreshed)"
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
    fn an_apt_upgrade_atom_reads_as_found_or_changed_and_never_as_made_and_nothing_undoes_it() {
        let atom = AptUpgradeResource {};
        assert_eq!(
            AptUpgrade::first(&atom, &state(Vec::new())),
            First::Thing(Did::Found)
        );
        let waits = vec![waiting("lib-new:all", None, "1.0")];
        assert_eq!(
            AptUpgrade::first(&atom, &state(waits)),
            First::Thing(Did::Changed)
        );

        let key = AptUpgrade::key(&atom, &"");
        for did in [Did::Made, Did::Changed, Did::Found] {
            let undo = AptUpgrade::undo(&Made {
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
    /// not pinned, and the refusal says that an update there is a new
    /// lock.
    #[test]
    fn an_apt_upgrade_atom_s_fetch_is_not_pinned_since_an_update_of_a_locked_machine_is_a_new_lock()
    {
        let answers = fetch_answers::<AptUpgrade>(AptUpgradeParams {});
        assert_eq!(answers, [Fetch::NotPinned(NotPinned::Upgrade)]);
        let said = NotPinned::Upgrade.to_string();
        assert!(
            said.starts_with("an upgrade takes each package to the newest version"),
            "{said}"
        );
        assert!(said.contains("is a new lock"), "{said}");
        assert!(said.contains("--write-lock"), "{said}");
    }

    #[test]
    fn an_apt_upgrade_atom_applies_offline_as_on_a_live_machine() {
        assert_eq!(
            offline_answers::<AptUpgrade>(AptUpgradeParams {}),
            [Offline::AsLive]
        );
    }

    #[tokio::test]
    async fn an_apt_upgrade_atom_cannot_be_probed_yet_where_dpkg_query_or_apt_get_is_not_there() {
        cannot_probe_yet_without_its_program(|error| AptUpgrade::cannot_probe_yet(&error.into()))
            .await;
        cannot_probe_yet_without_its_program(|error| {
            let list = VersionsError::Apt(AptStateError::Command(error));
            AptUpgrade::cannot_probe_yet(&list.into())
        })
        .await;
        // A list that names a package twice is a list that was read.
        let twice = VersionsError::Twice {
            manager: PackageManager::Apt,
            package: "curl:amd64".into(),
        };
        assert!(!AptUpgrade::cannot_probe_yet(&twice.into()));
    }
}
