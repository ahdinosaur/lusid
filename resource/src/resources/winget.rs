use std::fmt::Display;

use async_trait::async_trait;
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::CommandError;
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::winget::{
        Package, SOURCE, WingetOperation, WingetScope, export, export_asks, list,
    },
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields};
use lusid_system::OsKind;

use super::pacman::parse_state;
use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Scope, Undo,
    UndoReach,
    versions::{PackageManager, Versions, VersionsError, listed as listed_by},
};

/// The params of a `winget` item: one package of the Windows Package
/// Manager's, by its full id, installed or not, for the run's user or
/// for the machine.
///
/// The item's mark says the scope, as a `defaults` item's says whose its
/// setting is: a package of an item marked `sudo: true` is the
/// machine's, and any other is the user's. So no item writes a scope,
/// and no pair of a scope and a mark can disagree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WingetParams {
    pub package: Package,
    pub absent: bool,
}

impl DeclaredParams for WingetParams {
    const MEANS: &'static str = "One package of the Windows Package Manager's, from winget's community source, installed with winget for the run's user or for the machine.";

    const SHAPES: &'static [Shape] = &[Shape::of(
        &[Param::new(
            "id",
            Kind::String,
            "The package's full id, as `winget show` gives it: `Publisher.Package`, in the case winget writes it. Never a name or a search word.",
        )],
        &[
            Param::new(
                "state",
                Kind::String,
                "`\"present\"` to have the package installed, which it is where the word is left out. `\"absent\"` to have it uninstalled, and nothing with it.",
            ),
            Param::new(
                "sudo",
                Kind::Boolean,
                "True for a package of the machine's, installed for every user, which an administrator's run applies. False, or left out, for a package of the run's user's own.",
            ),
        ],
    )];

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let id = fields.required("id", parse_id)?;
        let absent = fields.optional("state", parse_state)?.unwrap_or(false);
        let sudo = fields.optional_bool("sudo")?.unwrap_or(false);
        let scope = WingetScope::of_sudo(sudo);
        Ok(WingetParams {
            package: Package { id, scope },
            absent,
        })
    }
}

/// The parts of a full id, the characters of a part and of an id, as
/// the schema of a package's manifest holds a `PackageIdentifier`:
/// `^[^\.\s\\/:\*\?"<>\|\x01-\x1f]{1,32}(\.[^\.\s\\/:\*\?"<>\|\x01-\x1f]{1,32}){1,7}$`,
/// 128 characters at most (`schemas/JSON/manifests/latest/manifest.version.latest.json`
/// of `microsoft/winget-cli` v1.30.320, the schema of manifest 1.30.0).
const PARTS: std::ops::RangeInclusive<usize> = 2..=8;
const PART_LENGTH: std::ops::RangeInclusive<usize> = 1..=32;
const ID_LENGTH: usize = 128;

/// Why `id` is no full id of a package of winget's source, or `None`
/// for one that is.
///
/// An id winget makes up for an installed package no source knows, as
/// `ARP\Machine\X64\<key>` or `MSIX\<name>`, holds a `\` and is none: a
/// package no source knows is no package of this type.
fn why_no_full_id(id: &str) -> Option<&'static str> {
    // A word `winget` would take for one of its options. A zero
    // character, which a Windows call would end the text at, is among
    // the characters no part holds.
    if id.starts_with('-') {
        return Some("an id that starts with `-` is one winget would read as an option");
    }
    let no_part_holds = |character: char| {
        character.is_whitespace() || character.is_control() || r#"\/:*?"<>|"#.contains(character)
    };
    let is_a_part =
        |part: &str| PART_LENGTH.contains(&part.chars().count()) && !part.contains(no_part_holds);
    let parts = id.split('.');
    let is_an_id = PARTS.contains(&parts.clone().count())
        && parts.clone().all(is_a_part)
        && id.chars().count() <= ID_LENGTH;
    (!is_an_id).then_some(
        "a winget package is named by its full id, as `Publisher.Package`: two to eight parts joined by `.`, each of 1 to 32 characters with no space and none of `\\ / : * ? \" < > |`, and 128 characters at most. A name or a search word is not taken, and neither is the id winget gives an installed package that no source knows",
    )
}

fn parse_id(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span().clone();
    let id = lusid_params::parse_string(value)?;
    match why_no_full_id(&id) {
        Some(reason) => {
            let got = QuotedValue::new(Value::String(id));
            Err(Spanned::new(ParseError::InvalidValue { reason, got }, span))
        }
        None => Ok(id),
    }
}

impl Display for WingetParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let WingetParams { package, absent } = self;
        write!(f, "Winget({package}")?;
        if *absent {
            write!(f, ", state = absent")?;
        }
        write!(f, ")")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WingetResource {
    /// The package is installed, in its scope.
    Present { package: Package },

    /// The package is not installed in its scope: an item's
    /// `state: "absent"`, and the undo of a package lusid installed.
    Absent { package: Package },
}

impl WingetResource {
    pub fn package(&self) -> &Package {
        let (WingetResource::Present { package } | WingetResource::Absent { package }) = self;
        package
    }

    /// Whether the atom is the machine's side's, which an item marks
    /// with `sudo: true`: where its package is of the machine's scope.
    pub fn sudo(&self) -> bool {
        self.package().scope.is_the_machine_s()
    }
}

impl Display for WingetResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WingetResource::Present { package } => write!(f, "Winget({package})"),
            WingetResource::Absent { package } => write!(f, "Winget::Absent({package})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WingetState {
    NotInstalled,
    Installed,
}

impl Display for WingetState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WingetState::NotInstalled => write!(f, "Winget::NotInstalled"),
            WingetState::Installed => write!(f, "Winget::Installed"),
        }
    }
}

/// How `winget list` exits where it found no installed package that
/// matches: 0x8A150014, `APPINSTALLER_CLI_ERROR_NO_APPLICATIONS_FOUND`,
/// "No packages found" (`doc/windows/package-manager/winget/returnCodes.md`
/// of `microsoft/winget-cli` v1.30.320), as a Windows exit code reads as
/// a signed number.
pub const NO_PACKAGES_FOUND: i32 = -1978335212;

/// Why a `winget list` gave no answer.
#[derive(Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAnswer {
    /// It exited with a code that is neither of the two the probe
    /// reads, as winget's page of return codes writes one.
    #[error(
        "it exited with {0:#010X}, which is neither 0, a package found, nor 0x8A150014, none found"
    )]
    Code(u32),

    /// It ended with no exit code.
    #[error("it ended with no exit code")]
    NoCode,
}

