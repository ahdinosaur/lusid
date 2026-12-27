//! An upgrade of every package winget holds in one scope, as one item
//! of a plan for a Windows machine.
//!
//! The item names no package: it is one atom, `winget-upgrade:packages`
//! for the machine's packages and `winget-upgrade@user:packages` for
//! the run's user's own, whose change names each package that waits,
//! with the version that is installed and the version the upgrade
//! installs. Nothing waiting is no change. The item's mark says the
//! scope, as a `winget` item's does.
//!
//! No verb of winget v1.30.320 prints the version an upgrade would
//! install as data: `winget upgrade` prints a table, and the package
//! resource says whether a package waits and not for which version. So
//! the probe is four readings, each of data, read in
//! `microsoft/winget-cli` at v1.30.320 and on two Windows 11 machines
//! on 2026-12-25:
//!
//! 1. winget's version list ([`winget::versions`]): each installed
//!    package of winget's own source, with the version winget names it
//!    at.
//! 2. winget's own copy of its source's index ([`index`]): the
//!    newest version the source holds of each of those packages. A
//!    package whose newest version is the installed one's text is not
//!    asked about again.
//! 3. For each package left, the `--get` of winget's package resource
//!    (`get` in `operation/src/operations/winget.rs`): whether winget
//!    itself finds an upgrade for it, with the machine's pins and the
//!    installers that fit the machine counted. Lusid compares no two
//!    versions of winget's: the order is winget's own.
//! 4. For each package that waits, how `winget list` exits in the
//!    item's scope ([`winget::installed_in`]): whether the package is
//!    that scope's.
//!
//! On both machines the packages this named, in each scope, were the
//! packages `winget upgrade --source winget --scope <scope>` listed,
//! each at the version its table gave as available.
//!
//! The version a change names is the newest one of the index, which is
//! what winget's own table names where no pin holds a package
//! (`ReportListResult` in
//! `src/AppInstallerCLICore/Workflows/WorkflowBase.cpp`, line 1119). It
//! is not always the version winget would take: where a pin of the
//! machine's or the lack of an installer for the machine holds the
//! newest back and an older one is still an upgrade, winget would take
//! the older. The operation names the version it was shown, so such an
//! upgrade fails by winget's words with nothing installed, and never
//! comes to a version nobody saw.
//!
//! A pin of the machine's is read by winget alone. The resource's
//! answer counts every pin, a plain one, one that blocks and one that
//! holds a package to a range of versions (`EvaluatePinnedStateForVersion`
//! in `src/AppInstallerRepositoryCore/PinningData.cpp`, under
//! `PinBehavior::ConsiderPins`), so a package whose every newer version
//! a pin holds back reads as not waiting, and is not named: no reading
//! gives a pin as data. Read in winget's source, and on one machine: two
//! packaged apps that waited there were named by a preview until a test
//! gave each a plain pin, and by none while the pins stood.
//!
//! Note(cc): four kinds of package the item names differ from what
//! `winget upgrade --all` would do, and a fifth is named twice:
//!
//! - one whose manifest asks to be named for an upgrade
//!   (`RequireExplicitUpgrade`), which winget lists apart and `--all`
//!   leaves. Lusid names each package, so winget upgrades it. Read in
//!   winget's source, on no machine.
//! - one whose manifest refuses an upgrade (`UpgradeBehavior: deny`):
//!   winget's answer says it waits, and winget refuses the upgrade on
//!   every run, with nothing installed (`EnsureSupportForInstall` in
//!   `src/AppInstallerCLICore/Workflows/InstallFlow.cpp`, line 703).
//!   A machine gave one as waiting, `MSYS2.MSYS2`, whose manifest says
//!   both this and the line above. The operation then fails by that
//!   package, with every other package upgraded.
//! - one a pin holds to a range of versions, where a version inside
//!   the range is an upgrade: winget says it waits, the change names
//!   the newest version of the index, which is outside the range, and
//!   winget refuses that version on every run, with nothing installed
//!   (`GetManifestWithVersionFromPackage` in `WorkflowBase.cpp`, line
//!   1440). The operation then fails by that package, with every other
//!   package upgraded. Read in winget's source, on no machine.
//! - one whose installer names no scope in its manifest, and is no
//!   packaged app, portable program or font: winget's answer takes
//!   such an installer for one that fits, and a `winget upgrade` told
//!   `--scope` refuses it (`ScopeComparator::IsApplicable` in
//!   `src/AppInstallerCommonCore/Manifest/ManifestComparator.cpp`). So
//!   the change names it, and its upgrade fails on every run with
//!   nothing installed, as the pinned one's does. Each package that
//!   waited on the two machines names its scope. Read in winget's
//!   source, on no machine. Trigger: the first such package, to weigh
//!   an upgrade with no `--scope`, which winget holds to the scope the
//!   package is installed in (`InstalledScopeFilter` beside it).
//! - one installed in both scopes, of which winget's list gives the
//!   higher version alone. A packaged app (MSIX) is the user's own,
//!   and one provisioned for every user is the machine's too where
//!   winget can list the provisioned packages (`FindProvisionedPackages`
//!   in `src/AppInstallerRepositoryCore/Microsoft/PredefinedInstalledSourceFactory.cpp`):
//!   an administrator's session listed `Microsoft.Teams` in both
//!   scopes, and a standard user's in the user's alone. So the
//!   machine's item names it in an administrator's run, and a user's
//!   item in that user's.
//!
//! winget keeps its pins in a SQLite file of its own, `pinning.db`
//! (`PinningIndex::OpenIfExists`, called in `PinningData.cpp`). Reading
//! it would name a pinned package as left, and would have lusid hold a
//! version to a range, which is to order two versions of winget's.
//! Trigger: the first machine that holds a pin. One machine has held
//! two for some minutes, a test's own, and its `pinning.db` was not
//! read: whether that fires the trigger is open. What a manifest asks
//! is in no file the machine keeps: `winget pin list` prints a table.
//! Trigger for the whole reading: a release of winget that prints what
//! waits as data, which is the trigger of [`index`] too.
//!
//! An upgrade may bring a package no change names: winget installs
//! what a new version depends on first. And winget may do more to a
//! package than install its new version: it uninstalls the old one
//! first where the manifest says so, and it only stages a packaged app
//! that is in use. `upgrade` in `operation/src/operations/winget.rs`
//! has each. The run's two version lists hold what came of it.
//!
//! The probe refreshes nothing by lusid's own doing, and winget may:
//! each `winget` that uses the source looks for a newer index first
//! where its copy and its last look for one are both older than
//! `source.autoUpdateIntervalInMinutes`, 15 by default
//! (`doc/Settings.md`). It installs and removes nothing.
//! What it writes is winget's own: its log, its copy of the index, and
//! in its cache under the user's temporary directory the files it
//! fetches of each package it lists or is asked about.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
};

use async_trait::async_trait;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_operation::{
    LeftPackage, Operation, Waiting,
    operations::winget::{Package, WingetOperation, WingetScope, get, get_asks},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use lusid_system::OsKind;

use crate::{
    AtomKey, ChangeKind, Fetch, First, Left, Made, NotPinned, Offline, ResourceChangeTrait,
    ResourceType, Scope, Undo, UndoReach,
    resources::winget::{self, AskError, WingetState, WingetStateError, WingetVersionsError},
    versions::{Refreshed, VersionStep, VersionSteps, Versions, VersionsError},
};

pub mod index;

use self::index::WingetIndexError;

/// The params of a `winget-upgrade` item: no package. The item acts on
/// every package winget holds in one scope, and there is no upgrade of
/// one package.
///
/// The item's mark says the scope, as a `winget` item's does: an item
/// marked `sudo: true` upgrades the machine's packages, and any other
/// the run's user's own. So a machine with two accounts has an item for
/// the machine and one for each user, each applied by that side's run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WingetUpgradeParams {
    pub scope: WingetScope,
}

impl DeclaredParams for WingetUpgradeParams {
    const MEANS: &'static str = "Every package winget holds in one scope on a Windows machine, from winget's community source, upgraded to the newest version that source holds, each with a `winget upgrade` that names its version. It leaves a package whose installed version winget cannot tell.";

    const SHAPES: &'static [Shape] = &[Shape::of(
        &[],
        &[Param::new(
            "sudo",
            Kind::Boolean,
            "True to upgrade the machine's packages, installed for every user, which an administrator's run applies. False, or left out, to upgrade the packages of the run's user's own.",
        )],
    )];

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let sudo = fields.optional_bool("sudo")?.unwrap_or(false);
        let scope = WingetScope::of_sudo(sudo);
        Ok(WingetUpgradeParams { scope })
    }
}

impl Display for WingetUpgradeParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WingetUpgrade(scope = {})", self.scope.word())
    }
}

/// The one atom of a `winget-upgrade` item: every package winget holds
/// in `scope` is at the newest version winget's source holds, but one
/// whose installed version winget cannot tell. Two of one scope always
/// agree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WingetUpgradeResource {
    pub scope: WingetScope,
}

impl WingetUpgradeResource {
    /// Whether the atom is the machine's side's, which an item marks
    /// with `sudo: true`: where it upgrades the machine's packages.
    pub fn sudo(&self) -> bool {
        self.scope.is_the_machine_s()
    }
}

impl Display for WingetUpgradeResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WingetUpgrade(scope = {})", self.scope.word())
    }
}

/// What an upgrade would move in one scope, as winget's copy of its
/// source's index stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WingetUpgradeState {
    /// Each package that waits, in the order of the ids.
    pub waits: Vec<Waiting>,
    /// Each package the upgrade leaves where it is, though winget finds
    /// an upgrade for it: winget cannot tell its installed version. In
    /// the order of the ids.
    pub left: Vec<LeftPackage>,
    /// How old that answer is.
    pub refreshed: Refreshed,
}

impl Display for WingetUpgradeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let by = match self.refreshed {
            Refreshed::CannotTell => {
                "by winget's copy of its source's index as it is: winget does not tell when it last fetched it"
            }
            Refreshed::ByTheReading => "by an index this reading fetched itself",
        };
        write!(
            f,
            "WingetUpgrade::Waiting({} package(s), and {} left where they are at a version winget cannot tell, {by})",
            self.waits.len(),
            self.left.len()
        )
    }
}

#[derive(Error, Debug)]
pub enum WingetUpgradeStateError {
    /// winget's version list, which gives each package's installed
    /// version, could not be read. The error names the list itself.
    #[error("{0}")]
    Versions(#[from] VersionsError),

    /// winget's copy of its source's index, which gives each package's
    /// newest version, could not be read.
    #[error("winget's copy of its source's index could not be read: {0}")]
    Index(#[from] WingetIndexError),

    /// winget's version list names a package by an id that begins with
    /// `-`, which a `winget` would read as one of its own words. No id
    /// a machine gave does.
    #[error(
        "winget's version list names a package by an id that begins with `-`, {id}: lusid \
         hands winget no such id, so no upgrade is offered"
    )]
    NoId { id: String },

    /// The index names a newest version that begins with `-`, which a
    /// `winget upgrade` would read as one of its own words. No version
    /// a machine gave does.
    #[error(
        "winget's source names {id} at a newest version that begins with `-`, {version}: \
         lusid hands winget no such version, so no upgrade is offered"
    )]
    NoVersion { id: String, version: String },

    /// `winget dscv3 package --get` could not be started, ended as one
    /// to start again at each of its starts, or ran and failed.
    #[error(
        "winget did not say whether an upgrade waits for {id} (`winget dscv3 package --get`): {error}"
    )]
    Get {
        id: String,
        #[source]
        error: AskError,
    },

    /// What `winget dscv3 package --get` printed is no JSON object that
    /// says whether the package is there.
    #[error("winget's answer about {id} is no package as its resource gives one: {said}: {error}")]
    Got {
        id: String,
        said: String,
        #[source]
        error: serde_json::Error,
    },

    /// winget answered about another package than the one it was asked.
    #[error("winget was asked about {id} and answered about {answered}: {said}")]
    Another {
        id: String,
        answered: String,
        said: String,
    },

    /// winget's answer names the package as installed and says nothing
    /// of whether an upgrade waits.
    #[error(
        "winget's answer about {id} does not say whether an upgrade waits (no `useLatest`): {said}"
    )]
    NoAnswer { id: String, said: String },

    /// winget's version list holds the package, and its answer names no
    /// one installed package of that id.
    #[error(
        "winget's version list holds {id}, and winget's answer about it names no one installed \
         package, so lusid cannot tell whether an upgrade waits for it: {said}"
    )]
    NotThere { id: String, said: String },

    /// `winget list` could not say whether a package that waits is of
    /// the item's scope.
    #[error("winget did not say whose a package that waits is: {0}")]
    Listing(#[from] WingetStateError),
}

/// How winget writes a version it cannot tell: `Unknown`
/// (`s_Version_Part_Unknown` in `src/AppInstallerSharedLib/Versions.cpp`
/// of `microsoft/winget-cli` v1.30.320). winget sorts it under every
/// other version, so it finds an upgrade for such a package always, and
/// `winget upgrade --all` leaves it unless told `--include-unknown`.
/// Read in winget's source: no machine gave one.
///
/// Note(cc): the list's version is compared whole. An id winget lists
/// on two lines, at `Unknown` and at another version, holds both with
/// a space between (`read_versions`), is not this text, and so reads
/// as waiting and not as left. Trigger: a machine that lists one so.
const UNKNOWN: &str = "Unknown";

/// One installed package whose newest version in winget's source is
/// another text than the installed one's: a package an upgrade may wait
/// for, which winget is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Behind {
    /// The package's id in winget's source, as the version list names
    /// it.
    id: String,
    /// The version the list holds it at.
    at: String,
    /// The newest version the index holds of it.
    newest: String,
}