/// What a `winget list` of one package's id in one scope found, read
/// from how it exited and from nothing it printed: winget prints a
/// table, in the machine's language, and no verb of v1.30.320 gives its
/// installed packages as data with each one's scope.
///
/// - 0: an installed package of that scope matches the id.
/// - [`NO_PACKAGES_FOUND`]: none does.
/// - Any other ending is no answer, and fails the probe: a `winget`
///   that did not start as it should, a source it could not open, an
///   agreement it was not given.
///
/// winget finds an installed program by an id only through its own
/// match of that program to a package of the source: the id of an
/// installed program itself is one winget makes up, as `ARP\...`
/// (`src/AppInstallerRepositoryCore/Microsoft/ARPHelper.cpp`). So a
/// listing exits as [`NO_PACKAGES_FOUND`] for a package that is
/// installed wherever winget makes no match, among them where:
///
/// - the source dropped or renamed the package;
/// - winget matched the program by its name alone to more than one
///   package, or to another, and passed it over
///   (`src/AppInstallerRepositoryCore/CompositeSource.cpp`);
/// - the source failed in the search, after it was opened, which a
///   `list` takes as a warning alone (`TreatSourceFailuresAsWarning`
///   in `src/AppInstallerCLICore/Commands/ListCommand.cpp`).
///
/// Each reads here as not installed. An item that wants the package
/// gone then finds nothing to do, and an undo drops its entry with the
/// package still there. An item that wants it installed starts an
/// install. That fails where the source no longer holds the package
/// or fails again, and goes ahead where the source holds it and
/// winget's install does not match the program either. Read in
/// winget's source at v1.30.320, and seen on no machine.
pub fn installed(code: Option<i32>) -> Result<WingetState, NoAnswer> {
    match code {
        Some(0) => Ok(WingetState::Installed),
        Some(NO_PACKAGES_FOUND) => Ok(WingetState::NotInstalled),
        Some(code) => Err(NoAnswer::Code(code.cast_unsigned())),
        None => Err(NoAnswer::NoCode),
    }
}

#[derive(Error, Debug)]
pub enum WingetStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    /// `winget list` ended in a way that says neither that the package
    /// is installed nor that it is not. `said` is what it printed, on
    /// its stdout and then its stderr, for a person to read: nothing is
    /// decided from it.
    #[error("winget's listing gave no answer (`{command}`): {no_answer}{}", after_a_line(.said))]
    Listing {
        command: String,
        no_answer: NoAnswer,
        said: String,
    },
}

/// What a program printed, on a line of its own after an error's words,
/// or nothing where it printed nothing.
fn after_a_line(said: &str) -> String {
    match said.is_empty() {
        true => String::new(),
        false => format!("\n{said}"),
    }
}

/// What a program printed on its stdout and then on its stderr, as one
/// text with no space around it.
fn printed(stdout: &[u8], stderr: &[u8]) -> String {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    let said = [text(stdout), text(stderr)];
    let said: Vec<&str> = said
        .iter()
        .map(String::as_str)
        .filter(|text| !text.is_empty())
        .collect();
    said.join("\n")
}

/// Why winget's version list did not read.
#[derive(Error, Debug)]
pub enum WingetVersionsError {
    /// `winget dscv3 package --export` could not be started, or ended
    /// with a code other than 0.
    #[error("the export failed: {0}")]
    Command(#[from] CommandError),

    /// A line of what the export printed is no JSON object with an id,
    /// a source and a version, each of text. A line with no version is
    /// what winget prints where it was not told to list versions.
    #[error("the export printed a line that is no package at a version: {line}: {error}")]
    Line {
        line: String,
        #[source]
        error: serde_json::Error,
    },

    /// A line is a package of another source than the one lusid named:
    /// winget read a source it was not told to.
    #[error("the export listed a package of another source than winget's own: {line}")]
    AnotherSource { line: String },

    /// A line is a package whose id or whose version is of no text.
    #[error("the export listed a package whose id or version is empty: {line}")]
    Empty { line: String },
}

/// One line of what `winget dscv3 package --export` prints: an
/// installed package, as the package resource winget ships for
/// Microsoft's DSC exports one, read in `microsoft/winget-cli` at
/// v1.30.320 (`e83fda9`). `Core/` is `src/AppInstallerCLICore/`.
///
/// - **What is listed.** winget searches what is installed, in the
///   machine's scope and in that of the user who runs it together, and
///   lists each installed program it matches to a package of the
///   source it was told, by that package's id and the source's name
///   (`SearchSourceForPackageExport` in
///   `Core/Workflows/ConfigurationFlow.cpp`, then
///   `SelectVersionsToExport` in `Core/Workflows/ImportExportFlow.cpp`).
///   A program it matches to none is passed over with a warning, which
///   a resource prints nowhere. So the list holds no program that
///   winget's source does not know, and none that winget cannot match.
/// - **The version** is the installed one, as winget names it:
///   `GetInstalledVersion`, the highest where winget folded several
///   installed programs into one package (`FoldResults` in
///   `src/AppInstallerRepositoryCore/CompositeSource.cpp`). It is
///   written where the resource is told `useLatest: false`, and left
///   out where it is not (`ResourceFunctionExport` in
///   `Core/Commands/DscPackageResource.cpp`).
/// - **winget names a version in one of three ways**
///   (`GetMappedInstalledVersion` in the same `CompositeSource.cpp`).
///   Where the source's manifests give no range of the texts a
///   program's own entry may hold, it is that entry's text. Where they
///   do, it is the source's version whose range holds the entry's
///   text. Where none does and the ranges are in the order of their
///   versions, it is a guess from the nearest, of which a machine gave
///   `< 3.15.2`, and where they are in no such order the entry's text
///   again. The second and the third read the source's index. So two
///   lists may differ in a package's version where the index changed
///   between them and nothing on the machine did.
/// - **No scope.** The resource has none: "TODO: Exporting scope
///   requires one or more of the following" (line 527 of
///   `DscPackageResource.cpp`). With none, winget reads the programs
///   registered for the machine and for the user, and of packaged apps
///   (MSIX) those registered for the user alone (`CreateAndPopulateIndex`
///   in `src/AppInstallerRepositoryCore/Microsoft/PredefinedInstalledSourceFactory.cpp`).
/// - **It fetches what it lacks of each package it lists.** For each
///   one it reads the source's file of that package's versions, and
///   one manifest (`GetAvailableVersionForInstalledPackage` and
///   `GetManifest` in `SelectVersionsToExport`). The source's second
///   index holds neither: winget takes each from its cache under the
///   user's temporary directory, `WinGet\cache`, and downloads and
///   keeps there what the cache lacks
///   (`src/AppInstallerRepositoryCore/Microsoft/SQLiteIndexSourceV2.cpp`,
///   `FileCache::GetFile` in `src/AppInstallerCommonCore/FileCache.cpp`).
///   A download that fails fails the export.
/// - **A source that fails in the search fails the export**, with no
///   line printed. `winget export` and `winget list` take such a
///   failure as a warning, by a flag the resource does not set
///   (`HandleSearchResultFailures` in
///   `Core/Workflows/WorkflowBase.cpp`).
/// - **The lines are sorted by id**, and one id stands on a line for
///   each match winget did not fold, since a list with versions is not
///   cut to one line an id (`SelectVersionsToExport`). Seen on no
///   machine.
///
/// Every other key of a line is passed over.
#[derive(Debug, Deserialize)]
struct Exported {
    id: String,
    source: String,
    version: String,
}

/// winget's version list: every installed package winget matches to a
/// package of its own source, the machine's and the worker's user's
/// together, each with its version. It runs as the worker's user,
/// never built through `sudo`, and installs and removes nothing
/// ([`Exported`]).
///
/// What it writes is winget's own and nothing a plan manages: a log
/// under winget's own directory and its copy of the source's index
/// where that is older than winget's interval, as the probe's
/// `winget` does, and the files it fetches of each package it lists,
/// in winget's cache. So where that cache is cold the reading needs
/// the source's server in reach.
///
/// Note(cc): any ending but 0 fails the reading. By winget's source an
/// export exits 0x8A150014 on a machine where it finds no installed
/// program at all (`EnsureMatchesFromSearchResult` in
/// `src/AppInstallerCLICore/Workflows/WorkflowBase.cpp`), which no
/// machine gave: a Windows that runs winget holds winget's own package.
/// Trigger: a machine whose export ends so.
pub(crate) async fn versions() -> Result<Versions, VersionsError> {
    let failed = |error: CommandError| VersionsError::Winget(error.into());
    let asks = export_asks();
    let stdout = export().run_given(asks.as_bytes()).await;
    read_versions(&stdout.map_err(failed)?)
}

/// Read what `winget dscv3 package --export` wrote ([`Exported`]): each
/// line as one package, named by the id winget's source gives it.
///
/// The name holds no scope, since winget says none: a list holds the
/// machine's packages and the user's together, and tells nobody whose
/// one is. An atom's key holds its scope, so the package a list holds
/// under an atom's id may be the other scope's: never take it for the
/// atom's package.
///
/// A line that is no package of winget's own source at a version fails
/// the reading. One with no version is what winget prints where it was
/// not told to list versions, as where what it was asked did not reach
/// it, and it then reads every source: so such a line is never read as
/// a package at no version.
///
/// One id on several lines is one package at each of those versions,
/// with a space between, in winget's order, as Homebrew's list has a
/// formula that is there at several.
///
/// Note(cc): a version of winget's may itself hold a space, as
/// `< 3.15.2`, so a package's version that holds one cannot be told
/// from two versions. Nothing in lusid splits a version: a
/// `winget-upgrade` item compares a package's version whole, to the
/// newest of winget's index and to winget's word for a version it
/// cannot tell. Trigger: a reader that counts or orders the versions of
/// one package.
pub(crate) fn read_versions(stdout: &[u8]) -> Result<Versions, VersionsError> {
    let mut packages: Vec<(String, String)> = Vec::new();
    for line in stdout.split(|byte| *byte == b'\n') {
        let line = line.trim_ascii();
        if line.is_empty() {
            continue;
        }
        let said = || String::from_utf8_lossy(line).into_owned();
        let exported: Result<Exported, _> = serde_json::from_slice(line);
        let Exported {
            id,
            source,
            version,
        } = exported.map_err(|error| {
            let line = said();
            VersionsError::Winget(WingetVersionsError::Line { line, error })
        })?;
        if source != SOURCE {
            let line = said();
            let another = WingetVersionsError::AnotherSource { line };
            return Err(VersionsError::Winget(another));
        }
        if id.is_empty() || version.is_empty() {
            let line = said();
            return Err(VersionsError::Winget(WingetVersionsError::Empty { line }));
        }
        match packages.last_mut() {
            Some((last, versions)) if *last == id => {
                versions.push(' ');
                versions.push_str(&version);
            }
            _ => packages.push((id, version)),
        }
    }
    listed_by(PackageManager::Winget, packages)
}

/// Whether `package` is installed in its scope: ask `winget list` for
/// the package's id there, and read how it exits ([`installed`]). It
/// installs and removes nothing. A `winget` atom's probe, and how an
/// upgrade of one scope's packages tells whose a package that waits is.
///
/// What it writes is winget's own and nothing a plan manages: a log of
/// the run under winget's own directory, and its copy of the source's
/// index where that is older than winget's interval.
pub(crate) async fn installed_in(package: &Package) -> Result<WingetState, WingetStateError> {
    let mut command = list(package);
    let listing = command.outcome().await?;
    let said = printed(&listing.stdout, &listing.stderr);
    // What winget printed decides nothing, and is kept for a person:
    // a source that failed in a search is a warning here alone.
    debug!(command = %command, status = %listing.status, said = %said, "winget listed");
    installed(listing.status.code()).map_err(|no_answer| WingetStateError::Listing {
        command: command.to_string(),
        no_answer,
        said,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WingetChange {
    Install { package: Package },
    Uninstall { package: Package },
}

impl Display for WingetChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WingetChange::Install { package } => write!(f, "Winget::Install({package})"),
            WingetChange::Uninstall { package } => write!(f, "Winget::Uninstall({package})"),
        }
    }
}

impl ResourceChangeTrait for WingetChange {
    fn kind(&self) -> ChangeKind {
        match self {
            WingetChange::Install { .. } => ChangeKind::Added,
            WingetChange::Uninstall { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Winget;

#[async_trait]
impl ResourceType for Winget {
    const ID: &'static str = "winget";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Windows];

    type Params = WingetParams;
    type Resource = WingetResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let WingetParams { package, absent } = params;
        let atom = match absent {
            true => WingetResource::Absent { package },
            false => WingetResource::Present { package },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), atom)]
    }

    /// `winget` runs on a booted Windows, in a session of a person who
    /// has signed in to it.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// No lock holds a winget package, so an install is never pinned: it
    /// takes the version the source serves that day.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource {
            WingetResource::Present { .. } => {
                crate::Fetch::NotPinned(crate::NotPinned::PackageOfNoLock)
            }
            WingetResource::Absent { .. } => crate::Fetch::Nothing,
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the package is not installed in the scope.
        let nothing_there = matches!(state, WingetState::NotInstalled);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A package lusid installed is uninstalled, by the atom that wants
    /// it gone, in the scope its key says: the package alone. What its
    /// install brought with it stays, since winget names a package's
    /// dependencies in text alone and no entry records them. A key whose
    /// name is no full id is none this type made, and waits.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        let id = made.key.name();
        if made.key.aspect().is_some() || !made.first.made() || why_no_full_id(id).is_some() {
            return Undo::Wait;
        }
        Undo::Remove(WingetResource::Absent {
            package: Package {
                id: id.to_owned(),
                scope: WingetScope::of_sudo(made.key.scope() == Scope::System),
            },
        })
    }