/// The packages of `versions`, winget's version list, whose newest
/// version in `newest`, read from the index, is another text than the
/// installed one's, in the order of the ids.
///
/// The two are compared as texts and in no order: the newest may be the
/// older, as where a package was installed from a newer release than
/// the source holds, and it may be the same version written another
/// way, as a machine gave `2.7.2.0` beside `2.7.2`. So this names the
/// packages to ask winget about, and never the packages that wait. A
/// package the index does not hold is not asked about.
///
/// An id or a newest version that begins with `-` fails the reading by
/// name: each goes onto a `winget`'s command line, after `--id` and
/// after `--version`.
fn behind(
    versions: &Versions,
    newest: &BTreeMap<String, String>,
) -> Result<Vec<Behind>, WingetUpgradeStateError> {
    let mut behind = Vec::new();
    for (id, at) in versions {
        let Some(newest) = newest.get(id).filter(|newest| *newest != at) else {
            continue;
        };
        let (id, at, newest) = (id.clone(), at.clone(), newest.clone());
        if id.starts_with('-') {
            return Err(WingetUpgradeStateError::NoId { id });
        }
        if newest.starts_with('-') {
            let version = newest;
            return Err(WingetUpgradeStateError::NoVersion { id, version });
        }
        behind.push(Behind { id, at, newest });
    }
    Ok(behind)
}

/// What `winget dscv3 package --get` prints: one JSON object, as the
/// package resource winget ships for Microsoft's DSC gives a package
/// (`PackageFunctionData::Get` in
/// `src/AppInstallerCLICore/Commands/DscPackageResource.cpp` of
/// `microsoft/winget-cli` v1.30.320). Every other key is passed over,
/// the version among them: the installed version is the list's.
#[derive(Debug, Deserialize)]
struct Got {
    /// Whether winget matches an installed program to the package.
    #[serde(rename = "_exist")]
    exist: bool,
    /// The package's id, as it was asked for.
    id: String,
    /// `false` where winget finds an upgrade for the package, and left
    /// out where the package is not installed.
    #[serde(rename = "useLatest")]
    use_latest: Option<bool>,
}

/// Whether an upgrade waits for the package `id`, read from what
/// `winget dscv3 package --get` printed about it ([`Got`]).
///
/// It waits where winget says the package is installed and not at the
/// latest version it could come to: a version of the source that is
/// newer than the installed one, that no pin of the machine's holds
/// back and that has an installer for the machine.
///
/// An answer that is no such object, that is about another package, or
/// that names an installed package and does not say fails the reading.
/// So does one that says the package is not there: winget answers so
/// where it matches no installed program to the id, and where it
/// matches more than one (line 146 of the resource's file), and the
/// version list has just held the package. Neither reads as a package
/// no upgrade waits for.
///
/// Note(cc): a machine that holds one id as two installed programs
/// winget does not fold into one, which no machine gave, would fail
/// every probe of the item here. Trigger: such a machine, read first
/// for what `winget upgrade` does there.
fn waits(id: &str, stdout: &[u8]) -> Result<bool, WingetUpgradeStateError> {
    let said = || String::from_utf8_lossy(stdout).trim().to_owned();
    let got: Got = serde_json::from_slice(stdout).map_err(|error| {
        let (id, said) = (id.to_owned(), said());
        WingetUpgradeStateError::Got { id, said, error }
    })?;
    if got.id != id {
        let (id, answered, said) = (id.to_owned(), got.id, said());
        return Err(WingetUpgradeStateError::Another { id, answered, said });
    }
    let (id, said) = (id.to_owned(), said());
    match (got.exist, got.use_latest) {
        (false, _) => Err(WingetUpgradeStateError::NotThere { id, said }),
        (true, Some(use_latest)) => Ok(!use_latest),
        (true, None) => Err(WingetUpgradeStateError::NoAnswer { id, said }),
    }
}

/// The packages of `behind` an upgrade of `scope` holds: each that
/// winget finds an upgrade for, by `waits`, and that is installed in
/// `scope`, by `installed`, in the order given. A package of the other
/// scope is the other scope's item's, and is asked about no further.
///
/// The two answers are handed in, so that the probe asks winget and a
/// test answers from what a machine gave, and both make this selection.
async fn held<Waits, Installed>(
    behind: Vec<Behind>,
    scope: WingetScope,
    waits: Waits,
    installed: Installed,
) -> Result<Vec<Behind>, WingetUpgradeStateError>
where
    Waits: AsyncFn(&str) -> Result<bool, WingetUpgradeStateError>,
    Installed: AsyncFn(&Package) -> Result<WingetState, WingetUpgradeStateError>,
{
    let mut held = Vec::new();
    for package in behind {
        if !waits(&package.id).await? {
            continue;
        }
        let id = package.id.clone();
        if installed(&Package { id, scope }).await? == WingetState::Installed {
            held.push(package);
        }
    }
    Ok(held)
}

/// The packages that wait and the packages the upgrade leaves, of
/// `held`: the packages of the item's scope that winget finds an
/// upgrade for, each with the version the list holds it at and the
/// newest version of the index, in the order of the ids. A package
/// whose installed version winget cannot tell ([`UNKNOWN`]) is left,
/// and every other waits.
fn sorted(mut held: Vec<Behind>) -> (Vec<Waiting>, Vec<LeftPackage>) {
    held.sort_by(|one, other| one.id.cmp(&other.id));
    let mut waits = Vec::new();
    let mut left = Vec::new();
    for Behind { id, at, newest } in held {
        match at == UNKNOWN {
            true => left.push(LeftPackage {
                package: id,
                at,
                waits: newest,
                reason: None,
            }),
            false => waits.push(Waiting {
                package: id,
                from: Some(at),
                to: newest,
            }),
        }
    }
    (waits, left)
}