    /// `winget uninstall` runs the package's own uninstaller, which
    /// deletes what the package installed.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The package's id, in the user's scope for a package of the
    /// user's and with none for one of the machine's: one id in the two
    /// scopes is two things on one machine.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let Package { id, scope } = resource.package();
        AtomKey::new(Self::ID, id).in_scope(Scope::of_user(!scope.is_the_machine_s()))
    }

    type State = WingetState;
    type StateError = WingetStateError;

    /// The probe starts `winget`, which lusid does not install: on a
    /// machine without it the atom cannot be probed yet.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, WingetStateError::Command(error) if error.program_not_found())
    }

    /// Whether the package is installed in its scope ([`installed_in`]).
    ///
    /// Note(cc): no test of the suite holds that the probe leaves the
    /// machine's packages as they were, since the suite installs none.
    /// The check is by hand, on a Windows machine: winget's own list of
    /// what is installed, before a first apply and after a last.
    /// Trigger: a suite with a source of its own to install from.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        installed_in(resource.package()).await
    }

    type Change = WingetChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (WingetResource::Present { .. }, WingetState::Installed)
            | (WingetResource::Absent { .. }, WingetState::NotInstalled) => None,
            (WingetResource::Present { package }, WingetState::NotInstalled) => {
                Some(WingetChange::Install {
                    package: package.clone(),
                })
            }
            (WingetResource::Absent { package }, WingetState::Installed) => {
                Some(WingetChange::Uninstall {
                    package: package.clone(),
                })
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let operation = match change {
            WingetChange::Install { package } => WingetOperation::Install { package },
            WingetChange::Uninstall { package } => WingetOperation::Uninstall { package },
        };
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Winget(operation),
        )]
    }
}

#[cfg(test)]
fn package(id: &str, scope: WingetScope) -> Package {
    let id = id.to_owned();
    Package { id, scope }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    fn params(id: &str, scope: WingetScope, absent: bool) -> WingetParams {
        let package = package(id, scope);
        WingetParams { package, absent }
    }

    /// The key holds the scope, so one id in the two scopes is two keys,
    /// and what the item wants of the package is no part of it. An id is
    /// kept in the case its item writes it.
    #[test]
    fn a_winget_atom_s_key_is_its_package_s_id_in_its_scope_and_one_id_in_the_two_scopes_is_two_keys()
     {
        let own = written_keys::<Winget>(params("jqlang.jq", WingetScope::User, false));
        assert_eq!(own, ["winget@user:jqlang.jq"]);
        let machine = written_keys::<Winget>(params("jqlang.jq", WingetScope::Machine, false));
        assert_eq!(machine, ["winget:jqlang.jq"]);
        assert_ne!(own[0], machine[0]);

        assert_eq!(
            written_keys::<Winget>(params("jqlang.jq", WingetScope::User, true)),
            ["winget@user:jqlang.jq"]
        );
        assert_eq!(
            written_keys::<Winget>(params("jqlang.jq", WingetScope::Machine, true)),
            ["winget:jqlang.jq"]
        );
        assert_eq!(
            written_keys::<Winget>(params(
                "Microsoft.VisualStudio.2022.BuildTools",
                WingetScope::Machine,
                false
            )),
            ["winget:Microsoft.VisualStudio.2022.BuildTools"]
        );
    }

    #[test]
    fn two_winget_atoms_of_one_key_agree_where_both_want_the_package_installed_and_differ_where_one_wants_it_gone()
     {
        let item = |absent| ResourceParams::Winget(params("jqlang.jq", WingetScope::User, absent));
        let key = "winget@user:jqlang.jq";
        assert_eq!(
            agreement(item(false), item(false)),
            [format!("{key} agrees")]
        );
        assert_eq!(
            agreement(item(false), item(true)),
            [format!("{key} differs")]
        );
    }
}

/// What `winget list --id MikeFarah.yq --exact --source winget --scope
/// <scope> --accept-source-agreements --disable-interactivity` gave on
/// two machines of Windows 11 with winget v1.30.320, each code as
/// PowerShell printed `$LASTEXITCODE` after it: one in a standard
/// user's session over SSH, and one in an administrator's. The package
/// is at 4.55.1, a portable program with no dependencies.
///
/// A listing that found the package printed a table, which the probe
/// does not read:
///
/// ```text
/// Name Id           Version
/// -------------------------
/// yq   MikeFarah.yq 4.55.1
/// ```
///
/// One that found none printed "No installed package found matching
/// input criteria."
#[cfg(test)]
mod read_on {
    use lusid_operation::operations::winget::WingetScope::{self, Machine, User};

    /// One listing: the scope it asked for, the scope that held the
    /// package then, if one did, and how it exited.
    pub struct Listing {
        pub asked: WingetScope,
        pub held: Option<WingetScope>,
        pub code: i32,
    }

    const fn listing(asked: WingetScope, held: Option<WingetScope>, code: i32) -> Listing {
        Listing { asked, held, code }
    }

    /// The standard user's session: before the install, then with the
    /// package installed for the user by a standard user's apply.
    pub const IN_A_STANDARD_USER_S_SESSION: [Listing; 4] = [
        listing(User, None, -1978335212),
        listing(Machine, None, -1978335212),
        listing(User, Some(User), 0),
        listing(Machine, Some(User), -1978335212),
    ];

    /// The administrator's session: before the install, then with the
    /// package installed for the machine by an administrator's apply.
    pub const IN_AN_ADMINISTRATOR_S_SESSION: [Listing; 4] = [
        listing(User, None, -1978335212),
        listing(Machine, None, -1978335212),
        listing(Machine, Some(Machine), 0),
        listing(User, Some(Machine), -1978335212),
    ];
}

#[cfg(test)]
mod reading_tests {
    use super::*;

    /// The listings two Windows machines gave: one of the scope that
    /// held the package reads as installed, in the user's scope and in
    /// the machine's, and one of a machine that held none as not
    /// installed, in either session. A scope's listing holds that
    /// scope's packages alone: while one scope held the package, the
    /// other's listing reads as not installed.
    #[test]
    fn the_recorded_listing_of_a_package_in_each_scope_reads_as_installed_and_of_none_as_not_installed()
     {
        let sessions = [
            read_on::IN_A_STANDARD_USER_S_SESSION,
            read_on::IN_AN_ADMINISTRATOR_S_SESSION,
        ];
        for read_on::Listing { asked, held, code } in sessions.into_iter().flatten() {
            let wanted = match held == Some(asked) {
                true => WingetState::Installed,
                false => WingetState::NotInstalled,
            };
            assert_eq!(installed(Some(code)), Ok(wanted), "{asked:?} with {held:?}");
        }
        // The code is winget's 0x8A150014, as its page writes it.
        assert_eq!(NO_PACKAGES_FOUND.cast_unsigned(), 0x8A15_0014);
    }

    /// Any other ending is no answer, and the probe fails by name with
    /// the code as winget's page writes it: a source's agreements not
    /// accepted (0x8A150046), a `winget` started with no `SystemRoot`
    /// in its environment (0x8A150001, read on Windows 11), a plain 1,
    /// and an ending with no code. None reads as a package that is not
    /// installed, and none says the atom cannot be probed yet.
    #[test]
    fn a_listing_that_ended_any_other_way_gives_no_answer_and_fails_the_probe_by_its_code() {
        for (code, said) in [
            (
                Some(-1978335162),
                "it exited with 0x8A150046, which is neither 0, a package found, nor 0x8A150014, none found",
            ),
            (
                Some(-1978335231),
                "it exited with 0x8A150001, which is neither 0, a package found, nor 0x8A150014, none found",
            ),
            (
                Some(1),
                "it exited with 0x00000001, which is neither 0, a package found, nor 0x8A150014, none found",
            ),
            (None, "it ended with no exit code"),
        ] {
            let no_answer = installed(code).expect_err("no answer");
            assert_eq!(no_answer.to_string(), said);
            let error = |said: String| WingetStateError::Listing {
                command: "winget list --id jqlang.jq".into(),
                no_answer,
                said,
            };
            // What winget printed stands on a line after the words, its
            // stdout and then its stderr, and nothing where it printed
            // nothing, as a `winget` that did not start as it should.
            let told = error(printed(
                b"Failed when opening source(s)\r\n",
                b" Access is denied.\n",
            ));
            assert_eq!(
                told.to_string(),
                format!(
                    "winget's listing gave no answer (`winget list --id jqlang.jq`): {said}\nFailed when opening source(s)\nAccess is denied."
                )
            );
            let error = error(printed(b"", b"\r\n"));
            assert_eq!(
                error.to_string(),
                format!("winget's listing gave no answer (`winget list --id jqlang.jq`): {said}")
            );
            assert!(!Winget::cannot_probe_yet(&error));
        }
    }
}

#[cfg(test)]
mod versions_tests {
    use super::*;

    /// A part of what `winget dscv3 package --export` printed on a
    /// Windows 11 machine with winget v1.30.320, in a standard user's
    /// session over SSH, told `{"source":"winget","useLatest":false,
    /// "acceptAgreements":true}` on its stdin: four of its 21 lines,
    /// each as it was printed, with the line's end. It exited 0, and
    /// wrote nothing on its stderr.
    const FROM_A_STANDARD_USER_S_SESSION: &str = "{\"id\":\"Git.Git\",\"source\":\"winget\",\"version\":\"2.56.1.2\"}\r\n{\"id\":\"Microsoft.AppInstaller\",\"source\":\"winget\",\"version\":\"1.30.319.0\"}\r\n{\"id\":\"Microsoft.VCRedist.2015+.x64\",\"source\":\"winget\",\"version\":\"14.44.35211.0\"}\r\n{\"id\":\"Rustlang.Rustup\",\"source\":\"winget\",\"version\":\"1.29.4\"}\r\n";

    /// A part of what the same `winget` printed on another machine of
    /// the same Windows and winget, in an administrator's session: three
    /// of its 36 lines. One version is winget's guess, which holds a
    /// space.
    const FROM_AN_ADMINISTRATOR_S_SESSION: &str = "{\"id\":\"MSYS2.MSYS2\",\"source\":\"winget\",\"version\":\"20260611\"}\r\n{\"id\":\"Python.Launcher\",\"source\":\"winget\",\"version\":\"< 3.15.2\"}\r\n{\"id\":\"jqlang.jq\",\"source\":\"winget\",\"version\":\"1.8.2\"}\r\n";

    /// What the same `winget` printed on the second machine with nothing
    /// on its stdin: one of its 36 lines. It exited 0. On the first
    /// machine it ended with winget's 0x8A150046 and printed no line:
    /// with no source named it reads every source, and that machine's
    /// user has not accepted the Microsoft Store's agreement.
    const TOLD_NOTHING: &str = "{\"id\":\"Casey.Just\",\"source\":\"winget\"}\r\n";

    fn read(exported: &str) -> Vec<(String, String)> {
        let versions = read_versions(exported.as_bytes()).expect("the list reads");
        versions.into_iter().collect()
    }

    fn held(packages: &[(&str, &str)]) -> Vec<(String, String)> {
        let owned =
            |(package, version): &(&str, &str)| ((*package).to_owned(), (*version).to_owned());
        packages.iter().map(owned).collect()
    }