/// What an upgrade of `scope`'s packages would move, and what it would
/// leave, by the four readings the module's doc names, in their order.
/// Each `winget` it starts lists or answers, and installs and removes
/// nothing. winget is asked about one package at a time, so the probe
/// takes about half a second for each installed package whose newest
/// version is another text than its own.
async fn probe(scope: WingetScope) -> Result<WingetUpgradeState, WingetUpgradeStateError> {
    let versions = winget::versions().await?;
    let ids: BTreeSet<String> = versions.keys().cloned().collect();
    let newest = index::newest(&ids).await?;
    let asked = async |id: &str| {
        let got = winget::answer(&mut get(), &get_asks(id)).await;
        let got = got.map_err(|error| {
            let id = id.to_owned();
            WingetUpgradeStateError::Get { id, error }
        })?;
        waits(id, &got)
    };
    let listed = async |package: &Package| Ok(winget::installed_in(package).await?);
    let held = held(behind(&versions, &newest)?, scope, asked, listed).await?;
    let (waits, left) = sorted(held);
    Ok(WingetUpgradeState {
        waits,
        left,
        refreshed: Refreshed::CannotTell,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WingetUpgradeChange {
    /// Upgrade `packages`, each a package of `scope`, to the version it
    /// names, and no other: what an approval of the change covers.
    /// Never empty.
    Upgrade {
        scope: WingetScope,
        packages: Vec<Waiting>,
    },
}

/// One line that names every package, each with both versions. The
/// change is what an apply is held to, so the type leaves none out. A
/// surface with a bound of its own may still cut the line.
impl Display for WingetUpgradeChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let WingetUpgradeChange::Upgrade { scope, packages } = self;
        let named: Vec<String> = packages.iter().map(Waiting::to_string).collect();
        let (scope, named) = (scope.word(), named.join(", "));
        write!(f, "WingetUpgrade::Upgrade(scope = {scope}, {named})")
    }
}

impl WingetUpgradeChange {
    /// Each package the change names, with the version installed and
    /// the version the upgrade installs.
    pub fn steps(&self) -> VersionSteps {
        let WingetUpgradeChange::Upgrade { packages, .. } = self;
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

impl ResourceChangeTrait for WingetUpgradeChange {
    fn kind(&self) -> ChangeKind {
        ChangeKind::Modified
    }
}

/// What names the atom: every package winget holds in the key's scope.
const NAME: &str = "packages";

#[derive(Debug, Clone)]
pub struct WingetUpgrade;

#[async_trait]
impl ResourceType for WingetUpgrade {
    const ID: &'static str = "winget-upgrade";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Windows];

    type Params = WingetUpgradeParams;
    type Resource = WingetUpgradeResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let WingetUpgradeParams { scope } = params;
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            WingetUpgradeResource { scope },
        )]
    }

    /// As a `winget` atom: `winget` runs on a booted Windows, in a
    /// session of a person who has signed in to it.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// No lock holds a winget package, so a locked machine refuses the
    /// item as it refuses a `winget` install: an upgrade takes each
    /// package to the version the source serves that day.
    fn fetch(_resource: &Self::Resource) -> Fetch {
        Fetch::NotPinned(NotPinned::PackageOfNoLock)
    }

    /// The packages are there before lusid: the atom finds nothing
    /// waiting, or changes what is installed. It never reads as made.
    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        First::thing(Self::change(resource, state).is_none(), false)
    }

    /// Nothing undoes an upgrade: lusid installs no older version of a
    /// package, and the atom is never made.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Wait
    }

    /// No removal comes of the type.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The packages the upgrade does not move, and `None` where it
    /// leaves none: each one whose installed version winget cannot
    /// tell. They are beside the atom's change, and beside no change
    /// where nothing else waits, so the atom never reads as one whose
    /// machine is up to date.
    fn leaves(state: &Self::State) -> Option<Left> {
        (!state.left.is_empty()).then(|| Left::Packages(state.left.clone()))
    }

    /// One key for each scope, as a `winget` atom's key holds its
    /// scope: the machine's packages and a user's own are two things on
    /// one machine, and each side's run upgrades its own.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, NAME).in_scope(Scope::of_user(!resource.scope.is_the_machine_s()))
    }

    type State = WingetUpgradeState;
    type StateError = WingetUpgradeStateError;

    /// The probe starts `winget`, which lusid does not install: on a
    /// machine without it the atom cannot be probed yet. Its first
    /// `winget` is the version list's, so that is the one read here.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(
            error,
            WingetUpgradeStateError::Versions(VersionsError::Winget(
                WingetVersionsError::Command(error)
            )) if error.program_not_found()
        )
    }

    /// What an upgrade of the atom's scope would move, and what it
    /// would leave ([`probe`]). It installs and removes nothing, and
    /// what it writes is winget's own and nothing a plan manages.
    ///
    /// Note(cc): no test of the suite holds that the probe leaves the
    /// machine's packages as they were, since the suite installs none:
    /// on a Windows machine it runs the probe over the machine's own
    /// winget (`windows_tests`). The check is by hand, on a Windows
    /// machine: winget's own list of what is installed, before a
    /// preview and after. Trigger: a suite with a source of its own to
    /// install from.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        probe(resource.scope).await
    }

    type Change = WingetUpgradeChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        (!state.waits.is_empty()).then(|| WingetUpgradeChange::Upgrade {
            scope: resource.scope,
            packages: state.waits.clone(),
        })
    }

    /// One operation, of winget's own family, so a run takes winget's
    /// version list before it and after. Nothing is made for a package
    /// the upgrade leaves.
    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let WingetUpgradeChange::Upgrade { scope, packages } = change;
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Winget(WingetOperation::Upgrade { scope, packages }),
        )]
    }
}

/// What a Windows 11 machine with winget v1.30.320 gave on 2026-12-25,
/// in a standard user's session over SSH, to each reading of the probe.
/// Its own `winget upgrade --source winget` listed, at the same
/// versions, `Microsoft.Teams` and `Microsoft.WindowsTerminal` for
/// `--scope user`, and the two `Microsoft.VCRedist` packages for
/// `--scope machine`.
#[cfg(test)]
mod a_machine_gave {
    use super::*;

    /// winget's version list: what `winget dscv3 package --export`
    /// printed, each line ended by a carriage return and a line feed.
    #[rustfmt::skip]
    pub(super) const EXPORTED: &str = concat!(
        r#"{"id":"Git.Git","source":"winget","version":"2.56.1.2"}"#, "\r\n",
        r#"{"id":"GitHub.cli","source":"winget","version":"2.108.0"}"#, "\r\n",
        r#"{"id":"Microsoft.365Copilot","source":"winget","version":"159.0.4402.78"}"#, "\r\n",
        r#"{"id":"Microsoft.AppInstaller","source":"winget","version":"1.30.319.0"}"#, "\r\n",
        r#"{"id":"Microsoft.DotNet.Native.Runtime","source":"winget","version":"2.2.28604.0"}"#, "\r\n",
        r#"{"id":"Microsoft.Edge","source":"winget","version":"159.0.4402.78"}"#, "\r\n",
        r#"{"id":"Microsoft.OneDrive","source":"winget","version":"26.228.1122.0005"}"#, "\r\n",
        r#"{"id":"Microsoft.Outlook","source":"winget","version":"1.2026.1201.200"}"#, "\r\n",
        r#"{"id":"Microsoft.Teams","source":"winget","version":"26304.1215.5447.8183"}"#, "\r\n",
        r#"{"id":"Microsoft.UI.Xaml.2.8","source":"winget","version":"8.2511.26001.0"}"#, "\r\n",
        r#"{"id":"Microsoft.VCLibs.14","source":"winget","version":"14.0.33519.0"}"#, "\r\n",
        r#"{"id":"Microsoft.VCLibs.Desktop.14","source":"winget","version":"14.0.33728.0"}"#, "\r\n",
        r#"{"id":"Microsoft.VCRedist.2015+.x64","source":"winget","version":"14.44.35211.0"}"#, "\r\n",
        r#"{"id":"Microsoft.VCRedist.2015+.x86","source":"winget","version":"14.44.35211.0"}"#, "\r\n",
        r#"{"id":"Microsoft.VisualStudio.2022.BuildTools","source":"winget","version":"17.14.47"}"#, "\r\n",
        r#"{"id":"Microsoft.WindowsAppRuntime.1.7","source":"winget","version":"1.7.9"}"#, "\r\n",
        r#"{"id":"Microsoft.WindowsAppRuntime.1.8","source":"winget","version":"1.8.12"}"#, "\r\n",
        r#"{"id":"Microsoft.WindowsAppRuntime.2","source":"winget","version":"2.7.2.0"}"#, "\r\n",
        r#"{"id":"Microsoft.WindowsTerminal","source":"winget","version":"1.25.3131.0"}"#, "\r\n",
        r#"{"id":"Rustlang.Rustup","source":"winget","version":"1.29.4"}"#, "\r\n",
        r#"{"id":"WireGuard.WireGuard","source":"winget","version":"1.1.1"}"#, "\r\n",
    );