    /// What a Windows machine's winget printed reads as a version list:
    /// each package by its id in winget's source, in the order of the
    /// ids, at the version winget wrote, a guess of winget's among
    /// them.
    #[test]
    fn a_list_a_windows_machine_s_winget_printed_reads_as_a_version_list_of_its_packages_each_named_by_its_id()
     {
        assert_eq!(
            read(FROM_A_STANDARD_USER_S_SESSION),
            held(&[
                ("Git.Git", "2.56.1.2"),
                ("Microsoft.AppInstaller", "1.30.319.0"),
                ("Microsoft.VCRedist.2015+.x64", "14.44.35211.0"),
                ("Rustlang.Rustup", "1.29.4"),
            ])
        );
        assert_eq!(
            read(FROM_AN_ADMINISTRATOR_S_SESSION),
            held(&[
                ("MSYS2.MSYS2", "20260611"),
                ("Python.Launcher", "< 3.15.2"),
                ("jqlang.jq", "1.8.2"),
            ])
        );
    }

    /// A winget that printed no line gives a list of no package: a
    /// machine none of whose installed programs winget matches to a
    /// package of its source. No machine gave it: by winget's source
    /// the export then writes nothing and exits 0. One id on two lines
    /// is one package at both versions, in winget's order, which no
    /// machine gave either.
    #[test]
    fn a_winget_list_of_no_line_reads_as_a_list_of_no_package_and_one_id_on_two_lines_as_one_package_at_both_versions()
     {
        assert_eq!(read(""), held(&[]));
        assert_eq!(read("\r\n"), held(&[]));
        let twice = concat!(
            r#"{"id":"Python.Python.3","source":"winget","version":"3.12.10"}"#,
            "\r\n",
            r#"{"id":"Python.Python.3","source":"winget","version":"3.14.10"}"#,
            "\r\n",
            r#"{"id":"jqlang.jq","source":"winget","version":"1.8.2"}"#,
            "\r\n",
        );
        assert_eq!(
            read(twice),
            held(&[
                ("Python.Python.3", "3.12.10 3.14.10"),
                ("jqlang.jq", "1.8.2"),
            ])
        );
    }

    /// A reading that is no such list fails by winget's name, with the
    /// line, and none reads as a machine with nothing installed: what a
    /// winget told nothing printed, whose lines hold no version, the
    /// table `winget list` prints, a line with no id, with no source or
    /// with a version that is no text, a list cut in the middle of a
    /// line, a line of another source's, and an id or a version of no
    /// text.
    #[test]
    fn a_reading_that_is_no_winget_list_fails_the_reading_by_name() {
        let said = |reading: &str| {
            let error = read_versions(reading.as_bytes()).expect_err(reading);
            error.to_string()
        };
        let not_read = "winget's list of installed packages could not be read: the export";

        // A winget told nothing lists each package with no version.
        let no_version = r#"{"id":"Casey.Just","source":"winget"}"#;
        let no_package = format!("{not_read} printed a line that is no package at a version: ");
        let told_nothing = said(TOLD_NOTHING);
        assert!(
            told_nothing.starts_with(&format!(
                "{no_package}{no_version}: missing field `version`"
            )),
            "{told_nothing}"
        );
        for reading in [
            "Name Id           Version\r\n-------------------------\r\nyq   MikeFarah.yq 4.55.1\r\n",
            "No installed package found matching input criteria.",
            "[]",
            r#"{"source":"winget","version":"1.8.2"}"#,
            r#"{"id":"jqlang.jq","version":"1.8.2"}"#,
            r#"{"id":"jqlang.jq","source":"winget","version":1}"#,
            r#"{"id":"jqlang.jq","source":"winget","version":null}"#,
            "{\"id\":\"Git.Git\",\"source\":\"winget\",\"version\":\"2.56.1.2\"}\r\n{\"id\":\"GitHub.cli\",\"sour",
        ] {
            let said = said(reading);
            assert!(said.starts_with(&no_package), "{reading}: {said}");
        }

        let of_the_store = r#"{"id":"9NBLGGH4NNS1","source":"msstore","version":"1.30.319.0"}"#;
        assert_eq!(
            said(of_the_store),
            format!(
                "{not_read} listed a package of another source than winget's own: {of_the_store}"
            )
        );
        for empty in [
            r#"{"id":"","source":"winget","version":"1.8.2"}"#,
            r#"{"id":"jqlang.jq","source":"winget","version":""}"#,
        ] {
            assert_eq!(
                said(empty),
                format!("{not_read} listed a package whose id or version is empty: {empty}")
            );
        }

        // The parser's own error is handed on as the cause.
        let error = read_versions(no_version.as_bytes()).expect_err("no version");
        let VersionsError::Winget(cause) = error else {
            panic!("the error is winget's: {error}");
        };
        let parser_s = std::error::Error::source(&cause).expect("a cause");
        assert!(parser_s.is::<serde_json::Error>(), "{parser_s}");

        // One id on two lines that do not follow each other is no list
        // of winget's, which sorts its lines by id.
        let apart = concat!(
            r#"{"id":"jqlang.jq","source":"winget","version":"1.8.1"}"#,
            "\n",
            r#"{"id":"Git.Git","source":"winget","version":"2.56.1.2"}"#,
            "\n",
            r#"{"id":"jqlang.jq","source":"winget","version":"1.8.2"}"#,
            "\n",
        );
        assert_eq!(
            said(apart),
            "winget's list of installed packages names jqlang.jq twice"
        );
    }

    /// A run takes a manager's list where it comes to an operation of
    /// that manager's. Each change of a `winget` atom, an install and
    /// an uninstall of a package of the user's and of the machine's, is
    /// an operation of winget's, so a run that covers a `winget` atom
    /// and changes its package takes winget's list.
    #[test]
    fn a_run_that_changes_a_winget_atom_s_package_comes_to_an_operation_of_winget_s_and_so_takes_its_list()
     {
        for scope in [WingetScope::User, WingetScope::Machine] {
            let package = package("jqlang.jq", scope);
            let wanted = WingetResource::Present {
                package: package.clone(),
            };
            let gone = WingetResource::Absent { package };
            for (atom, state) in [
                (&wanted, WingetState::NotInstalled),
                (&gone, WingetState::Installed),
            ] {
                let change = Winget::change(atom, &state).expect("a change");
                let operations = crate::key::leaves(Winget::operations(change));
                assert_eq!(operations.len(), 1, "{atom}");
                assert_eq!(
                    PackageManager::of(&operations[0]),
                    Some(PackageManager::Winget),
                    "{atom}"
                );
            }
        }
    }
}