    /// The newest version the machine's copy of the index held of each
    /// of those packages, its `latest_version`.
    pub(super) const NEWEST: &[(&str, &str)] = &[
        ("Git.Git", "2.56.1.2"),
        ("GitHub.cli", "2.108.0"),
        ("Microsoft.365Copilot", "19.2611.32040.0"),
        ("Microsoft.AppInstaller", "1.29.380"),
        ("Microsoft.DotNet.Native.Runtime", "2.2.28604.0"),
        ("Microsoft.Edge", "159.0.4402.70"),
        ("Microsoft.OneDrive", "26.218.1108.0006"),
        ("Microsoft.Outlook", "1.2026.1201.200"),
        ("Microsoft.Teams", "26334.1708.5530.6563"),
        ("Microsoft.UI.Xaml.2.8", "8.2501.31001.0"),
        ("Microsoft.VCLibs.14", "14.0.33519.0"),
        ("Microsoft.VCLibs.Desktop.14", "14.0.33728.0"),
        ("Microsoft.VCRedist.2015+.x64", "14.52.37029.0"),
        ("Microsoft.VCRedist.2015+.x86", "14.52.37029.0"),
        ("Microsoft.VisualStudio.2022.BuildTools", "17.14.47"),
        ("Microsoft.WindowsAppRuntime.1.7", "1.7.9"),
        ("Microsoft.WindowsAppRuntime.1.8", "1.8.12"),
        ("Microsoft.WindowsAppRuntime.2", "2.7.2"),
        ("Microsoft.WindowsTerminal", "1.25.3551.0"),
        ("Rustlang.Rustup", "1.29.3"),
        ("WireGuard.WireGuard", "1.1.1"),
    ];

    /// The exit code of a `winget list` that found no package.
    const NONE: i32 = winget::NO_PACKAGES_FOUND;