#[cfg(test)]
mod word_tests {
    use indexmap::IndexMap;
    use rimu::{SourceId, Span};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn parsed(fields: &[(&str, Value)]) -> Result<WingetParams, ParseError> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        WingetParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("C:\\project", OsKind::Windows),
        )
        .map_err(Spanned::into_inner)
    }

    fn id(id: &str) -> (&'static str, Value) {
        ("id", Value::String(id.into()))
    }

    fn atoms(params: WingetParams) -> Vec<String> {
        let leaves = crate::key::leaves(Winget::resources(params));
        leaves.iter().map(WingetResource::to_string).collect()
    }

    /// The mark says the scope: an item with no `sudo`, or `sudo:
    /// false`, names a package of the user's, and one marked `sudo:
    /// true` a package of the machine's. So no pair of a scope and a
    /// mark disagrees. An item that writes a `scope` is refused at that
    /// key, which the type does not take, and a mark that is no boolean
    /// at the mark.
    #[test]
    fn a_winget_item_s_mark_says_its_scope_and_an_item_that_writes_a_scope_is_refused() {
        let sudo = |sudo| ("sudo", Value::Boolean(sudo));
        let state = |word: &str| ("state", Value::String(word.into()));

        for own in [
            vec![id("jqlang.jq")],
            vec![id("jqlang.jq"), sudo(false), state("present")],
        ] {
            let params = parsed(&own).expect("the item parses");
            assert_eq!(params.to_string(), "Winget(id = jqlang.jq, scope = user)");
            assert_eq!(atoms(params), ["Winget(id = jqlang.jq, scope = user)"]);
        }
        let machine = parsed(&[id("jqlang.jq"), sudo(true)]).expect("the item parses");
        assert_eq!(
            machine.to_string(),
            "Winget(id = jqlang.jq, scope = machine)"
        );
        assert!(crate::key::leaves(Winget::resources(machine))[0].sudo());

        let gone = parsed(&[id("jqlang.jq"), sudo(true), state("absent")]).expect("it parses");
        assert_eq!(
            gone.to_string(),
            "Winget(id = jqlang.jq, scope = machine, state = absent)"
        );
        assert_eq!(
            atoms(gone),
            ["Winget::Absent(id = jqlang.jq, scope = machine)"]
        );
        let gone = parsed(&[id("jqlang.jq"), state("absent")]).expect("it parses");
        assert_eq!(
            atoms(gone),
            ["Winget::Absent(id = jqlang.jq, scope = user)"]
        );

        let scope = ("scope", Value::String("machine".into()));
        let error = parsed(&[id("jqlang.jq"), scope]).expect_err("a scope is no param");
        assert_eq!(error.to_string(), "Unknown field \"scope\"");
        for refused in [state("zapped"), ("sudo", Value::String("machine".into()))] {
            let name = refused.0;
            let error = parsed(&[id("jqlang.jq"), refused]).expect_err("refused");
            let ParseError::Field { key, .. } = error else {
                panic!("the error is the field's: {error}");
            };
            assert_eq!(key, name);
        }
    }

    /// A package is named by its full id. A name, a search word, an id
    /// with a part too many or too long, one that holds a character no
    /// id holds, the id winget gives a package no source knows, and a
    /// word winget would read as an option are each refused at the id.
    #[test]
    fn a_winget_item_names_its_package_by_its_full_id_and_never_by_a_name_or_a_search_word() {
        for full in [
            "jqlang.jq",
            "Microsoft.VisualStudio.2022.BuildTools",
            "7zip.7zip",
            "a.b.c.d.e.f.g.h",
            "Publisher-Name.Package_Name+1",
        ] {
            assert_eq!(why_no_full_id(full), None, "{full}");
            parsed(&[id(full)]).unwrap_or_else(|error| panic!("{full}: {error}"));
        }
        let long_part = format!("Publisher.{}", "x".repeat(33));
        let long_id = ["x".repeat(32).as_str(); 4].join(".");
        assert_eq!(long_id.len(), 131);
        for no_id in [
            "",
            "jq",
            "jq json",
            "jqlang jq",
            "jqlang.",
            ".jq",
            "jqlang..jq",
            "a.b.c.d.e.f.g.h.i",
            long_part.as_str(),
            long_id.as_str(),
            "jqlang/jq",
            "jqlang.jq*",
            "jqlang.j\0q",
            "jqlang.jq\n",
            r"ARP\Machine\X64\jq",
            r"MSIX\Microsoft.DesktopAppInstaller_8wekyb3d8bbwe",
        ] {
            let error = parsed(&[id(no_id)]).expect_err(no_id);
            let ParseError::Field { key, error } = error else {
                panic!("{no_id:?}: the error is the field's: {error}");
            };
            assert_eq!(key, "id");
            let said = error.into_inner().to_string();
            assert!(
                said.contains("a winget package is named by its full id, as `Publisher.Package`"),
                "{no_id:?}: {said}"
            );
        }
        let error = parsed(&[id("--force.x")]).expect_err("an option");
        assert!(
            error
                .to_string()
                .contains("an id that starts with `-` is one winget would read as an option"),
            "{error}"
        );
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;

    fn atom(scope: WingetScope, absent: bool) -> WingetResource {
        let package = package("jqlang.jq", scope);
        match absent {
            true => WingetResource::Absent { package },
            false => WingetResource::Present { package },
        }
    }

    /// Each pair of wanted and found, for a package of each scope: an
    /// install where a wanted package is not installed, an uninstall
    /// where one wanted gone is, and none for the other two. Each change
    /// is one operation, of the package alone and in its scope.
    #[test]
    fn a_winget_atom_s_change_is_an_install_an_uninstall_or_none_for_each_pair_of_wanted_and_found()
    {
        use WingetState::{Installed, NotInstalled};
        for (scope, word) in [
            (WingetScope::User, "user"),
            (WingetScope::Machine, "machine"),
        ] {
            let change = |absent, state: WingetState| Winget::change(&atom(scope, absent), &state);
            assert!(change(false, Installed).is_none());
            assert!(change(true, NotInstalled).is_none());

            let install = change(false, NotInstalled).expect("an install");
            assert_eq!(install.kind(), ChangeKind::Added);
            let said = format!("Winget::Install(id = jqlang.jq, scope = {word})");
            assert_eq!(install.to_string(), said);
            let operations = crate::key::leaves(Winget::operations(install));
            let lowered: Vec<String> = operations.iter().map(Operation::to_string).collect();
            assert_eq!(lowered, [said]);

            let uninstall = change(true, Installed).expect("an uninstall");
            assert_eq!(uninstall.kind(), ChangeKind::Removed);
            let said = format!("Winget::Uninstall(id = jqlang.jq, scope = {word})");
            assert_eq!(uninstall.to_string(), said);
            let operations = crate::key::leaves(Winget::operations(uninstall));
            let lowered: Vec<String> = operations.iter().map(Operation::to_string).collect();
            assert_eq!(lowered, [said]);
        }
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;
    use crate::{Resource, UnderSudo};

    /// A package of the user's is the user's side's, for its probe and
    /// its change, and one of the machine's the machine's side's, and so
    /// is each one's operation.
    #[test]
    fn a_package_of_the_user_s_is_the_user_s_side_s_and_one_of_the_machine_s_the_machine_s() {
        for (scope, machine_s) in [(WingetScope::User, false), (WingetScope::Machine, true)] {
            for absent in [false, true] {
                let package = package("jqlang.jq", scope);
                let (atom, state) = match absent {
                    true => (WingetResource::Absent { package }, WingetState::Installed),
                    false => (
                        WingetResource::Present { package },
                        WingetState::NotInstalled,
                    ),
                };
                let change = Winget::change(&atom, &state).expect("a change");
                for operation in crate::key::leaves(Winget::operations(change)) {
                    assert_eq!(operation.under_sudo(), machine_s, "{operation}");
                }
                let atom = Resource::Winget(atom);
                let UnderSudo { probe, change } = atom.under_sudo();
                assert_eq!((probe, change), (machine_s, machine_s), "{atom}");
                assert!(!atom.never_as_root(), "{atom}");
            }
        }
    }

    /// Lusid does not install winget: a machine without it is one where
    /// the atom cannot be probed yet.
    #[tokio::test]
    async fn a_winget_atom_cannot_be_probed_yet_where_winget_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Winget::cannot_probe_yet(&error.into())).await;
    }

    #[test]
    fn a_winget_atom_is_a_plan_error_offline() {
        let params = WingetParams {
            package: package("jqlang.jq", WingetScope::User),
            absent: false,
        };
        assert_eq!(
            crate::key::offline_answers::<Winget>(params),
            [Offline::PlanError]
        );
    }

    #[test]
    fn a_winget_atom_s_fetch_is_not_pinned_and_one_that_wants_its_package_gone_fetches_nothing() {
        for scope in [WingetScope::User, WingetScope::Machine] {
            let package = package("jqlang.jq", scope);
            let present = WingetResource::Present {
                package: package.clone(),
            };
            assert_eq!(
                Winget::fetch(&present),
                crate::Fetch::NotPinned(crate::NotPinned::PackageOfNoLock)
            );
            let gone = WingetResource::Absent { package };
            assert_eq!(Winget::fetch(&gone), crate::Fetch::Nothing);
        }
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_winget_package_that_is_not_installed_reads_as_made_and_one_installed_as_found() {
        let package = package("jqlang.jq", WingetScope::User);
        let wanted = WingetResource::Present {
            package: package.clone(),
        };
        assert_eq!(
            Winget::first(&wanted, &WingetState::NotInstalled),
            First::Thing(Did::Made)
        );
        assert_eq!(
            Winget::first(&wanted, &WingetState::Installed),
            First::Thing(Did::Found)
        );

        // An atom that wants the package gone is never made.
        let gone = WingetResource::Absent { package };
        assert_eq!(
            Winget::first(&gone, &WingetState::Installed),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Winget::first(&gone, &WingetState::NotInstalled),
            First::Thing(Did::Found)
        );
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;

    fn undo_of(key: &AtomKey, did: Did) -> Undo<WingetResource> {
        Winget::undo(&Made {
            key,
            sudo: key.scope() == Scope::System,
            first: First::Thing(did),
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    /// A package lusid installed is uninstalled by the atom that wants
    /// it gone, in the scope its key says and of the package alone. One
    /// lusid found has no undo, and neither has a key whose name is no
    /// full id.
    #[test]
    fn the_undo_of_a_winget_package_lusid_installed_wants_it_gone_in_its_key_s_scope_and_takes_nothing_with_it()
     {
        for (key, scope, word) in [
            (
                AtomKey::new("winget", "jqlang.jq").in_scope(Scope::User),
                WingetScope::User,
                "user",
            ),
            (
                AtomKey::new("winget", "jqlang.jq"),
                WingetScope::Machine,
                "machine",
            ),
        ] {
            let Undo::Remove(undo) = undo_of(&key, Did::Made) else {
                panic!("{key}: a package lusid installed has an undo");
            };
            let package = package("jqlang.jq", scope);
            assert_eq!(undo, WingetResource::Absent { package });
            assert_eq!(Winget::key(&undo, &""), key);
            assert_eq!(undo.sudo(), scope.is_the_machine_s());
            let change =
                Winget::change(&undo, &WingetState::Installed).expect("an installed one goes");
            assert_eq!(change.kind(), ChangeKind::Removed);
            let operations = crate::key::leaves(Winget::operations(change));
            let said: Vec<String> = operations.iter().map(Operation::to_string).collect();
            assert_eq!(
                said,
                [format!("Winget::Uninstall(id = jqlang.jq, scope = {word})")]
            );
            assert!(Winget::change(&undo, &WingetState::NotInstalled).is_none());
            for did in [Did::Found, Did::Changed] {
                assert_eq!(undo_of(&key, did), Undo::Wait, "{key}");
            }
        }
        for name in ["jq", r"ARP\Machine\X64\jq", "-x.y"] {
            let key = AtomKey::new("winget", name);
            assert_eq!(undo_of(&key, Did::Made), Undo::Wait, "{name}");
        }
        let aspect = AtomKey::new("winget", "jqlang.jq").with_aspect("version");
        assert_eq!(undo_of(&aspect, Did::Made), Undo::Wait);
    }
}