    /// For each package whose newest version is another text than its
    /// own: what `winget dscv3 package --get` printed about it, then
    /// how `winget list` of its id exited in the user's scope and in
    /// the machine's.
    #[rustfmt::skip]
    pub(super) const ANSWERED: &[(&str, &str, i32, i32)] = &[
        ("Microsoft.365Copilot", r#"{"_exist":true,"id":"Microsoft.365Copilot","source":"winget","useLatest":true,"version":"159.0.4402.78"}"#, 0, NONE),
        ("Microsoft.AppInstaller", r#"{"_exist":true,"id":"Microsoft.AppInstaller","source":"winget","useLatest":true,"version":"1.30.319.0"}"#, 0, NONE),
        ("Microsoft.Edge", r#"{"_exist":true,"id":"Microsoft.Edge","source":"winget","useLatest":true,"version":"159.0.4402.78"}"#, NONE, 0),
        ("Microsoft.OneDrive", r#"{"_exist":true,"id":"Microsoft.OneDrive","source":"winget","useLatest":true,"version":"26.228.1122.0005"}"#, 0, NONE),
        ("Microsoft.Teams", r#"{"_exist":true,"id":"Microsoft.Teams","source":"winget","useLatest":false,"version":"26304.1215.5447.8183"}"#, 0, NONE),
        ("Microsoft.UI.Xaml.2.8", r#"{"_exist":true,"id":"Microsoft.UI.Xaml.2.8","source":"winget","useLatest":true,"version":"8.2511.26001.0"}"#, 0, NONE),
        ("Microsoft.VCRedist.2015+.x64", r#"{"_exist":true,"id":"Microsoft.VCRedist.2015+.x64","source":"winget","useLatest":false,"version":"14.44.35211.0"}"#, NONE, 0),
        ("Microsoft.VCRedist.2015+.x86", r#"{"_exist":true,"id":"Microsoft.VCRedist.2015+.x86","source":"winget","useLatest":false,"version":"14.44.35211.0"}"#, NONE, 0),
        ("Microsoft.WindowsAppRuntime.2", r#"{"_exist":true,"id":"Microsoft.WindowsAppRuntime.2","source":"winget","useLatest":true,"version":"2.7.2.0"}"#, 0, NONE),
        ("Microsoft.WindowsTerminal", r#"{"_exist":true,"id":"Microsoft.WindowsTerminal","source":"winget","useLatest":false,"version":"1.25.3131.0"}"#, 0, NONE),
        ("Rustlang.Rustup", r#"{"_exist":true,"id":"Rustlang.Rustup","source":"winget","useLatest":true,"version":"1.29.4"}"#, 0, NONE),
    ];

    /// What `winget dscv3 package --get` printed about a package that
    /// was not installed, on the other machine, with exit 0.
    pub(super) const NOT_THERE: &str = r#"{"_exist":false,"id":"MikeFarah.yq","source":"winget"}"#;

    /// The state the probe reads for `scope` from those readings, by
    /// the probe's own selection ([`held`]), with each answer taken
    /// from what the machine gave in place of a `winget` started.
    pub(super) async fn state(scope: WingetScope, exported: &str) -> WingetUpgradeState {
        let versions = winget::read_versions(exported.as_bytes()).expect("the list reads");
        let newest = NEWEST
            .iter()
            .map(|(id, version)| ((*id).to_owned(), (*version).to_owned()));
        let newest: BTreeMap<String, String> = newest.collect();
        let answered = |id: &str| {
            let answered = ANSWERED.iter().find(|(asked, ..)| *asked == id);
            *answered.expect("the machine was asked about it")
        };
        let asked = async |id: &str| waits(id, answered(id).1.as_bytes());
        let listed = async |package: &Package| {
            let (_, _, user, machine) = answered(&package.id);
            let code = match package.scope {
                WingetScope::User => user,
                WingetScope::Machine => machine,
            };
            Ok(winget::installed(Some(code)).expect("it is an answer"))
        };
        let behind = behind(&versions, &newest).expect("it reads");
        let held = held(behind, scope, asked, listed).await;
        let (waits, left) = sorted(held.expect("each answer reads"));
        WingetUpgradeState {
            waits,
            left,
            refreshed: Refreshed::CannotTell,
        }
    }
}

#[cfg(test)]
mod tests {
    use lusid_cmd::CommandError;
    use lusid_operation::operations::winget::WingetOperation;

    use super::a_machine_gave::{ANSWERED, EXPORTED, NEWEST, NOT_THERE, state};
    use super::*;
    use crate::key::{agreement, fetch_answers, offline_answers, written_keys};
    use crate::probe::cannot_probe_yet_without_its_program;
    use crate::{Did, ResourceParams};

    fn waiting(package: &str, from: &str, to: &str) -> Waiting {
        Waiting {
            package: package.to_owned(),
            from: Some(from.to_owned()),
            to: to.to_owned(),
        }
    }

    fn at(scope: WingetScope) -> WingetUpgradeResource {
        WingetUpgradeResource { scope }
    }

    /// What a start of `winget` fails with on a machine that has none.
    fn not_there() -> CommandError {
        CommandError::Spawn {
            command: "winget dscv3 package --get".to_owned(),
            error: std::io::Error::from(std::io::ErrorKind::NotFound),
        }
    }

    /// The two packages that waited in the user's scope.
    fn the_user_s() -> Vec<Waiting> {
        vec![
            waiting(
                "Microsoft.Teams",
                "26304.1215.5447.8183",
                "26334.1708.5530.6563",
            ),
            waiting("Microsoft.WindowsTerminal", "1.25.3131.0", "1.25.3551.0"),
        ]
    }

    /// The two packages that waited in the machine's scope.
    fn the_machine_s() -> Vec<Waiting> {
        vec![
            waiting(
                "Microsoft.VCRedist.2015+.x64",
                "14.44.35211.0",
                "14.52.37029.0",
            ),
            waiting(
                "Microsoft.VCRedist.2015+.x86",
                "14.44.35211.0",
                "14.52.37029.0",
            ),
        ]
    }

    /// Over what a Windows machine gave, the probe of the user's scope
    /// names the two packages winget's own table listed for that scope,
    /// each with the version installed and the newest of the index, and
    /// the probe of the machine's scope the two of the machine's. No
    /// package of the other scope is named, and none is left.
    #[tokio::test]
    async fn what_a_windows_machine_gave_reads_as_the_packages_that_wait_in_the_user_s_scope_and_as_those_of_the_machine_s()
     {
        let user = state(WingetScope::User, EXPORTED).await;
        assert_eq!(user.waits, the_user_s());
        assert_eq!(user.left, []);
        assert_eq!(user.refreshed, Refreshed::CannotTell);

        let machine = state(WingetScope::Machine, EXPORTED).await;
        assert_eq!(machine.waits, the_machine_s());
        assert_eq!(machine.left, []);
    }

    /// A machine where nothing waits reads as no package, and so as no
    /// change. No machine gave such a reading whole: this one is the
    /// lines a machine gave of the packages no upgrade waited for,
    /// among them one at the index's own version, one installed from a
    /// newer release than the index holds and one whose version the
    /// index writes another way.
    #[tokio::test]
    async fn a_reading_where_winget_finds_no_upgrade_reads_as_nothing_waiting_and_is_no_change() {
        let up_to_date = |line: &&str| {
            let waits = ["Teams", "WindowsTerminal", "VCRedist"];
            !waits.iter().any(|id| line.contains(id))
        };
        let exported: Vec<&str> = EXPORTED.lines().filter(up_to_date).collect();
        assert_eq!(exported.len(), 17);
        let exported = exported.join("\r\n");

        for scope in [WingetScope::User, WingetScope::Machine] {
            let nothing = state(scope, &exported).await;
            assert_eq!(nothing.waits, []);
            assert_eq!(nothing.left, []);
            assert!(WingetUpgrade::change(&at(scope), &nothing).is_none());
            assert_eq!(WingetUpgrade::leaves(&nothing), None);
        }
    }

    /// The packages winget is asked about are those whose newest
    /// version in the index is another text than the installed one's,
    /// whichever is the newer, and no other: a package at the index's
    /// own version is not asked about, and neither is one the index
    /// does not hold.
    #[test]
    fn winget_is_asked_about_each_package_whose_newest_version_is_another_text_than_its_own_and_about_no_other()
     {
        let versions = winget::read_versions(EXPORTED.as_bytes()).expect("the list reads");
        let pairs = NEWEST.iter().filter(|(id, _)| *id != "Microsoft.Edge");
        let newest: BTreeMap<String, String> = pairs
            .map(|(id, version)| ((*id).to_owned(), (*version).to_owned()))
            .collect();

        let asked = behind(&versions, &newest).expect("it reads");
        let ids: Vec<&str> = asked.iter().map(|package| package.id.as_str()).collect();
        let answered = ANSWERED.iter().map(|(id, ..)| *id);
        let answered: Vec<&str> = answered.filter(|id| *id != "Microsoft.Edge").collect();
        assert_eq!(ids, answered);
        let runtime = asked
            .iter()
            .find(|package| package.id == "Microsoft.WindowsAppRuntime.2");
        let runtime = runtime.expect("it is asked about");
        assert_eq!(
            (runtime.at.as_str(), runtime.newest.as_str()),
            ("2.7.2.0", "2.7.2")
        );
    }

    /// winget's answer about a package reads as waiting where it says
    /// the package is installed and not at its latest, and as not
    /// waiting where it is at its latest, with the line's end as winget
    /// writes it or with none. Each is a line a machine gave.
    #[test]
    fn winget_s_answer_about_a_package_says_whether_an_upgrade_waits_for_it() {
        let answer = |id: &str, end: &str| {
            let asked = ANSWERED.iter().find(|(asked, ..)| *asked == id);
            let (_, got, ..) = asked.expect("the machine was asked about it");
            waits(id, format!("{got}{end}").as_bytes()).expect("it reads")
        };
        for end in ["", "\r\n"] {
            assert!(answer("Microsoft.Teams", end));
            assert!(!answer("Microsoft.Edge", end));
        }
    }

    /// A package the version list holds, of which winget then says that
    /// it is not there, fails the probe by its name: winget answers so
    /// where it matches no installed program to the id and where it
    /// matches more than one, and neither is a package no upgrade waits
    /// for. The answer is one a machine gave of a package that was not
    /// installed.
    #[test]
    fn a_package_the_list_holds_that_winget_then_says_is_not_there_fails_the_probe_by_its_name() {
        let error = waits("MikeFarah.yq", NOT_THERE.as_bytes()).expect_err("it is no answer");
        assert_eq!(
            error.to_string(),
            format!(
                "winget's version list holds MikeFarah.yq, and winget's answer about it names no one installed package, so lusid cannot tell whether an upgrade waits for it: {NOT_THERE}"
            )
        );
    }

    /// The probe holds a package only where winget finds an upgrade for
    /// it and it is installed in the probe's scope, and stops at the
    /// first answer that fails: a package that does not wait is not
    /// asked for its scope, and no package after a failed answer is
    /// asked about.
    #[tokio::test]
    async fn the_probe_holds_the_packages_that_wait_in_its_scope_alone_and_stops_at_an_answer_that_fails()
     {
        use std::cell::RefCell;

        let package = |id: &str| Behind {
            id: id.to_owned(),
            at: "1.0".to_owned(),
            newest: "2.0".to_owned(),
        };
        let behind = || {
            vec![
                package("A.Waits"),
                package("B.Other"),
                package("C.UpToDate"),
            ]
        };
        let listed_ids = RefCell::new(Vec::new());
        let waits = async |id: &str| Ok(id != "C.UpToDate");
        let installed = async |package: &Package| {
            listed_ids.borrow_mut().push(package.id.clone());
            assert_eq!(package.scope, WingetScope::Machine);
            Ok(match package.id.as_str() {
                "A.Waits" => WingetState::Installed,
                _ => WingetState::NotInstalled,
            })
        };
        let held_ones = held(behind(), WingetScope::Machine, waits, installed).await;
        assert_eq!(held_ones.expect("each answers"), [package("A.Waits")]);
        assert_eq!(*listed_ids.borrow(), ["A.Waits", "B.Other"]);

        let asked_ids = RefCell::new(Vec::new());
        let fails = async |id: &str| {
            asked_ids.borrow_mut().push(id.to_owned());
            let (id, said) = (id.to_owned(), String::new());
            Err(WingetUpgradeStateError::NoAnswer { id, said })
        };
        let never = async |_: &Package| panic!("no package waits");
        let error = held(behind(), WingetScope::User, fails, never).await;
        assert!(matches!(
            error,
            Err(WingetUpgradeStateError::NoAnswer { .. })
        ));
        assert_eq!(*asked_ids.borrow(), ["A.Waits"]);
    }

    /// An answer that is no such data fails the probe by name, and
    /// reads as neither waiting nor not: a table as `winget upgrade`
    /// prints one, nothing at all, an answer about another package, and
    /// an installed package of which winget does not say whether an
    /// upgrade waits. The last two are written from the resource's
    /// source: no machine gave one.
    #[test]
    fn an_answer_that_does_not_say_whether_an_upgrade_waits_fails_the_probe_by_name() {
        let table =
            "Name  Id      Version Available\r\n-----\r\nGit   Git.Git 2.54.0  2.56.1.2\r\n";
        let error = waits("Git.Git", table.as_bytes()).expect_err("a table is no answer");
        assert!(
            matches!(error, WingetUpgradeStateError::Got { .. }),
            "{error}"
        );
        let said = error.to_string();
        assert!(
            said.starts_with(
                "winget's answer about Git.Git is no package as its resource gives one: Name  Id"
            ),
            "{said}"
        );

        let error = waits("Git.Git", b"").expect_err("nothing is no answer");
        assert!(
            matches!(error, WingetUpgradeStateError::Got { .. }),
            "{error}"
        );

        let error = waits("Git.Git", NOT_THERE.as_bytes()).expect_err("it is another package");
        assert_eq!(
            error.to_string(),
            format!("winget was asked about Git.Git and answered about MikeFarah.yq: {NOT_THERE}")
        );

        let silent = r#"{"_exist":true,"id":"Git.Git","source":"winget","version":"2.54.0"}"#;
        let error = waits("Git.Git", silent.as_bytes()).expect_err("it does not say");
        assert_eq!(
            error.to_string(),
            format!(
                "winget's answer about Git.Git does not say whether an upgrade waits (no `useLatest`): {silent}"
            )
        );
    }

    /// A newest version that begins with `-` fails the probe by the
    /// package's name, since winget would read it as one of its own
    /// words, and so does an id that begins so. Written from winget's
    /// command line: no machine gave one.
    #[test]
    fn a_newest_version_or_an_id_that_winget_would_read_as_a_word_of_its_own_fails_the_probe_by_name()
     {
        let versions = Versions::from([("Example.Tool".to_owned(), "1.0".to_owned())]);
        let newest = BTreeMap::from([("Example.Tool".to_owned(), "--all".to_owned())]);
        let error = behind(&versions, &newest).expect_err("it is no version");
        assert_eq!(
            error.to_string(),
            "winget's source names Example.Tool at a newest version that begins with `-`, --all: lusid hands winget no such version, so no upgrade is offered"
        );

        let versions = Versions::from([("--all".to_owned(), "1.0".to_owned())]);
        let newest = BTreeMap::from([("--all".to_owned(), "2.0".to_owned())]);
        let error = behind(&versions, &newest).expect_err("it is no id");
        assert_eq!(
            error.to_string(),
            "winget's version list names a package by an id that begins with `-`, --all: lusid hands winget no such id, so no upgrade is offered"
        );
    }

    /// The change holds each package that waits with both versions, in
    /// the scope of its atom, and names every one. A package whose
    /// installed version winget cannot tell is left and named beside
    /// the change, and is no part of it: where no other waits there is
    /// no change, and the atom still says what it leaves. Such a
    /// package is written from winget's source: no machine gave one.
    /// The package at a version winget guessed is one the other machine
    /// gave, in its machine's scope.
    #[test]
    fn the_change_names_each_package_that_waits_with_both_versions_and_a_package_at_a_version_winget_cannot_tell_is_left_and_named()
     {
        let terminal = Behind {
            id: "Microsoft.WindowsTerminal".to_owned(),
            at: "1.25.3131.0".to_owned(),
            newest: "1.25.3551.0".to_owned(),
        };
        let unknown = Behind {
            id: "Example.Tool".to_owned(),
            at: "Unknown".to_owned(),
            newest: "2.0".to_owned(),
        };
        let guessed = Behind {
            id: "Python.Launcher".to_owned(),
            at: "< 3.15.2".to_owned(),
            newest: "3.15.3".to_owned(),
        };
        let left_one = LeftPackage {
            package: "Example.Tool".to_owned(),
            at: "Unknown".to_owned(),
            waits: "2.0".to_owned(),
            reason: None,
        };

        // In the order of the ids, whatever order they were found in.
        let (waits, left) = sorted(vec![guessed, unknown.clone(), terminal]);
        let moves = vec![
            waiting("Microsoft.WindowsTerminal", "1.25.3131.0", "1.25.3551.0"),
            waiting("Python.Launcher", "< 3.15.2", "3.15.3"),
        ];
        assert_eq!(waits, moves);
        assert_eq!(left, std::slice::from_ref(&left_one));
        let both = WingetUpgradeState {
            waits,
            left,
            refreshed: Refreshed::CannotTell,
        };
        let scope = WingetScope::Machine;
        let change = WingetUpgrade::change(&at(scope), &both).expect("two wait");
        assert_eq!(
            change.to_string(),
            "WingetUpgrade::Upgrade(scope = machine, Microsoft.WindowsTerminal 1.25.3131.0 -> 1.25.3551.0, Python.Launcher < 3.15.2 -> 3.15.3)"
        );
        assert_eq!(change.kind(), ChangeKind::Modified);
        let steps = change.steps();
        let named: Vec<&str> = steps.keys().map(String::as_str).collect();
        assert_eq!(named, ["Microsoft.WindowsTerminal", "Python.Launcher"]);
        let step = &steps["Python.Launcher"];
        assert_eq!(
            (step.from.as_deref(), step.to.as_str()),
            (Some("< 3.15.2"), "3.15.3")
        );
        assert!(!step.left);
        let leaves = Left::Packages(vec![left_one.clone()]);
        assert_eq!(WingetUpgrade::leaves(&both), Some(leaves.clone()));
        assert_eq!(
            leaves.to_string(),
            "not upgraded: Example.Tool stays at Unknown, where 2.0 waits"
        );

        let (waits, left) = sorted(vec![unknown]);
        let only_left = WingetUpgradeState {
            waits,
            left,
            refreshed: Refreshed::CannotTell,
        };
        assert!(WingetUpgrade::change(&at(scope), &only_left).is_none());
        assert_eq!(WingetUpgrade::leaves(&only_left), Some(leaves));
        assert_eq!(
            only_left.to_string(),
            "WingetUpgrade::Waiting(0 package(s), and 1 left where they are at a version winget cannot tell, by winget's copy of its source's index as it is: winget does not tell when it last fetched it)"
        );
    }

    /// The change is one operation of winget's own family, which holds
    /// the change's scope and each package with the version the change
    /// named, so a run takes winget's version list around it.
    #[test]
    fn the_change_is_one_operation_of_winget_s_that_holds_its_scope_and_each_package_at_the_version_it_named()
     {
        let change = WingetUpgradeChange::Upgrade {
            scope: WingetScope::User,
            packages: the_user_s(),
        };
        let operations = WingetUpgrade::operations(change);
        let [CausalityTree::Leaf { node, .. }] = &operations[..] else {
            panic!("one operation: {operations:?}");
        };
        let Operation::Winget(WingetOperation::Upgrade { scope, packages }) = node else {
            panic!("an upgrade of winget's: {node}");
        };
        assert_eq!(*scope, WingetScope::User);
        assert_eq!(*packages, the_user_s());
        assert_eq!(
            crate::versions::PackageManager::of(node),
            Some(crate::versions::PackageManager::Winget)
        );
    }

    /// The atom's key holds its scope, as a `winget` atom's does: the
    /// machine's packages under `winget-upgrade:packages` and the
    /// user's own under `winget-upgrade@user:packages`. So the two are
    /// two atoms on one machine, an item's mark says which, and two
    /// items of one scope are one atom that always agrees.
    #[test]
    fn the_two_scopes_are_two_keys_the_item_s_mark_says_which_and_two_items_of_one_scope_agree() {
        let marked = |sudo| WingetUpgradeParams {
            scope: WingetScope::of_sudo(sudo),
        };
        assert_eq!(
            written_keys::<WingetUpgrade>(marked(true)),
            ["winget-upgrade:packages"]
        );
        assert_eq!(
            written_keys::<WingetUpgrade>(marked(false)),
            ["winget-upgrade@user:packages"]
        );
        assert!(at(WingetScope::Machine).sudo());
        assert!(!at(WingetScope::User).sudo());

        let item = |sudo| ResourceParams::WingetUpgrade(marked(sudo));
        assert_eq!(
            agreement(item(true), item(true)),
            ["winget-upgrade:packages agrees"]
        );
        assert_eq!(
            agreement(item(false), item(false)),
            ["winget-upgrade@user:packages agrees"]
        );
        // One of each scope share no key.
        assert_eq!(agreement(item(true), item(false)), [] as [&str; 0]);
    }

    /// No lock holds a winget package, so the atom's fetch is not
    /// pinned, as a `winget` install's: a locked machine would refuse
    /// the item by name. It cannot be applied offline.
    #[test]
    fn the_atom_s_fetch_is_not_pinned_and_it_cannot_be_applied_offline() {
        for scope in [WingetScope::User, WingetScope::Machine] {
            assert_eq!(
                fetch_answers::<WingetUpgrade>(WingetUpgradeParams { scope }),
                [Fetch::NotPinned(NotPinned::PackageOfNoLock)]
            );
            assert_eq!(
                offline_answers::<WingetUpgrade>(WingetUpgradeParams { scope }),
                [Offline::PlanError]
            );
        }
    }

    /// The atom finds nothing waiting or changes what is installed, and
    /// never reads as made. So no removal comes of it: its undo waits,
    /// whatever its entry says, in either scope.
    #[tokio::test]
    async fn a_winget_upgrade_atom_reads_as_found_or_changed_and_never_as_made_and_nothing_undoes_it()
     {
        for scope in [WingetScope::User, WingetScope::Machine] {
            let atom = at(scope);
            let nothing = WingetUpgradeState {
                waits: Vec::new(),
                left: Vec::new(),
                refreshed: Refreshed::CannotTell,
            };
            assert_eq!(
                WingetUpgrade::first(&atom, &nothing),
                First::Thing(Did::Found)
            );
            let waits = state(scope, EXPORTED).await;
            assert_eq!(
                WingetUpgrade::first(&atom, &waits),
                First::Thing(Did::Changed)
            );

            let key = WingetUpgrade::key(&atom, &"");
            for did in [Did::Made, Did::Changed, Did::Found] {
                let undo = WingetUpgrade::undo(&Made {
                    key: &key,
                    sudo: atom.sudo(),
                    first: First::Thing(did),
                    wrote: None,
                    key_file: None,
                    added: &[],
                });
                assert_eq!(undo, Undo::Wait);
            }
        }
        assert!(matches!(WingetUpgrade::undo_reach(), UndoReach::Beyond));
    }

    /// Lusid does not install winget: a machine without `winget` is one
    /// whose atom cannot be probed yet, by the first `winget` the probe
    /// starts, the version list's. A list that was read and failed is a
    /// failure, and so is every later reading's.
    #[tokio::test]
    async fn a_winget_upgrade_atom_cannot_be_probed_yet_where_winget_is_not_there() {
        cannot_probe_yet_without_its_program(|error| {
            let list = VersionsError::Winget(WingetVersionsError::Command(error.into()));
            WingetUpgrade::cannot_probe_yet(&list.into())
        })
        .await;

        let no_answer = WingetUpgradeStateError::NoAnswer {
            id: "Git.Git".to_owned(),
            said: String::new(),
        };
        assert!(!WingetUpgrade::cannot_probe_yet(&no_answer));
        let asked = WingetUpgradeStateError::Get {
            id: "Git.Git".to_owned(),
            error: not_there().into(),
        };
        assert!(!WingetUpgrade::cannot_probe_yet(&asked));
    }
}

// Rests on a Windows machine's own winget, with its own source in
// reach: `winget` is for Windows alone.
#[cfg(all(test, windows))]
mod windows_tests {
    use std::time::Duration;

    use super::*;

    /// Longer than the probe takes on a busy machine: it starts a
    /// `winget` for each installed package whose newest version is
    /// another text than its own, at about half a second each, and a
    /// machine gave twenty-three such packages.
    const PROBE_TIMEOUT: Duration = Duration::from_secs(300);

    /// This machine's own winget answers the probe of the user's scope:
    /// every reading reads, each package that waits has the version it
    /// is installed at and another one to come to, and the packages are
    /// in the order of their ids. It installs nothing.
    ///
    /// The machine's scope is not probed here: its `winget list` is
    /// built through `sudo`, which only an administrator's worker
    /// starts as it is.
    #[tokio::test]
    async fn this_machine_s_own_winget_answers_the_probe_of_the_user_s_scope_with_packages_that_each_hold_two_versions()
     {
        let state = tokio::time::timeout(PROBE_TIMEOUT, probe(WingetScope::User))
            .await
            .expect("the probe ends in time")
            .unwrap_or_else(|error| panic!("{error}"));
        let ids: Vec<&str> = state.waits.iter().map(|one| one.package.as_str()).collect();
        let mut in_order = ids.clone();
        in_order.sort();
        in_order.dedup();
        assert_eq!(ids, in_order);
        for Waiting { package, from, to } in &state.waits {
            let from = from.as_deref().expect("an upgrade adds no package");
            assert!(!from.is_empty() && !to.is_empty(), "{package}");
            assert_ne!(from, to, "{package}");
        }
    }
}
