//! User-facing resource types. See the crate README for the pipeline shape
//! and the conventions for adding a new resource.

use std::fmt::Display;
use std::path::{Path, PathBuf};

pub use crate::catalog::{CatalogEntry, catalog};
pub use crate::fetch::{Fetch, NotPinned};
pub use crate::first::{Did, First};
pub use crate::key::{AtomKey, AtomKeyError, Scope};
pub use crate::refused::Refused;
pub use crate::resources::*;
pub use crate::undo::{Made, Undo, UndoReach, WhyLeft, Wrote};
pub use crate::versions::{
    PackageManager, VersionStep, VersionSteps, Versions, VersionsError, left_steps,
};

use async_trait::async_trait;
use lusid_causality::CausalityTree;
use lusid_ctx::Context;
use lusid_fs::FsError;
use lusid_operation::Operation;
pub use lusid_operation::{Left, LeftPackage, LeftReason, Offline};
use lusid_params::{DeclaredParams, SourceName, in_a_file};
use lusid_system::OsKind;
use rimu::Span;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod catalog;
pub mod fetch;
pub mod first;
pub mod key;
pub mod probe;
pub mod refused;
mod resources;
pub mod undo;
pub mod versions;

use crate::resources::apt::{Apt, AptChange, AptParams, AptResource, AptState};
use crate::resources::apt_refresh::{
    AptRefresh, AptRefreshChange, AptRefreshParams, AptRefreshResource, AptRefreshState,
};
use crate::resources::apt_repo::{
    AptRepo, AptRepoChange, AptRepoParams, AptRepoResource, AptRepoState,
};
use crate::resources::apt_upgrade::{
    AptUpgrade, AptUpgradeChange, AptUpgradeParams, AptUpgradeResource, AptUpgradeState,
};
use crate::resources::aur::{Aur, AurChange, AurParams, AurResource, AurState};
use crate::resources::brew::{Brew, BrewChange, BrewParams, BrewResource, BrewState};
use crate::resources::brew_refresh::{
    BrewRefresh, BrewRefreshChange, BrewRefreshParams, BrewRefreshResource, BrewRefreshState,
};
use crate::resources::brew_upgrade::{
    BrewUpgrade, BrewUpgradeChange, BrewUpgradeParams, BrewUpgradeResource, BrewUpgradeState,
};
use crate::resources::command::{
    Command, CommandChange, CommandParams, CommandResource, CommandState,
};
use crate::resources::defaults::{
    Defaults, DefaultsChange, DefaultsParams, DefaultsResource, DefaultsState,
};
use crate::resources::directory::{
    Directory, DirectoryChange, DirectoryParams, DirectoryResource, DirectoryState, Under,
};
use crate::resources::file::{File, FileAspect, FileChange, FileParams, FileResource, FileState};
use crate::resources::flatpak::{
    Flatpak, FlatpakChange, FlatpakParams, FlatpakResource, FlatpakState,
};
use crate::resources::flatpak_remote::{
    FlatpakRemote, FlatpakRemoteChange, FlatpakRemoteParams, FlatpakRemoteResource,
    FlatpakRemoteState,
};
use crate::resources::git::{Git, GitChange, GitParams, GitResource, GitState};
use crate::resources::group::{Group, GroupChange, GroupParams, GroupResource, GroupState};
use crate::resources::launchd::{
    Launchd, LaunchdChange, LaunchdParams, LaunchdResource, LaunchdState,
};
use crate::resources::pacman::{Pacman, PacmanChange, PacmanParams, PacmanResource, PacmanState};
use crate::resources::pacman_upgrade::{
    PacmanUpgrade, PacmanUpgradeChange, PacmanUpgradeParams, PacmanUpgradeResource,
    PacmanUpgradeState,
};
use crate::resources::podman::{Podman, PodmanChange, PodmanParams, PodmanResource, PodmanState};
use crate::resources::registry::{
    Registry, RegistryChange, RegistryParams, RegistryResource, RegistryState,
};
use crate::resources::scheduled_task::{
    ScheduledTask, ScheduledTaskChange, ScheduledTaskParams, ScheduledTaskResource,
    ScheduledTaskState,
};
use crate::resources::secret::{Secret, SecretParams};
use crate::resources::systemd::{
    Systemd, SystemdChange, SystemdParams, SystemdResource, SystemdState,
};
use crate::resources::user::{User, UserChange, UserParams, UserResource, UserState};
use crate::resources::windows_service::{
    WindowsService, WindowsServiceChange, WindowsServiceParams, WindowsServiceResource,
    WindowsServiceState,
};
use crate::resources::winget::{Winget, WingetChange, WingetParams, WingetResource, WingetState};
use crate::resources::winget_upgrade::{
    WingetUpgrade, WingetUpgradeChange, WingetUpgradeParams, WingetUpgradeResource,
    WingetUpgradeState,
};

/// Coarse classification of a [`ResourceChange`], used by the apply pipeline
/// to size the per-epoch confirm prompt and label each pending change with one
/// of three buckets. Finer-grained intent (e.g. the specific change variant)
/// stays on the structured change itself; this is only the headline.
///
/// - [`Added`](Self::Added) - the change introduces new state on the target
///   (install a package, create a file/symlink/dir/user/group).
/// - [`Removed`](Self::Removed) - the change deletes existing state.
/// - [`Modified`](Self::Modified) - everything else (writes-over-existing,
///   mode/owner adjustments, vcs updates, service config tweaks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    Added,
    Removed,
    Modified,
}

/// Classify a resource's change value into the coarse [`ChangeKind`] bucket
/// shown in the confirm prompt summary.
///
/// Each resource module implements this on its own `*Change` type so the
/// add/remove/modify mapping lives next to the variants themselves - adding a
/// new variant cannot silently drift from the apply-time UI because the
/// match is local. The [`ResourceChange`] dispatcher implements this too, by
/// delegating to whichever per-resource variant it carries.
pub trait ResourceChangeTrait {
    fn kind(&self) -> ChangeKind;
}

/// The full pipeline for a single resource type.
///
/// Implementors are zero-sized marker types (e.g. `Apt`, `File`); all the real data lives
/// in the associated types. The flow for one plan item is:
///
/// `Params -> resources() -> State (via state()) -> change() -> operations()`
#[async_trait]
pub trait ResourceType {
    /// Stable identifier used as the `@resource/<ID>` module name in plans.
    const ID: &'static str;

    /// The systems this type is for. A plan that names the type for a
    /// machine whose declared OS is of none of them has a mistake, placed
    /// at the item, and nothing is probed.
    ///
    /// Every type says it, with no default, so that a new type says its
    /// systems on purpose. No kind stands for every system: a system
    /// lusid learns later is refused until the type names it.
    const SYSTEMS: &'static [OsKind];

    /// What of `params` a plan for a machine of `os` may not write, where
    /// the type is for that system and one of its params is not: a file's
    /// `mode` on Windows. Read from the declared system alone, never off a
    /// machine. `None` for a type that takes each of its params on each
    /// of its systems, as most do.
    fn refused_on(_params: &Self::Params, _os: OsKind) -> Option<Refused> {
        None
    }

    /// User-facing params struct, parsed directly from the plan's Rimu value
    /// via [`DeclaredParams`]. Each variant of the struct/enum corresponds to an
    /// allowed shape - the parser does shape validation and typed extraction
    /// in one pass, and the impl declares the shapes beside it, for the
    /// [`catalog`].
    type Params: DeclaredParams;

    /// Indivisible unit of managed state. One `Params` may produce many atoms (e.g. one
    /// per package in a packages list).
    type Resource;

    /// Expand params into one or more resource atoms, organised as a causality tree so
    /// intra-resource ordering (e.g. "chmod after write") can be declared via meta ids.
    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>>;

    /// Observed state of a single atom on the target machine.
    type State;

    /// Failures that can occur while observing state (command exec, parse errors, etc.).
    type StateError;

    /// Observe the current state of `resource` on the target machine.
    async fn state(
        ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError>;

    /// Whether a probe that failed with `error` met something the atom
    /// rests on that is not on the machine, such as the program the probe
    /// starts, or sources apt can read. Where something the atom requires
    /// is still to be applied, the atom cannot be probed yet, and a
    /// preview answers unknown for it. Where nothing is, the same error
    /// is a failed probe.
    ///
    /// The answer is read from what the probe met, as `error` holds it,
    /// and never from a message's text. A probe that can answer for a
    /// machine without the thing answers with a state, and returns no
    /// error.
    fn cannot_probe_yet(error: &Self::StateError) -> bool;

    /// The delta from `State` to the desired `Resource`.
    type Change: ResourceChangeTrait;

    /// Compute the change needed to reach `resource` from `state`. `None` means no-op.
    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change>;

    /// Lower a change into concrete operations (apt install, write file, …) to execute.
    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>>;

    /// What `resource` does on a machine that is not booted, read from
    /// the atom alone. A worker that is told it is offline asks it of each
    /// atom its run covers, before any probe.
    fn offline(resource: &Self::Resource) -> Offline;

    /// What `resource` fetches from outside the machine, and whether a
    /// locked machine takes it, read from the atom alone. The worker of
    /// a locked machine asks it of each atom its run covers, before any
    /// probe.
    fn fetch(resource: &Self::Resource) -> Fetch;

    /// What lusid did first to the thing `resource` manages, read from
    /// `state`, the atom's first probe: it made the thing, changed it or
    /// found it as wanted. A pure function of its two arguments.
    ///
    /// The type says here which of its probed states count as nothing
    /// there. The change's [`ChangeKind`] does not say it. Found is where
    /// [`Self::change`] gives none, and [`Did::read`] holds the rule.
    fn first(resource: &Self::Resource, state: &Self::State) -> First;

    /// The undo of a thing of this type that lusid made, as `made`, what
    /// a managed set's entry says of it. A pure function of `made`, and
    /// one of three answers.
    ///
    /// [`Undo::Remove`] holds the atom that wants the thing gone. A
    /// removal probes that atom and makes its change, so what a removal
    /// does to a thing is what a plan that wants it gone does.
    ///
    /// [`Undo::Leave`] is of a type whose things lusid never takes
    /// back: the thing stays, with no probe and no operation, the run
    /// says so and an apply drops its entry.
    ///
    /// [`Undo::Wait`] is of a type whose undo is not built, and of a
    /// key of the type that is never made, as an aspect of a thing: the
    /// thing stays, and its entry waits in the set.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource>;

    /// How far the removal [`Self::undo`] gives reaches on the machine
    /// ([`UndoReach`]). Every type says it, with no default, so that a
    /// new type's undo says which it is. A type whose undo removes
    /// nothing says [`UndoReach::Beyond`]: nothing reads the answer until
    /// its undo is built, and that undo then says it again.
    fn undo_reach() -> UndoReach;

    /// What an apply of `resource` leaves written of its thing, read from
    /// `state`, the atom's probe: what a managed set's entry holds, for
    /// the thing's undo to hold it against. `None` where the type says
    /// nothing of it, as most types do.
    fn wrote(_resource: &Self::Resource, _state: &Self::State) -> Option<Wrote> {
        None
    }

    /// For an undo, whose probe was `state` and gives no change: why the
    /// thing is left, where it is still there and is not lusid's to
    /// remove ([`WhyLeft`]). `None` where nothing is there, and for a type
    /// whose undo leaves nothing on its probe, as most types' do not.
    fn left(_resource: &Self::Resource, _state: &Self::State) -> Option<WhyLeft> {
        None
    }

    /// What the atom wants and an apply leaves, read from `state`, its
    /// probe: the packages an upgrade item finds waiting and does not
    /// move, as [`Left::Packages`], from a reading its manager documents
    /// as data. `None` where it leaves none, and for a type that is no
    /// upgrade of its manager's packages, as most are not.
    fn leaves(_state: &Self::State) -> Option<Left> {
        None
    }

    /// The packages an apply of `resource` adds, read from `state`, the
    /// atom's probe: what a managed set's entry holds of a package, for
    /// its undo to take with it. None for a type whose things are no
    /// packages, and where the probe says none.
    fn added(_resource: &Self::Resource, _state: &Self::State) -> Vec<String> {
        Vec::new()
    }

    /// What `resource` is on the machine: this type, what names the thing
    /// there and, where one item makes several atoms, which aspect of the
    /// thing this atom holds. Two atoms that manage one thing have one key,
    /// whatever else they ask of it.
    ///
    /// `path` is the written path of the item that declared the atom. A
    /// type whose atoms nothing on the machine names keys them by it, and
    /// every other type leaves it unread.
    fn key(resource: &Self::Resource, path: &impl Display) -> AtomKey;
}

/// Dispatcher over every resource's `Params` variant. Produced by the planner from the
/// `@resource/<id>` module a plan item refers to.
///
/// Note(cc): `Secret` is a thin specialisation of `File` (stricter default
/// permissions, single-case schema) that reuses File's `Resource`/`State`/
/// `Change`/`Operation` machinery. It therefore does not get its own
/// variant in `Resource`/`ResourceState`/`ResourceChange` - the atoms it
/// produces are ordinary `Resource::File` atoms. The provenance ("this
/// file was written for a @resource/secret plan item") is preserved only at
/// this `ResourceParams` layer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ResourceParams {
    Apt(AptParams),
    AptRefresh(AptRefreshParams),
    AptRepo(AptRepoParams),
    AptUpgrade(AptUpgradeParams),
    Aur(AurParams),
    File(FileParams),
    Directory(DirectoryParams),
    Brew(BrewParams),
    BrewRefresh(BrewRefreshParams),
    BrewUpgrade(BrewUpgradeParams),
    Defaults(DefaultsParams),
    Registry(RegistryParams),
    Winget(WingetParams),
    WingetUpgrade(WingetUpgradeParams),
    WindowsService(WindowsServiceParams),
    ScheduledTask(ScheduledTaskParams),
    Launchd(LaunchdParams),
    Flatpak(FlatpakParams),
    FlatpakRemote(FlatpakRemoteParams),
    Pacman(PacmanParams),
    PacmanUpgrade(PacmanUpgradeParams),
    Podman(PodmanParams),
    Command(CommandParams),
    Git(GitParams),
    Secret(SecretParams),
    Systemd(SystemdParams),
    User(UserParams),
    Group(GroupParams),
}

impl Display for ResourceParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use ResourceParams::*;
        match self {
            Apt(params) => params.fmt(f),
            AptRefresh(params) => params.fmt(f),
            AptRepo(params) => params.fmt(f),
            AptUpgrade(params) => params.fmt(f),
            Aur(params) => params.fmt(f),
            File(params) => params.fmt(f),
            Directory(params) => params.fmt(f),
            Brew(params) => params.fmt(f),
            BrewRefresh(params) => params.fmt(f),
            BrewUpgrade(params) => params.fmt(f),
            Defaults(params) => params.fmt(f),
            Registry(params) => params.fmt(f),
            Winget(params) => params.fmt(f),
            WingetUpgrade(params) => params.fmt(f),
            WindowsService(params) => params.fmt(f),
            ScheduledTask(params) => params.fmt(f),
            Launchd(params) => params.fmt(f),
            Flatpak(params) => params.fmt(f),
            FlatpakRemote(params) => params.fmt(f),
            Pacman(params) => params.fmt(f),
            PacmanUpgrade(params) => params.fmt(f),
            Podman(params) => params.fmt(f),
            Command(params) => params.fmt(f),
            Git(params) => params.fmt(f),
            Secret(params) => params.fmt(f),
            Systemd(params) => params.fmt(f),
            User(params) => params.fmt(f),
            Group(params) => params.fmt(f),
        }
    }
}

/// An atom: one indivisible thing lusid holds to a wanted state.
///
/// Two atoms are equal when they ask the same of the machine and reach it
/// the same way, which is every field equal: the state, each value, the
/// source of what a file holds as it is spelled, a list in its order, and
/// `sudo`. Two atoms of one [key](AtomKey) that are not equal are a plan
/// mistake, since one thing cannot be held to two wants. A field that is
/// neither what an item asks nor how it is reached does not belong in an
/// atom of a plan. The undo of a directory, which no plan makes, holds
/// one more: the bound of its probe, which the run that removes it sets
/// ([`Resource::removed_with`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resource {
    Apt(AptResource),
    AptRefresh(AptRefreshResource),
    AptRepo(AptRepoResource),
    AptUpgrade(AptUpgradeResource),
    Aur(AurResource),
    File(FileResource),
    Directory(DirectoryResource),
    Brew(BrewResource),
    BrewRefresh(BrewRefreshResource),
    BrewUpgrade(BrewUpgradeResource),
    Defaults(DefaultsResource),
    Registry(RegistryResource),
    Winget(WingetResource),
    WingetUpgrade(WingetUpgradeResource),
    WindowsService(WindowsServiceResource),
    ScheduledTask(ScheduledTaskResource),
    Launchd(LaunchdResource),
    Flatpak(FlatpakResource),
    FlatpakRemote(FlatpakRemoteResource),
    Pacman(PacmanResource),
    PacmanUpgrade(PacmanUpgradeResource),
    Podman(PodmanResource),
    Command(CommandResource),
    Git(GitResource),
    Systemd(SystemdResource),
    User(UserResource),
    Group(GroupResource),
}

impl Display for Resource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use Resource::*;
        match self {
            Apt(apt) => apt.fmt(f),
            AptRefresh(apt_refresh) => apt_refresh.fmt(f),
            AptRepo(apt_repo) => apt_repo.fmt(f),
            AptUpgrade(apt_upgrade) => apt_upgrade.fmt(f),
            Aur(aur) => aur.fmt(f),
            File(file) => file.fmt(f),
            Directory(directory) => directory.fmt(f),
            Brew(brew) => brew.fmt(f),
            BrewRefresh(brew_refresh) => brew_refresh.fmt(f),
            BrewUpgrade(brew_upgrade) => brew_upgrade.fmt(f),
            Defaults(defaults) => defaults.fmt(f),
            Registry(registry) => registry.fmt(f),
            Winget(winget) => winget.fmt(f),
            WingetUpgrade(winget_upgrade) => winget_upgrade.fmt(f),
            WindowsService(windows_service) => windows_service.fmt(f),
            ScheduledTask(scheduled_task) => scheduled_task.fmt(f),
            Launchd(launchd) => launchd.fmt(f),
            Flatpak(flatpak) => flatpak.fmt(f),
            FlatpakRemote(flatpak_remote) => flatpak_remote.fmt(f),
            Pacman(pacman) => pacman.fmt(f),
            PacmanUpgrade(pacman_upgrade) => pacman_upgrade.fmt(f),
            Podman(podman) => podman.fmt(f),
            Command(command) => command.fmt(f),
            Git(git) => git.fmt(f),
            Systemd(systemd) => systemd.fmt(f),
            User(user) => user.fmt(f),
            Group(group) => group.fmt(f),
        }
    }
}

/// Where an atom starts `sudo`: [`Resource::under_sudo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnderSudo {
    /// Its probe runs under `sudo`.
    pub probe: bool,

    /// Its change runs under `sudo`, where it has one to make.
    pub change: bool,
}

/// Dispatcher over every resource's observed `State`.
///
/// Invariant: the variant always matches the originating `Resource` variant - see
/// [`Resource::change`] for the enforcement point.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ResourceState {
    Apt(AptState),
    AptRefresh(AptRefreshState),
    AptRepo(AptRepoState),
    AptUpgrade(AptUpgradeState),
    Aur(AurState),
    File(FileState),
    Directory(DirectoryState),
    Brew(BrewState),
    BrewRefresh(BrewRefreshState),
    BrewUpgrade(BrewUpgradeState),
    Defaults(DefaultsState),
    Registry(RegistryState),
    Winget(WingetState),
    WingetUpgrade(WingetUpgradeState),
    WindowsService(WindowsServiceState),
    ScheduledTask(ScheduledTaskState),
    Launchd(LaunchdState),
    Flatpak(FlatpakState),
    FlatpakRemote(FlatpakRemoteState),
    Pacman(PacmanState),
    PacmanUpgrade(PacmanUpgradeState),
    Podman(PodmanState),
    Command(CommandState),
    Git(GitState),
    Systemd(SystemdState),
    User(UserState),
    Group(GroupState),
}

impl Display for ResourceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use ResourceState::*;
        match self {
            Apt(apt) => apt.fmt(f),
            AptRefresh(apt_refresh) => apt_refresh.fmt(f),
            AptRepo(apt_repo) => apt_repo.fmt(f),
            AptUpgrade(apt_upgrade) => apt_upgrade.fmt(f),
            Aur(aur) => aur.fmt(f),
            File(file) => file.fmt(f),
            Directory(directory) => directory.fmt(f),
            Brew(brew) => brew.fmt(f),
            BrewRefresh(brew_refresh) => brew_refresh.fmt(f),
            BrewUpgrade(brew_upgrade) => brew_upgrade.fmt(f),
            Defaults(defaults) => defaults.fmt(f),
            Registry(registry) => registry.fmt(f),
            Winget(winget) => winget.fmt(f),
            WingetUpgrade(winget_upgrade) => winget_upgrade.fmt(f),
            WindowsService(windows_service) => windows_service.fmt(f),
            ScheduledTask(scheduled_task) => scheduled_task.fmt(f),
            Launchd(launchd) => launchd.fmt(f),
            Flatpak(flatpak) => flatpak.fmt(f),
            FlatpakRemote(flatpak_remote) => flatpak_remote.fmt(f),
            Pacman(pacman) => pacman.fmt(f),
            PacmanUpgrade(pacman_upgrade) => pacman_upgrade.fmt(f),
            Podman(podman) => podman.fmt(f),
            Command(command) => command.fmt(f),
            Git(git) => git.fmt(f),
            Systemd(systemd) => systemd.fmt(f),
            User(user) => user.fmt(f),
            Group(group) => group.fmt(f),
        }
    }
}

/// Dispatcher over any per-resource `StateError`. The wrapped error carries the original
/// span/context; the variant just tells you which resource family failed.
#[derive(Error, Debug)]
pub enum ResourceStateError {
    #[error("apt state error: {0}")]
    Apt(#[from] <Apt as ResourceType>::StateError),

    #[error("apt-refresh state error: {0}")]
    AptRefresh(#[from] <AptRefresh as ResourceType>::StateError),

    #[error("apt-repo state error: {0}")]
    AptRepo(#[from] <AptRepo as ResourceType>::StateError),

    #[error("apt-upgrade state error: {0}")]
    AptUpgrade(#[from] <AptUpgrade as ResourceType>::StateError),

    #[error("aur state error: {0}")]
    Aur(#[from] <Aur as ResourceType>::StateError),

    #[error("file state error: {0}")]
    File(#[from] <File as ResourceType>::StateError),

    #[error("directory state error: {0}")]
    Directory(#[from] <Directory as ResourceType>::StateError),

    #[error("brew state error: {0}")]
    Brew(#[from] <Brew as ResourceType>::StateError),

    #[error("brew-refresh state error: {0}")]
    BrewRefresh(#[from] <BrewRefresh as ResourceType>::StateError),

    #[error("brew-upgrade state error: {0}")]
    BrewUpgrade(#[from] <BrewUpgrade as ResourceType>::StateError),

    #[error("defaults state error: {0}")]
    Defaults(#[from] <Defaults as ResourceType>::StateError),

    #[error("registry state error: {0}")]
    Registry(#[from] <Registry as ResourceType>::StateError),

    #[error("winget state error: {0}")]
    Winget(#[from] <Winget as ResourceType>::StateError),

    #[error("winget-upgrade state error: {0}")]
    WingetUpgrade(#[from] <WingetUpgrade as ResourceType>::StateError),

    #[error("windows-service state error: {0}")]
    WindowsService(#[from] <WindowsService as ResourceType>::StateError),

    #[error("scheduled-task state error: {0}")]
    ScheduledTask(#[from] <ScheduledTask as ResourceType>::StateError),

    #[error("launchd state error: {0}")]
    Launchd(#[from] <Launchd as ResourceType>::StateError),

    #[error("flatpak state error: {0}")]
    Flatpak(#[from] <Flatpak as ResourceType>::StateError),

    #[error("flatpak-remote state error: {0}")]
    FlatpakRemote(#[from] <FlatpakRemote as ResourceType>::StateError),

    #[error("pacman state error: {0}")]
    Pacman(#[from] <Pacman as ResourceType>::StateError),

    #[error("pacman-upgrade state error: {0}")]
    PacmanUpgrade(#[from] <PacmanUpgrade as ResourceType>::StateError),

    #[error("podman state error: {0}")]
    Podman(#[from] <Podman as ResourceType>::StateError),

    #[error("command state error: {0}")]
    Command(#[from] <Command as ResourceType>::StateError),

    #[error("git state error: {0}")]
    Git(#[from] <Git as ResourceType>::StateError),

    #[error("systemd state error: {0}")]
    Systemd(#[from] <Systemd as ResourceType>::StateError),

    #[error("user state error: {0}")]
    User(#[from] <User as ResourceType>::StateError),

    #[error("group state error: {0}")]
    Group(#[from] <Group as ResourceType>::StateError),
}

impl ResourceStateError {
    /// Whether the probe met something its atom rests on that is not on
    /// the machine: [`ResourceType::cannot_probe_yet`], asked of the type
    /// whose probe failed.
    pub fn cannot_probe_yet(&self) -> bool {
        match self {
            ResourceStateError::Apt(error) => Apt::cannot_probe_yet(error),
            ResourceStateError::AptRefresh(error) => AptRefresh::cannot_probe_yet(error),
            ResourceStateError::AptRepo(error) => AptRepo::cannot_probe_yet(error),
            ResourceStateError::AptUpgrade(error) => AptUpgrade::cannot_probe_yet(error),
            ResourceStateError::Aur(error) => Aur::cannot_probe_yet(error),
            ResourceStateError::File(error) => File::cannot_probe_yet(error),
            ResourceStateError::Directory(error) => Directory::cannot_probe_yet(error),
            ResourceStateError::Brew(error) => Brew::cannot_probe_yet(error),
            ResourceStateError::BrewRefresh(error) => BrewRefresh::cannot_probe_yet(error),
            ResourceStateError::BrewUpgrade(error) => BrewUpgrade::cannot_probe_yet(error),
            ResourceStateError::Defaults(error) => Defaults::cannot_probe_yet(error),
            ResourceStateError::Registry(error) => Registry::cannot_probe_yet(error),
            ResourceStateError::Winget(error) => Winget::cannot_probe_yet(error),
            ResourceStateError::WingetUpgrade(error) => WingetUpgrade::cannot_probe_yet(error),
            ResourceStateError::WindowsService(error) => WindowsService::cannot_probe_yet(error),
            ResourceStateError::ScheduledTask(error) => ScheduledTask::cannot_probe_yet(error),
            ResourceStateError::Launchd(error) => Launchd::cannot_probe_yet(error),
            ResourceStateError::Flatpak(error) => Flatpak::cannot_probe_yet(error),
            ResourceStateError::FlatpakRemote(error) => FlatpakRemote::cannot_probe_yet(error),
            ResourceStateError::Pacman(error) => Pacman::cannot_probe_yet(error),
            ResourceStateError::PacmanUpgrade(error) => PacmanUpgrade::cannot_probe_yet(error),
            ResourceStateError::Podman(error) => Podman::cannot_probe_yet(error),
            ResourceStateError::Command(error) => Command::cannot_probe_yet(error),
            ResourceStateError::Git(error) => Git::cannot_probe_yet(error),
            ResourceStateError::Systemd(error) => Systemd::cannot_probe_yet(error),
            ResourceStateError::User(error) => User::cannot_probe_yet(error),
            ResourceStateError::Group(error) => Group::cannot_probe_yet(error),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ResourceChange {
    Apt(AptChange),
    AptRefresh(AptRefreshChange),
    AptRepo(AptRepoChange),
    AptUpgrade(AptUpgradeChange),
    Aur(AurChange),
    File(FileChange),
    Directory(DirectoryChange),
    Brew(BrewChange),
    BrewRefresh(BrewRefreshChange),
    BrewUpgrade(BrewUpgradeChange),
    Defaults(DefaultsChange),
    Registry(RegistryChange),
    Winget(WingetChange),
    WingetUpgrade(WingetUpgradeChange),
    WindowsService(WindowsServiceChange),
    ScheduledTask(ScheduledTaskChange),
    Launchd(LaunchdChange),
    Flatpak(FlatpakChange),
    FlatpakRemote(FlatpakRemoteChange),
    Pacman(PacmanChange),
    PacmanUpgrade(PacmanUpgradeChange),
    Podman(PodmanChange),
    Command(CommandChange),
    Git(GitChange),
    Systemd(SystemdChange),
    User(UserChange),
    Group(GroupChange),
}

impl Display for ResourceChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use ResourceChange::*;
        match self {
            Apt(apt) => apt.fmt(f),
            AptRefresh(apt_refresh) => apt_refresh.fmt(f),
            AptRepo(apt_repo) => apt_repo.fmt(f),
            AptUpgrade(apt_upgrade) => apt_upgrade.fmt(f),
            Aur(aur) => aur.fmt(f),
            File(file) => file.fmt(f),
            Directory(directory) => directory.fmt(f),
            Brew(brew) => brew.fmt(f),
            BrewRefresh(brew_refresh) => brew_refresh.fmt(f),
            BrewUpgrade(brew_upgrade) => brew_upgrade.fmt(f),
            Defaults(defaults) => defaults.fmt(f),
            Registry(registry) => registry.fmt(f),
            Winget(winget) => winget.fmt(f),
            WingetUpgrade(winget_upgrade) => winget_upgrade.fmt(f),
            WindowsService(windows_service) => windows_service.fmt(f),
            ScheduledTask(scheduled_task) => scheduled_task.fmt(f),
            Launchd(launchd) => launchd.fmt(f),
            Flatpak(flatpak) => flatpak.fmt(f),
            FlatpakRemote(flatpak_remote) => flatpak_remote.fmt(f),
            Pacman(pacman) => pacman.fmt(f),
            PacmanUpgrade(pacman_upgrade) => pacman_upgrade.fmt(f),
            Podman(podman) => podman.fmt(f),
            Command(command) => command.fmt(f),
            Git(git) => git.fmt(f),
            Systemd(systemd) => systemd.fmt(f),
            User(user) => user.fmt(f),
            Group(group) => group.fmt(f),
        }
    }
}

impl ResourceChangeTrait for ResourceChange {
    fn kind(&self) -> ChangeKind {
        use ResourceChange::*;
        match self {
            Apt(c) => c.kind(),
            AptRefresh(c) => c.kind(),
            AptRepo(c) => c.kind(),
            AptUpgrade(c) => c.kind(),
            Aur(c) => c.kind(),
            File(c) => c.kind(),
            Directory(c) => c.kind(),
            Brew(c) => c.kind(),
            BrewRefresh(c) => c.kind(),
            BrewUpgrade(c) => c.kind(),
            Defaults(c) => c.kind(),
            Registry(c) => c.kind(),
            Winget(c) => c.kind(),
            WingetUpgrade(c) => c.kind(),
            WindowsService(c) => c.kind(),
            ScheduledTask(c) => c.kind(),
            Launchd(c) => c.kind(),
            Flatpak(c) => c.kind(),
            FlatpakRemote(c) => c.kind(),
            Pacman(c) => c.kind(),
            PacmanUpgrade(c) => c.kind(),
            Podman(c) => c.kind(),
            Command(c) => c.kind(),
            Git(c) => c.kind(),
            Systemd(c) => c.kind(),
            User(c) => c.kind(),
            Group(c) => c.kind(),
        }
    }
}

impl ResourceParams {
    /// Expand params into resource atoms and lift each per-type tree into the
    /// top-level [`Resource`] dispatcher.
    ///
    /// `secrets_dir` is consulted when expanding `@resource/file` so any
    /// `FileResource::Sourced` atom whose source lies under that directory
    /// is tagged `is_secret`. Downstream `state`/`change` honour the tag by
    /// shipping [`file::Content::Redacted`] rather than raw bytes. `root`
    /// is the project's directory here, which says where a source is.
    pub fn resources(self, root: &Path, secrets_dir: &Path) -> Vec<CausalityTree<Resource>> {
        fn typed<R: ResourceType>(
            params: R::Params,
            map: impl Fn(R::Resource) -> Resource + Copy,
        ) -> Vec<CausalityTree<Resource>> {
            R::resources(params)
                .into_iter()
                .map(|tree| tree.map(map))
                .collect()
        }

        match self {
            ResourceParams::Apt(params) => typed::<Apt>(params, Resource::Apt),
            ResourceParams::AptRefresh(params) => typed::<AptRefresh>(params, Resource::AptRefresh),
            ResourceParams::AptRepo(params) => typed::<AptRepo>(params, Resource::AptRepo),
            ResourceParams::AptUpgrade(params) => typed::<AptUpgrade>(params, Resource::AptUpgrade),
            ResourceParams::Aur(params) => typed::<Aur>(params, Resource::Aur),
            ResourceParams::File(params) => typed::<File>(params, Resource::File)
                .into_iter()
                .map(|tree| tree.map(|r| mark_file_secret_source(r, root, secrets_dir)))
                .collect(),
            ResourceParams::Directory(params) => typed::<Directory>(params, Resource::Directory),
            ResourceParams::Brew(params) => typed::<Brew>(params, Resource::Brew),
            ResourceParams::BrewRefresh(params) => {
                typed::<BrewRefresh>(params, Resource::BrewRefresh)
            }
            ResourceParams::BrewUpgrade(params) => {
                typed::<BrewUpgrade>(params, Resource::BrewUpgrade)
            }
            ResourceParams::Defaults(params) => typed::<Defaults>(params, Resource::Defaults),
            ResourceParams::Registry(params) => typed::<Registry>(params, Resource::Registry),
            ResourceParams::Winget(params) => typed::<Winget>(params, Resource::Winget),
            ResourceParams::WingetUpgrade(params) => {
                typed::<WingetUpgrade>(params, Resource::WingetUpgrade)
            }
            ResourceParams::WindowsService(params) => {
                typed::<WindowsService>(params, Resource::WindowsService)
            }
            ResourceParams::ScheduledTask(params) => {
                typed::<ScheduledTask>(params, Resource::ScheduledTask)
            }
            ResourceParams::Launchd(params) => typed::<Launchd>(params, Resource::Launchd),
            ResourceParams::Flatpak(params) => typed::<Flatpak>(params, Resource::Flatpak),
            ResourceParams::FlatpakRemote(params) => {
                typed::<FlatpakRemote>(params, Resource::FlatpakRemote)
            }
            ResourceParams::Pacman(params) => typed::<Pacman>(params, Resource::Pacman),
            ResourceParams::PacmanUpgrade(params) => {
                typed::<PacmanUpgrade>(params, Resource::PacmanUpgrade)
            }
            ResourceParams::Podman(params) => typed::<Podman>(params, Resource::Podman),
            ResourceParams::Command(params) => typed::<Command>(params, Resource::Command),
            ResourceParams::Git(params) => typed::<Git>(params, Resource::Git),
            // `@resource/secret` lowers to `FileResource::Secret`, which is
            // always redacted in `state`; the path-based `is_secret` flag is
            // not consulted for that variant.
            ResourceParams::Secret(params) => typed::<Secret>(params, Resource::File),
            ResourceParams::Systemd(params) => typed::<Systemd>(params, Resource::Systemd),
            ResourceParams::User(params) => typed::<User>(params, Resource::User),
            ResourceParams::Group(params) => typed::<Group>(params, Resource::Group),
        }
    }
}

/// Stamp `is_secret` on `FileResource::Sourced` atoms whose `source` lives
/// under `secrets_dir`, in the project at `root`. Other resource variants
/// pass through untouched.
fn mark_file_secret_source(resource: Resource, root: &Path, secrets_dir: &Path) -> Resource {
    match resource {
        Resource::File(file::FileResource::Sourced {
            source,
            path,
            is_secret: _,
            mode,
            owner,
            sudo,
        }) => Resource::File(file::FileResource::Sourced {
            is_secret: file::is_secret_source(&source, root, secrets_dir),
            source,
            path,
            mode,
            owner,
            sudo,
        }),
        other => other,
    }
}

impl Resource {
    /// What this atom tells the atom that writes its thing: that atom's
    /// key, and what a write is to land the thing with. `Some` for the
    /// atom of a file's mode, user or group, and `None` for every other.
    ///
    /// A mode, a user and a group are atoms of their own, since each is
    /// probed and changed apart from the bytes. But a write makes a file
    /// anew, at some mode and as someone's, so the atom that writes is told
    /// what its file is to be ([`told`](Self::told)). The atoms of the
    /// aspects then find nothing to do after a write, and still mend what
    /// something else changed.
    ///
    /// Note(cc): a directory is not told: a directory that is there is
    /// never made again.
    pub fn aspect_of_its_thing(&self) -> Option<(AtomKey, FileAspect)> {
        match self {
            Resource::File(resource) => resource.aspect_of_its_file(),
            _ => None,
        }
    }

    /// This atom, told what a write is to land its thing with. An atom
    /// that writes no file is as it was.
    pub fn told(self, aspect: FileAspect) -> Self {
        match self {
            Resource::File(resource) => Resource::File(resource.told(aspect)),
            other => other,
        }
    }

    /// Observe this atom on the target machine and return a [`ResourceState`] in the
    /// matching variant.
    pub async fn state(&self, ctx: &mut Context) -> Result<ResourceState, ResourceStateError> {
        async fn typed<R: ResourceType>(
            ctx: &mut Context,
            resource: &R::Resource,
            map: impl Fn(R::State) -> ResourceState,
            map_err: impl Fn(R::StateError) -> ResourceStateError,
        ) -> Result<ResourceState, ResourceStateError> {
            R::state(ctx, resource).await.map(map).map_err(map_err)
        }

        match self {
            Resource::Apt(resource) => {
                typed::<Apt>(ctx, resource, ResourceState::Apt, ResourceStateError::Apt).await
            }
            Resource::AptRepo(resource) => {
                typed::<AptRepo>(
                    ctx,
                    resource,
                    ResourceState::AptRepo,
                    ResourceStateError::AptRepo,
                )
                .await
            }
            Resource::AptRefresh(resource) => {
                typed::<AptRefresh>(
                    ctx,
                    resource,
                    ResourceState::AptRefresh,
                    ResourceStateError::AptRefresh,
                )
                .await
            }
            Resource::AptUpgrade(resource) => {
                typed::<AptUpgrade>(
                    ctx,
                    resource,
                    ResourceState::AptUpgrade,
                    ResourceStateError::AptUpgrade,
                )
                .await
            }
            Resource::Aur(resource) => {
                typed::<Aur>(ctx, resource, ResourceState::Aur, ResourceStateError::Aur).await
            }
            Resource::File(resource) => {
                typed::<File>(ctx, resource, ResourceState::File, ResourceStateError::File).await
            }
            Resource::Directory(resource) => {
                typed::<Directory>(
                    ctx,
                    resource,
                    ResourceState::Directory,
                    ResourceStateError::Directory,
                )
                .await
            }
            Resource::Brew(resource) => {
                typed::<Brew>(ctx, resource, ResourceState::Brew, ResourceStateError::Brew).await
            }
            Resource::BrewRefresh(resource) => {
                typed::<BrewRefresh>(
                    ctx,
                    resource,
                    ResourceState::BrewRefresh,
                    ResourceStateError::BrewRefresh,
                )
                .await
            }
            Resource::BrewUpgrade(resource) => {
                typed::<BrewUpgrade>(
                    ctx,
                    resource,
                    ResourceState::BrewUpgrade,
                    ResourceStateError::BrewUpgrade,
                )
                .await
            }
            Resource::Defaults(resource) => {
                typed::<Defaults>(
                    ctx,
                    resource,
                    ResourceState::Defaults,
                    ResourceStateError::Defaults,
                )
                .await
            }
            Resource::Registry(resource) => {
                typed::<Registry>(
                    ctx,
                    resource,
                    ResourceState::Registry,
                    ResourceStateError::Registry,
                )
                .await
            }
            Resource::Winget(resource) => {
                typed::<Winget>(
                    ctx,
                    resource,
                    ResourceState::Winget,
                    ResourceStateError::Winget,
                )
                .await
            }
            Resource::WingetUpgrade(resource) => {
                typed::<WingetUpgrade>(
                    ctx,
                    resource,
                    ResourceState::WingetUpgrade,
                    ResourceStateError::WingetUpgrade,
                )
                .await
            }
            Resource::WindowsService(resource) => {
                typed::<WindowsService>(
                    ctx,
                    resource,
                    ResourceState::WindowsService,
                    ResourceStateError::WindowsService,
                )
                .await
            }
            Resource::ScheduledTask(resource) => {
                typed::<ScheduledTask>(
                    ctx,
                    resource,
                    ResourceState::ScheduledTask,
                    ResourceStateError::ScheduledTask,
                )
                .await
            }
            Resource::Launchd(resource) => {
                typed::<Launchd>(
                    ctx,
                    resource,
                    ResourceState::Launchd,
                    ResourceStateError::Launchd,
                )
                .await
            }
            Resource::Flatpak(resource) => {
                typed::<Flatpak>(
                    ctx,
                    resource,
                    ResourceState::Flatpak,
                    ResourceStateError::Flatpak,
                )
                .await
            }
            Resource::FlatpakRemote(resource) => {
                typed::<FlatpakRemote>(
                    ctx,
                    resource,
                    ResourceState::FlatpakRemote,
                    ResourceStateError::FlatpakRemote,
                )
                .await
            }
            Resource::Pacman(resource) => {
                typed::<Pacman>(
                    ctx,
                    resource,
                    ResourceState::Pacman,
                    ResourceStateError::Pacman,
                )
                .await
            }
            Resource::PacmanUpgrade(resource) => {
                typed::<PacmanUpgrade>(
                    ctx,
                    resource,
                    ResourceState::PacmanUpgrade,
                    ResourceStateError::PacmanUpgrade,
                )
                .await
            }
            Resource::Podman(resource) => {
                typed::<Podman>(
                    ctx,
                    resource,
                    ResourceState::Podman,
                    ResourceStateError::Podman,
                )
                .await
            }
            Resource::Command(resource) => {
                typed::<Command>(
                    ctx,
                    resource,
                    ResourceState::Command,
                    ResourceStateError::Command,
                )
                .await
            }
            Resource::Git(resource) => {
                typed::<Git>(ctx, resource, ResourceState::Git, ResourceStateError::Git).await
            }
            Resource::Systemd(resource) => {
                typed::<Systemd>(
                    ctx,
                    resource,
                    ResourceState::Systemd,
                    ResourceStateError::Systemd,
                )
                .await
            }
            Resource::User(resource) => {
                typed::<User>(ctx, resource, ResourceState::User, ResourceStateError::User).await
            }
            Resource::Group(resource) => {
                typed::<Group>(
                    ctx,
                    resource,
                    ResourceState::Group,
                    ResourceStateError::Group,
                )
                .await
            }
        }
    }

    /// Diff this atom against its observed state. `None` means "already correct".
    ///
    /// Panics if the state variant does not match the resource variant - this is a
    /// programmer error since [`Self::state`] always returns the matching variant.
    pub fn change(&self, state: &ResourceState) -> Option<ResourceChange> {
        fn typed<R: ResourceType>(
            resource: &R::Resource,
            state: &R::State,
            map: impl Fn(R::Change) -> ResourceChange,
        ) -> Option<ResourceChange> {
            R::change(resource, state).map(map)
        }

        match (self, state) {
            (Resource::Apt(resource), ResourceState::Apt(state)) => {
                typed::<Apt>(resource, state, ResourceChange::Apt)
            }
            (Resource::AptRefresh(resource), ResourceState::AptRefresh(state)) => {
                typed::<AptRefresh>(resource, state, ResourceChange::AptRefresh)
            }
            (Resource::AptRepo(resource), ResourceState::AptRepo(state)) => {
                typed::<AptRepo>(resource, state, ResourceChange::AptRepo)
            }
            (Resource::AptUpgrade(resource), ResourceState::AptUpgrade(state)) => {
                typed::<AptUpgrade>(resource, state, ResourceChange::AptUpgrade)
            }
            (Resource::Aur(resource), ResourceState::Aur(state)) => {
                typed::<Aur>(resource, state, ResourceChange::Aur)
            }
            (Resource::File(resource), ResourceState::File(state)) => {
                typed::<File>(resource, state, ResourceChange::File)
            }
            (Resource::Directory(resource), ResourceState::Directory(state)) => {
                typed::<Directory>(resource, state, ResourceChange::Directory)
            }
            (Resource::Brew(resource), ResourceState::Brew(state)) => {
                typed::<Brew>(resource, state, ResourceChange::Brew)
            }
            (Resource::BrewRefresh(resource), ResourceState::BrewRefresh(state)) => {
                typed::<BrewRefresh>(resource, state, ResourceChange::BrewRefresh)
            }
            (Resource::BrewUpgrade(resource), ResourceState::BrewUpgrade(state)) => {
                typed::<BrewUpgrade>(resource, state, ResourceChange::BrewUpgrade)
            }
            (Resource::Defaults(resource), ResourceState::Defaults(state)) => {
                typed::<Defaults>(resource, state, ResourceChange::Defaults)
            }
            (Resource::Registry(resource), ResourceState::Registry(state)) => {
                typed::<Registry>(resource, state, ResourceChange::Registry)
            }
            (Resource::Winget(resource), ResourceState::Winget(state)) => {
                typed::<Winget>(resource, state, ResourceChange::Winget)
            }
            (Resource::WingetUpgrade(resource), ResourceState::WingetUpgrade(state)) => {
                typed::<WingetUpgrade>(resource, state, ResourceChange::WingetUpgrade)
            }
            (Resource::WindowsService(resource), ResourceState::WindowsService(state)) => {
                typed::<WindowsService>(resource, state, ResourceChange::WindowsService)
            }
            (Resource::ScheduledTask(resource), ResourceState::ScheduledTask(state)) => {
                typed::<ScheduledTask>(resource, state, ResourceChange::ScheduledTask)
            }
            (Resource::Launchd(resource), ResourceState::Launchd(state)) => {
                typed::<Launchd>(resource, state, ResourceChange::Launchd)
            }
            (Resource::Flatpak(resource), ResourceState::Flatpak(state)) => {
                typed::<Flatpak>(resource, state, ResourceChange::Flatpak)
            }
            (Resource::FlatpakRemote(resource), ResourceState::FlatpakRemote(state)) => {
                typed::<FlatpakRemote>(resource, state, ResourceChange::FlatpakRemote)
            }
            (Resource::Pacman(resource), ResourceState::Pacman(state)) => {
                typed::<Pacman>(resource, state, ResourceChange::Pacman)
            }
            (Resource::PacmanUpgrade(resource), ResourceState::PacmanUpgrade(state)) => {
                typed::<PacmanUpgrade>(resource, state, ResourceChange::PacmanUpgrade)
            }
            (Resource::Podman(resource), ResourceState::Podman(state)) => {
                typed::<Podman>(resource, state, ResourceChange::Podman)
            }
            (Resource::Command(resource), ResourceState::Command(state)) => {
                typed::<Command>(resource, state, ResourceChange::Command)
            }
            (Resource::Git(resource), ResourceState::Git(state)) => {
                typed::<Git>(resource, state, ResourceChange::Git)
            }
            (Resource::Systemd(resource), ResourceState::Systemd(state)) => {
                typed::<Systemd>(resource, state, ResourceChange::Systemd)
            }
            (Resource::User(resource), ResourceState::User(state)) => {
                typed::<User>(resource, state, ResourceChange::User)
            }
            (Resource::Group(resource), ResourceState::Group(state)) => {
                typed::<Group>(resource, state, ResourceChange::Group)
            }
            _ => panic!("Unmatched resource and state"),
        }
    }

    /// What this atom does on a machine that is not booted:
    /// [`ResourceType::offline`], asked of the atom's type.
    pub fn offline(&self) -> Offline {
        match self {
            Resource::Apt(resource) => Apt::offline(resource),
            Resource::AptRefresh(resource) => AptRefresh::offline(resource),
            Resource::AptRepo(resource) => AptRepo::offline(resource),
            Resource::AptUpgrade(resource) => AptUpgrade::offline(resource),
            Resource::Aur(resource) => Aur::offline(resource),
            Resource::File(resource) => File::offline(resource),
            Resource::Directory(resource) => Directory::offline(resource),
            Resource::Brew(resource) => Brew::offline(resource),
            Resource::BrewRefresh(resource) => BrewRefresh::offline(resource),
            Resource::BrewUpgrade(resource) => BrewUpgrade::offline(resource),
            Resource::Defaults(resource) => Defaults::offline(resource),
            Resource::Registry(resource) => Registry::offline(resource),
            Resource::Winget(resource) => Winget::offline(resource),
            Resource::WingetUpgrade(resource) => WingetUpgrade::offline(resource),
            Resource::WindowsService(resource) => WindowsService::offline(resource),
            Resource::ScheduledTask(resource) => ScheduledTask::offline(resource),
            Resource::Launchd(resource) => Launchd::offline(resource),
            Resource::Flatpak(resource) => Flatpak::offline(resource),
            Resource::FlatpakRemote(resource) => FlatpakRemote::offline(resource),
            Resource::Pacman(resource) => Pacman::offline(resource),
            Resource::PacmanUpgrade(resource) => PacmanUpgrade::offline(resource),
            Resource::Podman(resource) => Podman::offline(resource),
            Resource::Command(resource) => Command::offline(resource),
            Resource::Git(resource) => Git::offline(resource),
            Resource::Systemd(resource) => Systemd::offline(resource),
            Resource::User(resource) => User::offline(resource),
            Resource::Group(resource) => Group::offline(resource),
        }
    }

    /// What this atom fetches from outside the machine, and whether a
    /// locked machine takes it: [`ResourceType::fetch`], asked of the
    /// atom's type.
    pub fn fetch(&self) -> Fetch {
        match self {
            Resource::Apt(resource) => Apt::fetch(resource),
            Resource::AptRefresh(resource) => AptRefresh::fetch(resource),
            Resource::AptRepo(resource) => AptRepo::fetch(resource),
            Resource::AptUpgrade(resource) => AptUpgrade::fetch(resource),
            Resource::Aur(resource) => Aur::fetch(resource),
            Resource::File(resource) => File::fetch(resource),
            Resource::Directory(resource) => Directory::fetch(resource),
            Resource::Brew(resource) => Brew::fetch(resource),
            Resource::BrewRefresh(resource) => BrewRefresh::fetch(resource),
            Resource::BrewUpgrade(resource) => BrewUpgrade::fetch(resource),
            Resource::Defaults(resource) => Defaults::fetch(resource),
            Resource::Registry(resource) => Registry::fetch(resource),
            Resource::Winget(resource) => Winget::fetch(resource),
            Resource::WingetUpgrade(resource) => WingetUpgrade::fetch(resource),
            Resource::WindowsService(resource) => WindowsService::fetch(resource),
            Resource::ScheduledTask(resource) => ScheduledTask::fetch(resource),
            Resource::Launchd(resource) => Launchd::fetch(resource),
            Resource::Flatpak(resource) => Flatpak::fetch(resource),
            Resource::FlatpakRemote(resource) => FlatpakRemote::fetch(resource),
            Resource::Pacman(resource) => Pacman::fetch(resource),
            Resource::PacmanUpgrade(resource) => PacmanUpgrade::fetch(resource),
            Resource::Podman(resource) => Podman::fetch(resource),
            Resource::Command(resource) => Command::fetch(resource),
            Resource::Git(resource) => Git::fetch(resource),
            Resource::Systemd(resource) => Systemd::fetch(resource),
            Resource::User(resource) => User::fetch(resource),
            Resource::Group(resource) => Group::fetch(resource),
        }
    }

    /// What lusid did first to the thing this atom manages, read from the
    /// atom's first probe: [`ResourceType::first`], asked of the atom's
    /// type.
    ///
    /// Panics if the state variant does not match the resource variant, as
    /// [`Self::change`] does.
    pub fn first(&self, state: &ResourceState) -> First {
        match (self, state) {
            (Resource::Apt(resource), ResourceState::Apt(state)) => Apt::first(resource, state),
            (Resource::AptRefresh(resource), ResourceState::AptRefresh(state)) => {
                AptRefresh::first(resource, state)
            }
            (Resource::AptRepo(resource), ResourceState::AptRepo(state)) => {
                AptRepo::first(resource, state)
            }
            (Resource::AptUpgrade(resource), ResourceState::AptUpgrade(state)) => {
                AptUpgrade::first(resource, state)
            }
            (Resource::Aur(resource), ResourceState::Aur(state)) => Aur::first(resource, state),
            (Resource::File(resource), ResourceState::File(state)) => File::first(resource, state),
            (Resource::Directory(resource), ResourceState::Directory(state)) => {
                Directory::first(resource, state)
            }
            (Resource::Brew(resource), ResourceState::Brew(state)) => Brew::first(resource, state),
            (Resource::BrewRefresh(resource), ResourceState::BrewRefresh(state)) => {
                BrewRefresh::first(resource, state)
            }
            (Resource::BrewUpgrade(resource), ResourceState::BrewUpgrade(state)) => {
                BrewUpgrade::first(resource, state)
            }
            (Resource::Defaults(resource), ResourceState::Defaults(state)) => {
                Defaults::first(resource, state)
            }
            (Resource::Registry(resource), ResourceState::Registry(state)) => {
                Registry::first(resource, state)
            }
            (Resource::Winget(resource), ResourceState::Winget(state)) => {
                Winget::first(resource, state)
            }
            (Resource::WingetUpgrade(resource), ResourceState::WingetUpgrade(state)) => {
                WingetUpgrade::first(resource, state)
            }
            (Resource::WindowsService(resource), ResourceState::WindowsService(state)) => {
                WindowsService::first(resource, state)
            }
            (Resource::ScheduledTask(resource), ResourceState::ScheduledTask(state)) => {
                ScheduledTask::first(resource, state)
            }
            (Resource::Launchd(resource), ResourceState::Launchd(state)) => {
                Launchd::first(resource, state)
            }
            (Resource::Flatpak(resource), ResourceState::Flatpak(state)) => {
                Flatpak::first(resource, state)
            }
            (Resource::FlatpakRemote(resource), ResourceState::FlatpakRemote(state)) => {
                FlatpakRemote::first(resource, state)
            }
            (Resource::Pacman(resource), ResourceState::Pacman(state)) => {
                Pacman::first(resource, state)
            }
            (Resource::PacmanUpgrade(resource), ResourceState::PacmanUpgrade(state)) => {
                PacmanUpgrade::first(resource, state)
            }
            (Resource::Podman(resource), ResourceState::Podman(state)) => {
                Podman::first(resource, state)
            }
            (Resource::Command(resource), ResourceState::Command(state)) => {
                Command::first(resource, state)
            }
            (Resource::Git(resource), ResourceState::Git(state)) => Git::first(resource, state),
            (Resource::Systemd(resource), ResourceState::Systemd(state)) => {
                Systemd::first(resource, state)
            }
            (Resource::User(resource), ResourceState::User(state)) => User::first(resource, state),
            (Resource::Group(resource), ResourceState::Group(state)) => {
                Group::first(resource, state)
            }
            _ => panic!("Unmatched resource and state"),
        }
    }

    /// The undo of the thing `made` names, a thing lusid made, by
    /// [`ResourceType::undo`] of the key's type. A key of no type
    /// waits, as one whose type has no undo built.
    pub fn undo(made: &Made<'_>) -> Undo<Resource> {
        match made.key.resource_type() {
            Apt::ID => Apt::undo(made).map(Resource::Apt),
            AptRefresh::ID => AptRefresh::undo(made).map(Resource::AptRefresh),
            AptRepo::ID => AptRepo::undo(made).map(Resource::AptRepo),
            AptUpgrade::ID => AptUpgrade::undo(made).map(Resource::AptUpgrade),
            Aur::ID => Aur::undo(made).map(Resource::Aur),
            File::ID => File::undo(made).map(Resource::File),
            Directory::ID => Directory::undo(made).map(Resource::Directory),
            Brew::ID => Brew::undo(made).map(Resource::Brew),
            BrewRefresh::ID => BrewRefresh::undo(made).map(Resource::BrewRefresh),
            BrewUpgrade::ID => BrewUpgrade::undo(made).map(Resource::BrewUpgrade),
            Defaults::ID => Defaults::undo(made).map(Resource::Defaults),
            Registry::ID => Registry::undo(made).map(Resource::Registry),
            Winget::ID => Winget::undo(made).map(Resource::Winget),
            WingetUpgrade::ID => WingetUpgrade::undo(made).map(Resource::WingetUpgrade),
            WindowsService::ID => WindowsService::undo(made).map(Resource::WindowsService),
            ScheduledTask::ID => ScheduledTask::undo(made).map(Resource::ScheduledTask),
            Launchd::ID => Launchd::undo(made).map(Resource::Launchd),
            Flatpak::ID => Flatpak::undo(made).map(Resource::Flatpak),
            FlatpakRemote::ID => FlatpakRemote::undo(made).map(Resource::FlatpakRemote),
            Pacman::ID => Pacman::undo(made).map(Resource::Pacman),
            PacmanUpgrade::ID => PacmanUpgrade::undo(made).map(Resource::PacmanUpgrade),
            Podman::ID => Podman::undo(made).map(Resource::Podman),
            Command::ID => Command::undo(made).map(Resource::Command),
            Git::ID => Git::undo(made).map(Resource::Git),
            Systemd::ID => Systemd::undo(made).map(Resource::Systemd),
            User::ID => User::undo(made).map(Resource::User),
            Group::ID => Group::undo(made).map(Resource::Group),
            _ => Undo::Wait,
        }
    }

    /// What an apply of this atom leaves written of its thing, read from
    /// `state`, the atom's probe: [`ResourceType::wrote`], asked of the
    /// atom's type. A file of a secret's content is said as that, with no
    /// digest ([`FileResource::wrote`](file::FileResource::wrote)).
    ///
    /// Panics if the state variant does not match the resource variant, as
    /// [`Self::change`] does.
    pub fn wrote(&self, state: &ResourceState) -> Option<Wrote> {
        use Resource as R;
        use ResourceState as S;
        match (self, state) {
            (R::Apt(resource), S::Apt(state)) => Apt::wrote(resource, state),
            (R::AptRefresh(resource), S::AptRefresh(state)) => AptRefresh::wrote(resource, state),
            (R::AptRepo(resource), S::AptRepo(state)) => AptRepo::wrote(resource, state),
            (R::AptUpgrade(resource), S::AptUpgrade(state)) => AptUpgrade::wrote(resource, state),
            (R::Aur(resource), S::Aur(state)) => Aur::wrote(resource, state),
            (R::File(resource), S::File(state)) => File::wrote(resource, state),
            (R::Directory(resource), S::Directory(state)) => Directory::wrote(resource, state),
            (R::Brew(resource), S::Brew(state)) => Brew::wrote(resource, state),
            (R::BrewRefresh(resource), S::BrewRefresh(state)) => {
                BrewRefresh::wrote(resource, state)
            }
            (R::BrewUpgrade(resource), S::BrewUpgrade(state)) => {
                BrewUpgrade::wrote(resource, state)
            }
            (R::Defaults(resource), S::Defaults(state)) => Defaults::wrote(resource, state),
            (R::Registry(resource), S::Registry(state)) => Registry::wrote(resource, state),
            (R::Winget(resource), S::Winget(state)) => Winget::wrote(resource, state),
            (R::WingetUpgrade(resource), S::WingetUpgrade(state)) => {
                WingetUpgrade::wrote(resource, state)
            }
            (R::WindowsService(resource), S::WindowsService(state)) => {
                WindowsService::wrote(resource, state)
            }
            (R::ScheduledTask(resource), S::ScheduledTask(state)) => {
                ScheduledTask::wrote(resource, state)
            }
            (R::Launchd(resource), S::Launchd(state)) => Launchd::wrote(resource, state),
            (R::Flatpak(resource), S::Flatpak(state)) => Flatpak::wrote(resource, state),
            (R::FlatpakRemote(resource), S::FlatpakRemote(state)) => {
                FlatpakRemote::wrote(resource, state)
            }
            (R::Pacman(resource), S::Pacman(state)) => Pacman::wrote(resource, state),
            (R::PacmanUpgrade(resource), S::PacmanUpgrade(state)) => {
                PacmanUpgrade::wrote(resource, state)
            }
            (R::Podman(resource), S::Podman(state)) => Podman::wrote(resource, state),
            (R::Command(resource), S::Command(state)) => Command::wrote(resource, state),
            (R::Git(resource), S::Git(state)) => Git::wrote(resource, state),
            (R::Systemd(resource), S::Systemd(state)) => Systemd::wrote(resource, state),
            (R::User(resource), S::User(state)) => User::wrote(resource, state),
            (R::Group(resource), S::Group(state)) => Group::wrote(resource, state),
            _ => panic!("Unmatched resource and state"),
        }
    }

    /// For the undo of a package: the same undo, taking with the
    /// package none of the things `kept` says the run keeps. Any other
    /// atom is returned as it is.
    ///
    /// pacman holds one package under two types, so a pacman or an aur
    /// undo takes none that `kept` holds under either key
    /// ([`held_by_pacman`]).
    pub fn taking_none_of(self, kept: impl Fn(&AtomKey) -> bool) -> Self {
        let by_pacman = |package: &str| held_by_pacman(package).iter().any(&kept);
        match self {
            Resource::Apt(resource) => Resource::Apt(
                resource.taking_none_of(|package| kept(&AtomKey::new(Apt::ID, package))),
            ),
            Resource::Pacman(resource) => Resource::Pacman(resource.taking_none_of(by_pacman)),
            Resource::Aur(resource) => Resource::Aur(resource.taking_none_of(by_pacman)),
            other => other,
        }
    }

    /// Whether the atom wants its thing off the machine, where its
    /// type's removal can take other things with it: an atom that wants
    /// a package gone. A removal that takes such a thing takes nothing
    /// the plan keeps. `false` for every other atom.
    pub fn wants_gone(&self) -> bool {
        matches!(
            self,
            Resource::Apt(AptResource::Absent { .. })
                | Resource::Pacman(PacmanResource::Absent { .. })
                | Resource::Aur(AurResource::Absent { .. })
        )
    }

    /// The packages an apply of this atom adds, read from `state`, the
    /// atom's probe: [`ResourceType::added`], asked of a type whose
    /// things are packages. Empty for an atom of any other type.
    ///
    /// Panics if the state variant does not match the resource variant, as
    /// [`Self::change`] does.
    pub fn added(&self, state: &ResourceState) -> Vec<String> {
        match (self, state) {
            (Resource::Apt(resource), ResourceState::Apt(state)) => Apt::added(resource, state),
            (Resource::Pacman(resource), ResourceState::Pacman(state)) => {
                Pacman::added(resource, state)
            }
            (Resource::Aur(resource), ResourceState::Aur(state)) => Aur::added(resource, state),
            (Resource::Apt(_) | Resource::Pacman(_) | Resource::Aur(_), _) => {
                panic!("Unmatched resource and state")
            }
            _ => Vec::new(),
        }
    }

    /// What an apply of this atom leaves written of its thing where that
    /// is a secret's bytes: the thing's key and the digest of the bytes,
    /// made from the plaintext, which no state holds. `None` for every
    /// other atom.
    ///
    /// The digest is for the file beside a managed set that only the
    /// set's owner reads
    /// ([`FileResource::wrote_of_a_secret`](file::FileResource::wrote_of_a_secret)).
    pub async fn wrote_of_a_secret(
        &self,
        ctx: &Context,
    ) -> Result<Option<(AtomKey, Wrote)>, ResourceStateError> {
        let Resource::File(resource) = self else {
            return Ok(None);
        };
        let wrote = resource
            .wrote_of_a_secret(ctx)
            .await
            .map_err(ResourceStateError::File)?;
        // A file's key is its path, whichever item declared it.
        Ok(wrote.map(|wrote| (File::key(resource, &""), wrote)))
    }

    /// For an undo: the key of its thing, where the entry says lusid
    /// wrote a secret's bytes there, so the digest to hold the thing
    /// against is in the file that only the set's owner reads. `None`
    /// for every other atom.
    pub fn undoes_a_secret(&self) -> Option<AtomKey> {
        match self {
            Resource::File(resource) if resource.undoes_a_secret() => {
                Some(File::key(resource, &""))
            }
            _ => None,
        }
    }

    /// The undo of [`Self::undoes_a_secret`], holding its thing against
    /// `wrote`, the digest of the secret's bytes
    /// ([`FileResource::held_against`](file::FileResource::held_against)).
    /// Any other atom is returned as it is.
    pub fn held_against(self, wrote: Wrote) -> Self {
        match self {
            Resource::File(resource) => Resource::File(resource.held_against(wrote)),
            other => other,
        }
    }

    /// For an undo, whose probe was `state` and gives no change: why the
    /// thing is left, where it is still there and is not lusid's to
    /// remove: [`ResourceType::left`], asked of the atom's type. `None`
    /// where nothing is there.
    ///
    /// Panics if the state variant does not match the resource variant, as
    /// [`Self::change`] does.
    pub fn left(&self, state: &ResourceState) -> Option<WhyLeft> {
        use Resource as R;
        use ResourceState as S;
        match (self, state) {
            (R::Apt(resource), S::Apt(state)) => Apt::left(resource, state),
            (R::AptRefresh(resource), S::AptRefresh(state)) => AptRefresh::left(resource, state),
            (R::AptRepo(resource), S::AptRepo(state)) => AptRepo::left(resource, state),
            (R::AptUpgrade(resource), S::AptUpgrade(state)) => AptUpgrade::left(resource, state),
            (R::Aur(resource), S::Aur(state)) => Aur::left(resource, state),
            (R::File(resource), S::File(state)) => File::left(resource, state),
            (R::Directory(resource), S::Directory(state)) => Directory::left(resource, state),
            (R::Brew(resource), S::Brew(state)) => Brew::left(resource, state),
            (R::BrewRefresh(resource), S::BrewRefresh(state)) => BrewRefresh::left(resource, state),
            (R::BrewUpgrade(resource), S::BrewUpgrade(state)) => BrewUpgrade::left(resource, state),
            (R::Defaults(resource), S::Defaults(state)) => Defaults::left(resource, state),
            (R::Registry(resource), S::Registry(state)) => Registry::left(resource, state),
            (R::Winget(resource), S::Winget(state)) => Winget::left(resource, state),
            (R::WingetUpgrade(resource), S::WingetUpgrade(state)) => {
                WingetUpgrade::left(resource, state)
            }
            (R::WindowsService(resource), S::WindowsService(state)) => {
                WindowsService::left(resource, state)
            }
            (R::ScheduledTask(resource), S::ScheduledTask(state)) => {
                ScheduledTask::left(resource, state)
            }
            (R::Launchd(resource), S::Launchd(state)) => Launchd::left(resource, state),
            (R::Flatpak(resource), S::Flatpak(state)) => Flatpak::left(resource, state),
            (R::FlatpakRemote(resource), S::FlatpakRemote(state)) => {
                FlatpakRemote::left(resource, state)
            }
            (R::Pacman(resource), S::Pacman(state)) => Pacman::left(resource, state),
            (R::PacmanUpgrade(resource), S::PacmanUpgrade(state)) => {
                PacmanUpgrade::left(resource, state)
            }
            (R::Podman(resource), S::Podman(state)) => Podman::left(resource, state),
            (R::Command(resource), S::Command(state)) => Command::left(resource, state),
            (R::Git(resource), S::Git(state)) => Git::left(resource, state),
            (R::Systemd(resource), S::Systemd(state)) => Systemd::left(resource, state),
            (R::User(resource), S::User(state)) => User::left(resource, state),
            (R::Group(resource), S::Group(state)) => Group::left(resource, state),
            _ => panic!("Unmatched resource and state"),
        }
    }

    /// What this atom wants and an apply leaves, read from `state`, the
    /// atom's probe: [`ResourceType::leaves`], asked of an upgrade
    /// item's type, which gives the packages it finds waiting and does
    /// not move. `None` for an atom of any other type. What a machine
    /// that is not booted leaves is read off the atom alone
    /// ([`Self::offline`]).
    ///
    /// The match names every type, so that a new one says which it is:
    /// an upgrade item of a package manager gets an arm that asks its
    /// type, and any other type joins those that leave nothing.
    ///
    /// Panics if an upgrade item's state is of another type, as
    /// [`Self::change`] does.
    pub fn leaves(&self, state: &ResourceState) -> Option<Left> {
        use Resource as R;
        use ResourceState as S;
        match (self, state) {
            (R::AptUpgrade(_), S::AptUpgrade(state)) => AptUpgrade::leaves(state),
            (R::BrewUpgrade(_), S::BrewUpgrade(state)) => BrewUpgrade::leaves(state),
            (R::PacmanUpgrade(_), S::PacmanUpgrade(state)) => PacmanUpgrade::leaves(state),
            (R::WingetUpgrade(_), S::WingetUpgrade(state)) => WingetUpgrade::leaves(state),
            (
                R::AptUpgrade(_) | R::BrewUpgrade(_) | R::PacmanUpgrade(_) | R::WingetUpgrade(_),
                _,
            ) => {
                panic!("Unmatched resource and state")
            }
            (
                R::Apt(_)
                | R::AptRefresh(_)
                | R::AptRepo(_)
                | R::Aur(_)
                | R::File(_)
                | R::Directory(_)
                | R::Brew(_)
                | R::BrewRefresh(_)
                | R::Defaults(_)
                | R::Registry(_)
                | R::Winget(_)
                | R::WindowsService(_)
                | R::ScheduledTask(_)
                | R::Launchd(_)
                | R::Flatpak(_)
                | R::FlatpakRemote(_)
                | R::Pacman(_)
                | R::Podman(_)
                | R::Command(_)
                | R::Git(_)
                | R::Systemd(_)
                | R::User(_)
                | R::Group(_),
                _,
            ) => None,
        }
    }

    /// For an undo, whose probe was `state` and gives no change: whether
    /// the thing is there and lusid's, and its removal waits on what
    /// still comes from it, so its entry stays in the set for a later
    /// run. A Flatpak remote that an application or a runtime is
    /// installed from waits so: `flatpak remote-delete` refuses it.
    /// `false` for every other atom.
    ///
    /// Note(cc): a Flatpak remote alone waits so, so this asks no other
    /// type. A second type that does makes it a method of
    /// [`ResourceType`].
    pub fn waits(&self, state: &ResourceState) -> bool {
        matches!(
            (self, state),
            (
                Resource::FlatpakRemote(FlatpakRemoteResource::Unmade { .. }),
                ResourceState::FlatpakRemote(FlatpakRemoteState::InUse { .. }),
            )
        )
    }

    /// For the undo of a directory: where the thing of `key` lies under
    /// it ([`DirectoryResource::holds`](directory::DirectoryResource::holds)).
    /// `None` for every other atom: a directory is the one thing that
    /// holds others, and that a removal takes only once they are gone.
    pub fn holds<'key>(&self, key: &'key AtomKey) -> Option<Under<'key>> {
        match self {
            Resource::Directory(resource) => resource.holds(key),
            _ => None,
        }
    }

    /// For the undo of a directory: the same undo, told that the run
    /// removes `beside` things that are entries of it, which bounds its
    /// probe
    /// ([`DirectoryResource::removed_with`](directory::DirectoryResource::removed_with)).
    /// Any other atom is returned as it is.
    pub fn removed_with(self, beside: usize) -> Self {
        match self {
            Resource::Directory(resource) => Resource::Directory(resource.removed_with(beside)),
            other => other,
        }
    }

    /// For the undo of a directory, whose probe was `state`: the state
    /// with each entry counted out that the same run takes, the things
    /// of `taken`
    /// ([`DirectoryResource::counted_out`](directory::DirectoryResource::counted_out)).
    /// Any other atom's state is returned as it is.
    pub fn counted_out(&self, state: ResourceState, taken: &[AtomKey]) -> ResourceState {
        match (self, state) {
            (Resource::Directory(resource), ResourceState::Directory(state)) => {
                ResourceState::Directory(resource.counted_out(state, taken))
            }
            (_, state) => state,
        }
    }

    /// Where this atom starts `sudo` on a live machine: a run that covers
    /// it then has a privileged step, and authenticates to `sudo` as it
    /// starts. Read from the atom alone, never from the machine, and an
    /// exhaustive `match`, so that a new type says which it is on purpose.
    ///
    /// A package, a user, a group, an apt repository, a refresh of apt's
    /// lists and an upgrade of apt's packages are probed
    /// as the worker's user and changed under `sudo`, always. An AUR package is one of
    /// them: its helper calls `sudo` itself. A unit and a flatpak are,
    /// but the user's own. An item
    /// with `sudo: true` is probed and changed under `sudo`. So is an
    /// upgrade of pacman's packages, always, with no word of its item's:
    /// its probe fetches pacman's databases, which pacman grants root
    /// alone. A Homebrew
    /// package is neither, though it is a package: `brew` runs as the
    /// worker's user. A `defaults` item with `sudo: true` is a setting of
    /// the machine's, read and written under `sudo`. A `launchd` job of the
    /// machine's is probed as the worker's user, since anyone may read the
    /// system domain, and changed under `sudo`. A user's job starts none. A
    /// `registry` value under `HKLM` is the machine's side's, for its probe
    /// and its change, though an administrator's worker on Windows starts
    /// no `sudo` for either, and so is a `winget` package of the machine's
    /// scope. A `windows-service` is the machine's side's, always. A
    /// `scheduled-task` at the machine's start is the machine's side's, and
    /// one at its user's sign-in the user's.
    pub fn under_sudo(&self) -> UnderSudo {
        let both = |sudo: bool| UnderSudo {
            probe: sudo,
            change: sudo,
        };
        let change = |sudo: bool| UnderSudo {
            probe: false,
            change: sudo,
        };
        match self {
            Resource::Apt(_)
            | Resource::AptRefresh(_)
            | Resource::AptRepo(_)
            | Resource::AptUpgrade(_)
            | Resource::Aur(_)
            | Resource::Pacman(_)
            | Resource::User(_)
            | Resource::Group(_) => change(true),
            // Its probe fetches pacman's databases into a directory of
            // lusid's own, under `sudo`.
            Resource::PacmanUpgrade(_) => both(true),
            // Never: Homebrew refuses root ([`Resource::never_as_root`]).
            Resource::Brew(_)
            | Resource::BrewRefresh(_)
            | Resource::BrewUpgrade(_)
            | Resource::Git(_) => change(false),
            Resource::Systemd(resource) => change(!resource.user),
            Resource::Flatpak(
                FlatpakResource::Present { user, .. } | FlatpakResource::Absent { user, .. },
            ) => change(!*user),
            Resource::FlatpakRemote(
                FlatpakRemoteResource::Present { user, .. }
                | FlatpakRemoteResource::Absent { user, .. }
                | FlatpakRemoteResource::Unmade { user, .. },
            ) => change(!*user),
            Resource::File(resource) => both(resource.sudo()),
            Resource::Directory(resource) => both(resource.sudo()),
            Resource::Defaults(resource) => both(resource.sudo()),
            Resource::Registry(resource) => both(resource.sudo()),
            Resource::Winget(resource) => both(resource.sudo()),
            Resource::WingetUpgrade(resource) => both(resource.sudo()),
            Resource::WindowsService(resource) => both(resource.sudo()),
            Resource::ScheduledTask(resource) => both(resource.sudo()),
            Resource::Launchd(resource) => change(!resource.job().user),
            Resource::Podman(resource) => both(resource.sudo()),
            Resource::Command(resource) => both(resource.sudo),
        }
    }

    /// Whether this atom is one a worker that is root never probes or
    /// changes: its tool refuses root, so a run as root would fail at its
    /// probe or at its change, and the run refuses it by name before any
    /// probe (`lusid-apply`'s `ApplyError::NeverAsRoot`). Read from the
    /// atom alone. A `brew` atom, a `brew-refresh` atom and a
    /// `brew-upgrade` atom are such: Homebrew refuses root.
    pub fn never_as_root(&self) -> bool {
        matches!(
            self,
            Resource::Brew(_) | Resource::BrewRefresh(_) | Resource::BrewUpgrade(_)
        )
    }

    /// This atom's key: what it is on the machine. `path` is the written
    /// path of the item that declared it, which keys an atom of a type
    /// that nothing on the machine names.
    pub fn key(&self, path: &impl Display) -> AtomKey {
        match self {
            Resource::Apt(resource) => Apt::key(resource, path),
            Resource::AptRefresh(resource) => AptRefresh::key(resource, path),
            Resource::AptRepo(resource) => AptRepo::key(resource, path),
            Resource::AptUpgrade(resource) => AptUpgrade::key(resource, path),
            Resource::Aur(resource) => Aur::key(resource, path),
            Resource::File(resource) => File::key(resource, path),
            Resource::Directory(resource) => Directory::key(resource, path),
            Resource::Brew(resource) => Brew::key(resource, path),
            Resource::BrewRefresh(resource) => BrewRefresh::key(resource, path),
            Resource::BrewUpgrade(resource) => BrewUpgrade::key(resource, path),
            Resource::Defaults(resource) => Defaults::key(resource, path),
            Resource::Registry(resource) => Registry::key(resource, path),
            Resource::Winget(resource) => Winget::key(resource, path),
            Resource::WingetUpgrade(resource) => WingetUpgrade::key(resource, path),
            Resource::WindowsService(resource) => WindowsService::key(resource, path),
            Resource::ScheduledTask(resource) => ScheduledTask::key(resource, path),
            Resource::Launchd(resource) => Launchd::key(resource, path),
            Resource::Flatpak(resource) => Flatpak::key(resource, path),
            Resource::FlatpakRemote(resource) => FlatpakRemote::key(resource, path),
            Resource::Pacman(resource) => Pacman::key(resource, path),
            Resource::PacmanUpgrade(resource) => PacmanUpgrade::key(resource, path),
            Resource::Podman(resource) => Podman::key(resource, path),
            Resource::Command(resource) => Command::key(resource, path),
            Resource::Git(resource) => Git::key(resource, path),
            Resource::Systemd(resource) => Systemd::key(resource, path),
            Resource::User(resource) => User::key(resource, path),
            Resource::Group(resource) => Group::key(resource, path),
        }
    }
}

/// A `host-path` source that is not there, or is not what its field takes:
/// the errors of [`ResourceParams::validate_host_paths`]. Or one that a
/// run cannot link to, which
/// [`ResourceParams::linked_from_a_staged_copy`] gives. Each names the
/// source as the stream does, by its [`SourceName`], and never by where
/// this machine looked for it.
///
/// We catch typos and stale paths here rather than letting them surface as
/// confusing apply-time symlink/copy failures.
///
/// Variants attributable to a specific plan value carry the source's
/// [`Span`] so diagnostics can point back at the offending `.lusid` line -
/// see AGENTS.md "spans are load-bearing". The [`Self::Fs`] variant is a
/// low-level filesystem failure with no plan attribution, so it has no span.
#[derive(Debug, Error)]
pub enum HostPathValidationError {
    #[error("source host-path {path} for @resource/file resource was not found")]
    FileSourceMissing { path: SourceName, span: Span },

    #[error("source host-path {path} for @resource/file resource is not a regular file")]
    FileSourceNotFile { path: SourceName, span: Span },

    #[error("source host-path {path} for @resource/directory resource was not found")]
    DirectorySourceMissing { path: SourceName, span: Span },

    #[error("source host-path {path} for @resource/directory resource is not a directory")]
    DirectorySourceNotDirectory { path: SourceName, span: Span },

    /// A `linked` item, in a plan whose run reads a copy of the project
    /// that was staged for that run alone: the link would lead into the
    /// copy, which the run removes as it ends. `resource` is `file` or
    /// `directory`, `link` the item's `path` and `to` its source.
    #[error(
        "@resource/{resource} resource at {link} has state: \"linked\", and its link to {to} would lead to nothing: a run of this plan reads a copy of the project, staged for that run alone and removed as it ends. Use state: \"sourced\", which copies the source"
    )]
    LinkedFromAStagedCopy {
        resource: &'static str,
        link: String,
        to: SourceName,
        span: Span,
    },

    /// A `sourced` directory, in a plan for Windows, whose source holds a
    /// link: lusid makes no link on Windows, and a copy that followed one
    /// would write what the source does not hold. `path` is the source
    /// and `link` the link's place in it, with `/` between its parts.
    #[error(
        "source host-path {path} for @resource/directory resource holds a link, {link}, and lusid makes no link for windows: take the link out of the source, or leave the directory that holds it out of the plan"
    )]
    LinkInASourceForWindows {
        path: SourceName,
        link: String,
        span: Span,
    },

    /// A `sourced` directory, in a plan for Windows, whose source is
    /// itself a link: a copy of it would be a copy of what the link leads
    /// to, and lusid follows no link there.
    #[error(
        "source host-path {path} for @resource/directory resource is a link, and lusid follows no link for windows: name the directory it leads to"
    )]
    LinkAsASourceForWindows { path: SourceName, span: Span },

    /// A `sourced` file, in a plan for Windows, whose source lies in the
    /// project's secrets directory. lusid keeps what it wrote of such a
    /// file in a file beside the machine's set that only its owner may
    /// read, and a worker for Windows writes no such file yet.
    #[error(
        "source host-path {path} for @resource/file resource lies in the project's secrets directory, and lusid writes no secret's file for windows yet: a plan for windows takes no source from there"
    )]
    SecretSourceForWindows { path: SourceName, span: Span },

    #[error(transparent)]
    Fs(#[from] FsError),
}

impl HostPathValidationError {
    /// Where the plan wrote the source: the span of its value, an item's
    /// field. `None` for a failure to read the disk, which names no
    /// source, and for a source written in no file.
    pub fn span(&self) -> Option<Span> {
        let span = match self {
            Self::FileSourceMissing { span, .. }
            | Self::FileSourceNotFile { span, .. }
            | Self::DirectorySourceMissing { span, .. }
            | Self::DirectorySourceNotDirectory { span, .. }
            | Self::LinkedFromAStagedCopy { span, .. }
            | Self::LinkInASourceForWindows { span, .. }
            | Self::LinkAsASourceForWindows { span, .. }
            | Self::SecretSourceForWindows { span, .. } => span,
            Self::Fs(_) => return None,
        };
        in_a_file(span.clone())
    }
}

/// A `host-path` source a resource reads on the machine its plan is read
/// on: where it is there, spelled one way, and whether it is read as a file
/// or as a directory.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum HostSource {
    /// A regular file, or a symlink that leads to one.
    File(PathBuf),

    /// A directory, read with all that it holds.
    Directory(PathBuf),
}

impl HostSource {
    /// Where the source is.
    pub fn path(&self) -> &Path {
        match self {
            HostSource::File(path) | HostSource::Directory(path) => path,
        }
    }
}

impl ResourceParams {
    /// Each `host-path` source these params read, in the order
    /// [`validate_host_paths`](Self::validate_host_paths) checks them, and
    /// as the kind it checks each as, where the machine that holds the
    /// project at `root` holds it. A way in that stages a copy of the
    /// project reads this to know which files a plan needs there, so a
    /// source that is validated and not listed here is one a staged run
    /// does not find.
    pub fn host_sources(&self, root: &Path) -> Vec<HostSource> {
        let file = |source: &SourceName| HostSource::File(source.location(root));
        let directory = |source: &SourceName| HostSource::Directory(source.location(root));
        match self {
            ResourceParams::File(FileParams::Sourced { source, .. })
            | ResourceParams::File(FileParams::Linked { source, .. }) => vec![file(source)],
            ResourceParams::Directory(DirectoryParams::Sourced { source, .. })
            | ResourceParams::Directory(DirectoryParams::Linked { source, .. }) => {
                vec![directory(source)]
            }
            _ => Vec::new(),
        }
    }

    /// Validate that any `host-path` source referenced by this params variant
    /// exists on the operator's filesystem with the expected type.
    ///
    /// A source checked here is listed by [`host_sources`](Self::host_sources):
    /// a new one goes in both.
    ///
    /// `@resource/file` `state: "sourced"` and `state: "linked"` both require
    /// `source` to be a regular file (or a symlink that resolves to one).
    /// `@resource/directory` `state: "sourced"` and `state: "linked"` both
    /// require `source` to be a directory. All other variants are no-ops.
    ///
    /// A source arrives here by its name, and is looked for where the
    /// project at `root` holds it. The probe follows a single
    /// layer of symlink so the `Symlink → File` and `Symlink → Dir` cases
    /// classify correctly; deeper symlink chains are accepted whatever
    /// `tokio::fs::metadata` resolves them to.
    ///
    /// For a machine of `os`, the declared system, a source is held to
    /// what that system takes of it: the source of a `sourced` directory
    /// for Windows holds no link, anywhere in its tree
    /// ([`HostPathValidationError::LinkInASourceForWindows`]). On Linux and
    /// on macOS a link in a source is copied as a link.
    ///
    /// Plan-attributable variants of [`HostPathValidationError`] carry the
    /// source field's span so callers can surface a diagnostic that points
    /// at the offending `.lusid` line - see AGENTS.md "spans are
    /// load-bearing".
    pub async fn validate_host_paths(
        &self,
        root: &Path,
        os: OsKind,
    ) -> Result<(), HostPathValidationError> {
        match self {
            ResourceParams::File(FileParams::Sourced {
                source,
                source_span,
                ..
            })
            | ResourceParams::File(FileParams::Linked {
                source,
                source_span,
                ..
            }) => check_source_is_file(root, source, source_span).await,
            ResourceParams::Directory(DirectoryParams::Sourced {
                source,
                source_span,
                ..
            }) => {
                check_source_is_directory(root, source, source_span).await?;
                match os {
                    OsKind::Linux | OsKind::Macos => Ok(()),
                    OsKind::Windows => check_source_holds_no_link(root, source, source_span).await,
                }
            }
            ResourceParams::Directory(DirectoryParams::Linked {
                source,
                source_span,
                ..
            }) => check_source_is_directory(root, source, source_span).await,
            _ => Ok(()),
        }
    }

    /// What a plan for a machine of `os` refuses these params for, where
    /// their source is a secret of the project: a `sourced` file whose
    /// source lies in `secrets_dir`, for Windows. The set records such a
    /// file as a secret's, in the file beside it that a worker for
    /// Windows does not write, so the item is refused here, as the plan
    /// is read, and not by the apply that would record it.
    ///
    /// `secrets_dir` is the one [`ResourceParams::resources`] is handed.
    pub fn secret_source_not_for(
        &self,
        root: &Path,
        secrets_dir: &Path,
        os: OsKind,
    ) -> Option<HostPathValidationError> {
        match (os, self) {
            (OsKind::Linux | OsKind::Macos, _) => None,
            (
                OsKind::Windows,
                ResourceParams::File(FileParams::Sourced {
                    source,
                    source_span,
                    ..
                }),
            ) if file::is_secret_source(source, root, secrets_dir) => {
                Some(HostPathValidationError::SecretSourceForWindows {
                    path: source.clone(),
                    span: source_span.clone(),
                })
            }
            (OsKind::Windows, _) => None,
        }
    }

    /// What a run that was staged a copy of the project refuses these
    /// params for: a `linked` file or directory, whose link would lead
    /// into the copy, which such a run removes as it ends. `None` for
    /// every other item, and the caller's to ask only where the project
    /// was staged: a link into a project that stays is what `linked` is
    /// for.
    ///
    /// The error is placed where the plan writes the source, as a source
    /// that is missing is.
    pub fn linked_from_a_staged_copy(&self) -> Option<HostPathValidationError> {
        let (resource, link, to, span) = match self {
            ResourceParams::File(FileParams::Linked {
                source,
                source_span,
                path,
                ..
            }) => ("file", path.to_string(), source, source_span),
            ResourceParams::Directory(DirectoryParams::Linked {
                source,
                source_span,
                path,
                ..
            }) => ("directory", path.to_string(), source, source_span),
            _ => return None,
        };
        Some(HostPathValidationError::LinkedFromAStagedCopy {
            resource,
            link,
            to: to.clone(),
            span: span.clone(),
        })
    }
}

/// Resolve `path`'s metadata, classifying symlink chains by what they
/// ultimately resolve to. Returns `Ok(None)` if `path` (or anywhere along its
/// symlink chain) does not exist, so callers can map both into a "source
/// missing" diagnostic without caring whether the dangling part is the path
/// itself or somewhere down the link chain.
async fn resolved_metadata(path: &std::path::Path) -> Result<Option<std::fs::Metadata>, FsError> {
    let metadata = match tokio::fs::symlink_metadata(path).await {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(FsError::Metadata {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if !metadata.file_type().is_symlink() {
        return Ok(Some(metadata));
    }
    // Symlink - `tokio::fs::metadata` is `stat(2)`, which walks the full
    // chain. Dangling anywhere along the chain reads as NotFound; surface
    // as None so the caller's `Missing` diagnostic fires (the link is
    // useless either way).
    match tokio::fs::metadata(path).await {
        Ok(m) => Ok(Some(m)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(FsError::Metadata {
            path: path.to_path_buf(),
            source,
        }),
    }
}

async fn check_source_is_file(
    root: &Path,
    source: &SourceName,
    span: &Span,
) -> Result<(), HostPathValidationError> {
    let Some(metadata) = resolved_metadata(&source.location(root)).await? else {
        return Err(HostPathValidationError::FileSourceMissing {
            path: source.clone(),
            span: span.clone(),
        });
    };
    if !metadata.is_file() {
        return Err(HostPathValidationError::FileSourceNotFile {
            path: source.clone(),
            span: span.clone(),
        });
    }
    Ok(())
}

async fn check_source_is_directory(
    root: &Path,
    source: &SourceName,
    span: &Span,
) -> Result<(), HostPathValidationError> {
    let Some(metadata) = resolved_metadata(&source.location(root)).await? else {
        return Err(HostPathValidationError::DirectorySourceMissing {
            path: source.clone(),
            span: span.clone(),
        });
    };
    if !metadata.is_dir() {
        return Err(HostPathValidationError::DirectorySourceNotDirectory {
            path: source.clone(),
            span: span.clone(),
        });
    }
    Ok(())
}

/// Refuse the source directory `source` where it is a link itself, or a
/// link lies anywhere in its tree, by the first one a walk in the order
/// of the names finds. The walk follows no link and reads each directory
/// once, so its cost is that of the copy the source is for.
async fn check_source_holds_no_link(
    root: &Path,
    source: &SourceName,
    span: &Span,
) -> Result<(), HostPathValidationError> {
    let top = source.location(root);
    let is_a_link = tokio::fs::symlink_metadata(&top)
        .await
        .map_err(|source| FsError::Metadata {
            path: top.clone(),
            source,
        })?
        .file_type()
        .is_symlink();
    if is_a_link {
        return Err(HostPathValidationError::LinkAsASourceForWindows {
            path: source.clone(),
            span: span.clone(),
        });
    }
    let mut directories = vec![top.clone()];
    while let Some(directory) = directories.pop() {
        let mut entries = lusid_fs::read_dir(&directory).await?;
        entries.sort();
        let mut below = Vec::new();
        for entry in entries {
            let kind = tokio::fs::symlink_metadata(&entry)
                .await
                .map_err(|source| FsError::Metadata {
                    path: entry.clone(),
                    source,
                })?
                .file_type();
            if kind.is_symlink() {
                let within = entry.strip_prefix(&top);
                debug_assert!(within.is_ok(), "an entry of the walk lies under its top");
                let within = within.unwrap_or(&entry);
                let link = lusid_system::name_in_project(OsKind::BUILT_FOR, within);
                return Err(HostPathValidationError::LinkInASourceForWindows {
                    path: source.clone(),
                    link: link.to_string_lossy().into_owned(),
                    span: span.clone(),
                });
            }
            if kind.is_dir() {
                below.push(entry);
            }
        }
        // The first of them is walked next.
        directories.extend(below.into_iter().rev());
    }
    Ok(())
}

/// The keys a package in pacman's database may be managed by: a
/// `pacman` item's and an `aur` item's. Both types install into the one
/// database, and a removal by either takes the package from it.
fn held_by_pacman(package: &str) -> [AtomKey; 2] {
    [
        AtomKey::new(Pacman::ID, package),
        AtomKey::new(Aur::ID, package),
    ]
}

/// Whether `found` is the type of a key: the id of a resource type an
/// atom's key is written under. `secret` is none, since a secret's file
/// is a `file`. A machine's list is read by it, so a new type joins it,
/// and a test holds it to the [`catalog`].
pub fn is_key_type(found: &str) -> bool {
    [
        Apt::ID,
        AptRefresh::ID,
        AptRepo::ID,
        AptUpgrade::ID,
        Aur::ID,
        File::ID,
        Directory::ID,
        Brew::ID,
        BrewRefresh::ID,
        BrewUpgrade::ID,
        Defaults::ID,
        Registry::ID,
        Winget::ID,
        WingetUpgrade::ID,
        WindowsService::ID,
        ScheduledTask::ID,
        Launchd::ID,
        Flatpak::ID,
        FlatpakRemote::ID,
        Pacman::ID,
        PacmanUpgrade::ID,
        Podman::ID,
        Command::ID,
        Git::ID,
        Systemd::ID,
        User::ID,
        Group::ID,
    ]
    .contains(&found)
}

impl ResourceChange {
    /// The key of every thing the change removes: for the removal of a
    /// package, each package it names and each that goes with them
    /// ([`AptChange::takes`], [`PacmanChange::takes`]). None for any
    /// other change, which removes its own thing alone or nothing.
    ///
    /// A package pacman removes is given under both of its keys
    /// ([`held_by_pacman`]): whichever type an item or a set holds it
    /// by, it is the one package.
    ///
    /// A run reads it to refuse a removal that takes a thing it keeps.
    pub fn takes(&self) -> Vec<AtomKey> {
        let by_pacman = |packages: Vec<&str>| -> Vec<AtomKey> {
            packages.into_iter().flat_map(held_by_pacman).collect()
        };
        match self {
            ResourceChange::Apt(change) => change
                .takes()
                .map(|package| AtomKey::new(Apt::ID, package))
                .collect(),
            ResourceChange::Pacman(change) => by_pacman(change.takes()),
            ResourceChange::Aur(change) => by_pacman(change.takes()),
            _ => Vec::new(),
        }
    }

    /// How far a removal reaches on the machine, where this is the change
    /// a removal makes: [`ResourceType::undo_reach`] of the change's type.
    /// The match names every type, so that a new one says which it is.
    pub fn undo_reach(&self) -> UndoReach {
        use ResourceChange as Change;
        match self {
            Change::Apt(_) => Apt::undo_reach(),
            Change::AptRefresh(_) => AptRefresh::undo_reach(),
            Change::AptRepo(_) => AptRepo::undo_reach(),
            Change::AptUpgrade(_) => AptUpgrade::undo_reach(),
            Change::Aur(_) => Aur::undo_reach(),
            Change::File(_) => File::undo_reach(),
            Change::Directory(_) => Directory::undo_reach(),
            Change::Brew(_) => Brew::undo_reach(),
            Change::BrewRefresh(_) => BrewRefresh::undo_reach(),
            Change::BrewUpgrade(_) => BrewUpgrade::undo_reach(),
            Change::Defaults(_) => Defaults::undo_reach(),
            Change::Registry(_) => Registry::undo_reach(),
            Change::Winget(_) => Winget::undo_reach(),
            Change::WingetUpgrade(_) => WingetUpgrade::undo_reach(),
            Change::WindowsService(_) => WindowsService::undo_reach(),
            Change::ScheduledTask(_) => ScheduledTask::undo_reach(),
            Change::Launchd(_) => Launchd::undo_reach(),
            Change::Flatpak(_) => Flatpak::undo_reach(),
            Change::FlatpakRemote(_) => FlatpakRemote::undo_reach(),
            Change::Pacman(_) => Pacman::undo_reach(),
            Change::PacmanUpgrade(_) => PacmanUpgrade::undo_reach(),
            Change::Podman(_) => Podman::undo_reach(),
            Change::Command(_) => Command::undo_reach(),
            Change::Git(_) => Git::undo_reach(),
            Change::Systemd(_) => Systemd::undo_reach(),
            Change::User(_) => User::undo_reach(),
            Change::Group(_) => Group::undo_reach(),
        }
    }

    /// The packages an upgrade's change names, each with the version
    /// installed and the version the upgrade installs. `None` for a
    /// change that is no upgrade.
    ///
    /// An apply held to a change set reads it to name each package that
    /// is not as approved, where an upgrade stops. The match names every
    /// type, so that a new one says which it is: a package manager's
    /// upgrade item gives its packages here, and its stop then names
    /// them with no code of its own.
    pub fn upgrades(&self) -> Option<VersionSteps> {
        use ResourceChange::*;
        match self {
            AptUpgrade(change) => Some(change.steps()),
            BrewUpgrade(change) => Some(change.steps()),
            PacmanUpgrade(change) => Some(change.steps()),
            WingetUpgrade(change) => Some(change.steps()),
            Apt(_) | AptRefresh(_) | AptRepo(_) | Aur(_) | File(_) | Brew(_) | BrewRefresh(_)
            | Defaults(_) | Registry(_) | Winget(_) | WindowsService(_) | ScheduledTask(_)
            | Directory(_) | Flatpak(_) | FlatpakRemote(_) | Launchd(_) | Pacman(_) | Podman(_)
            | Command(_) | Git(_) | Systemd(_) | User(_) | Group(_) => None,
        }
    }

    /// The change with what it replaces left out, for a type whose change
    /// holds that: a file's write ([`FileChange::less_what_it_replaces`]).
    /// A change of any other type as it is, compared whole. An upgrade's
    /// change is one: a yes was given to each package's old version and
    /// its new. The match names every type, so that a new one says which
    /// it is.
    pub fn less_what_it_replaces(&self) -> Self {
        use ResourceChange::*;
        match self {
            File(change) => File(change.less_what_it_replaces()),
            Apt(_) | AptRefresh(_) | AptRepo(_) | AptUpgrade(_) | Aur(_) | Brew(_)
            | BrewRefresh(_) | BrewUpgrade(_) | Defaults(_) | Registry(_) | Winget(_)
            | WingetUpgrade(_) | WindowsService(_) | ScheduledTask(_) | Directory(_)
            | Flatpak(_) | FlatpakRemote(_) | Launchd(_) | Pacman(_) | PacmanUpgrade(_)
            | Podman(_) | Command(_) | Git(_) | Systemd(_) | User(_) | Group(_) => self.clone(),
        }
    }

    /// Lower a change into the concrete operations that execute it, preserving any
    /// intra-change ordering (e.g. `apt update` before `apt install`).
    pub fn operations(self) -> Vec<CausalityTree<Operation>> {
        match self {
            ResourceChange::Apt(change) => Apt::operations(change),
            ResourceChange::AptRefresh(change) => AptRefresh::operations(change),
            ResourceChange::AptRepo(change) => AptRepo::operations(change),
            ResourceChange::AptUpgrade(change) => AptUpgrade::operations(change),
            ResourceChange::Aur(change) => Aur::operations(change),
            ResourceChange::File(change) => File::operations(change),
            ResourceChange::Directory(change) => Directory::operations(change),
            ResourceChange::Brew(change) => Brew::operations(change),
            ResourceChange::BrewRefresh(change) => BrewRefresh::operations(change),
            ResourceChange::BrewUpgrade(change) => BrewUpgrade::operations(change),
            ResourceChange::Defaults(change) => Defaults::operations(change),
            ResourceChange::Registry(change) => Registry::operations(change),
            ResourceChange::Winget(change) => Winget::operations(change),
            ResourceChange::WingetUpgrade(change) => WingetUpgrade::operations(change),
            ResourceChange::WindowsService(change) => WindowsService::operations(change),
            ResourceChange::ScheduledTask(change) => ScheduledTask::operations(change),
            ResourceChange::Launchd(change) => Launchd::operations(change),
            ResourceChange::Flatpak(change) => Flatpak::operations(change),
            ResourceChange::FlatpakRemote(change) => FlatpakRemote::operations(change),
            ResourceChange::Pacman(change) => Pacman::operations(change),
            ResourceChange::PacmanUpgrade(change) => PacmanUpgrade::operations(change),
            ResourceChange::Podman(change) => Podman::operations(change),
            ResourceChange::Command(change) => Command::operations(change),
            ResourceChange::Git(change) => Git::operations(change),
            ResourceChange::Systemd(change) => Systemd::operations(change),
            ResourceChange::User(change) => User::operations(change),
            ResourceChange::Group(change) => Group::operations(change),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lusid_operation::operations::file::FilePath;
    use rimu::SourceId;
    use tempfile::tempdir;

    /// The source at `p`, which is in no project of these tests.
    fn source_at(p: &std::path::Path) -> SourceName {
        SourceName::Outside(p.to_string_lossy().into())
    }

    /// The project's directory, which holds nothing: a source of these
    /// tests is outside it unless the test says otherwise.
    fn root() -> &'static Path {
        Path::new("/project")
    }

    fn empty_span() -> Span {
        Span::new(SourceId::empty(), 0, 0)
    }

    fn file_sourced(source: SourceName) -> ResourceParams {
        ResourceParams::File(FileParams::Sourced {
            source,
            source_span: empty_span(),
            path: FilePath::new("/tmp/lusid-validate-test-target"),
            mode: None,
            user: None,
            group: None,
            sudo: false,
        })
    }

    fn directory_sourced(source: SourceName) -> ResourceParams {
        ResourceParams::Directory(DirectoryParams::Sourced {
            source,
            source_span: empty_span(),
            path: FilePath::new("/tmp/lusid-validate-test-target"),
            mode: None,
            user: None,
            group: None,
            sudo: false,
        })
    }

    fn file_linked(source: SourceName) -> ResourceParams {
        ResourceParams::File(FileParams::Linked {
            source,
            source_span: empty_span(),
            path: FilePath::new("/tmp/lusid-validate-test-target"),
            sudo: false,
        })
    }

    fn directory_linked(source: SourceName) -> ResourceParams {
        ResourceParams::Directory(DirectoryParams::Linked {
            source,
            source_span: empty_span(),
            path: FilePath::new("/tmp/lusid-validate-test-target"),
            sudo: false,
        })
    }

    #[test]
    fn a_linked_file_and_a_linked_directory_are_what_a_staged_copy_refuses_and_a_sourced_one_is_not()
     {
        let source = || SourceName::within(root(), &root().join("files/motd"));

        for (linked, resource) in [
            (file_linked(source()), "file"),
            (directory_linked(source()), "directory"),
        ] {
            let refused = linked
                .linked_from_a_staged_copy()
                .expect("a linked item is refused");
            let message = refused.to_string();
            assert!(
                message.contains(&format!("@resource/{resource} resource")),
                "{message}"
            );
            assert!(
                message.contains("/tmp/lusid-validate-test-target"),
                "{message}"
            );
            assert!(message.contains("files/motd"), "{message}");
            assert!(message.contains(r#"state: "sourced""#), "{message}");
        }
        for sourced in [file_sourced(source()), directory_sourced(source())] {
            assert!(sourced.linked_from_a_staged_copy().is_none());
        }
    }

    #[tokio::test]
    async fn file_sourced_validates_when_source_is_a_file() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        tokio::fs::write(&source, b"x").await.unwrap();
        file_sourced(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .expect("file source should validate");
    }

    #[tokio::test]
    async fn file_sourced_errors_when_source_is_missing() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("missing.txt");
        let err = file_sourced(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::FileSourceMissing { .. }
        ));
    }

    #[tokio::test]
    async fn file_sourced_errors_when_source_is_a_directory() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("a-dir");
        tokio::fs::create_dir(&source).await.unwrap();
        let err = file_sourced(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::FileSourceNotFile { .. }
        ));
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn file_sourced_follows_symlinks_to_files() {
        // A symlink-to-file is fine: the bytes still resolve to a regular
        // file, which is what `state: "sourced"` ultimately needs.
        let dir = tempdir().unwrap();
        let real = dir.path().join("real.txt");
        tokio::fs::write(&real, b"x").await.unwrap();
        let link = dir.path().join("link.txt");
        tokio::fs::symlink(&real, &link).await.unwrap();
        file_sourced(source_at(&link))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .expect("symlink to file should validate");
    }

    #[tokio::test]
    async fn directory_sourced_validates_when_source_is_a_directory() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src");
        tokio::fs::create_dir(&source).await.unwrap();
        directory_sourced(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .expect("directory source should validate");
    }

    #[tokio::test]
    async fn directory_sourced_errors_when_source_is_missing() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("missing");
        let err = directory_sourced(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::DirectorySourceMissing { .. }
        ));
    }

    #[tokio::test]
    async fn directory_sourced_errors_when_source_is_a_file() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        tokio::fs::write(&source, b"x").await.unwrap();
        let err = directory_sourced(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::DirectorySourceNotDirectory { .. }
        ));
    }

    /// lusid makes no link on Windows, so the source of a directory for a
    /// Windows machine holds none, at any depth. On Linux and on macOS a
    /// link in a source is copied as a link.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_sourced_directory_whose_source_holds_a_link_is_refused_for_windows_by_the_link_s_place_and_taken_for_linux_and_macos()
     {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src");
        std::fs::create_dir_all(source.join("a")).unwrap();
        std::fs::create_dir_all(source.join("b/deep")).unwrap();
        std::fs::write(source.join("a/file"), b"x").unwrap();
        let params = directory_sourced(source_at(&source));
        for os in OsKind::all() {
            let validated = params.validate_host_paths(root(), *os).await;
            validated.unwrap_or_else(|error| panic!("{os}: a source with no link: {error}"));
        }

        std::os::unix::fs::symlink("../../a/file", source.join("b/deep/link")).unwrap();
        for os in [OsKind::Linux, OsKind::Macos] {
            let validated = params.validate_host_paths(root(), os).await;
            validated.unwrap_or_else(|error| panic!("{os}: a link is copied as a link: {error}"));
        }
        let error = params
            .validate_host_paths(root(), OsKind::Windows)
            .await
            .expect_err("a link in a source for Windows");
        let HostPathValidationError::LinkInASourceForWindows { link, .. } = &error else {
            panic!("expected LinkInASourceForWindows, got {error:?}");
        };
        assert_eq!(link, "b/deep/link");
        assert!(
            error.to_string().ends_with(
                "for @resource/directory resource holds a link, b/deep/link, and lusid makes no link for windows: take the link out of the source, or leave the directory that holds it out of the plan"
            ),
            "{error}"
        );

        // A link to a directory is a link too, and is not walked into.
        std::fs::remove_file(source.join("b/deep/link")).unwrap();
        std::os::unix::fs::symlink("b", source.join("also-b")).unwrap();
        let error = params
            .validate_host_paths(root(), OsKind::Windows)
            .await
            .expect_err("a link to a directory in a source for Windows");
        assert!(
            matches!(&error, HostPathValidationError::LinkInASourceForWindows { link, .. } if link == "also-b"),
            "{error:?}"
        );

        // A source that is itself a link is not followed either.
        let linked = dir.path().join("linked-src");
        std::os::unix::fs::symlink(source.join("a"), &linked).unwrap();
        let params = directory_sourced(source_at(&linked));
        for os in [OsKind::Linux, OsKind::Macos] {
            let validated = params.validate_host_paths(root(), os).await;
            validated.unwrap_or_else(|error| panic!("{os}: a source that is a link: {error}"));
        }
        let error = params
            .validate_host_paths(root(), OsKind::Windows)
            .await
            .expect_err("a source that is a link, for Windows");
        assert!(
            matches!(
                &error,
                HostPathValidationError::LinkAsASourceForWindows { .. }
            ),
            "{error:?}"
        );
        assert!(
            error.to_string().ends_with(
                "is a link, and lusid follows no link for windows: name the directory it leads to"
            ),
            "{error}"
        );
    }

    // --- `state: "linked"` reuses the same file/directory checks ---------

    #[tokio::test]
    async fn file_linked_validates_when_source_is_a_file() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        tokio::fs::write(&source, b"x").await.unwrap();
        file_linked(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .expect("file source should validate");
    }

    #[tokio::test]
    async fn file_linked_errors_when_source_is_missing() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("missing.txt");
        let err = file_linked(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::FileSourceMissing { .. }
        ));
    }

    #[tokio::test]
    async fn file_linked_errors_when_source_is_a_directory() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("a-dir");
        tokio::fs::create_dir(&source).await.unwrap();
        let err = file_linked(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::FileSourceNotFile { .. }
        ));
    }

    #[tokio::test]
    async fn directory_linked_validates_when_source_is_a_directory() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src");
        tokio::fs::create_dir(&source).await.unwrap();
        directory_linked(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .expect("directory source should validate");
    }

    #[tokio::test]
    async fn directory_linked_errors_when_source_is_missing() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("missing");
        let err = directory_linked(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::DirectorySourceMissing { .. }
        ));
    }

    #[tokio::test]
    async fn directory_linked_errors_when_source_is_a_file() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        tokio::fs::write(&source, b"x").await.unwrap();
        let err = directory_linked(source_at(&source))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::DirectorySourceNotDirectory { .. }
        ));
    }

    #[tokio::test]
    async fn unrelated_resource_params_are_a_no_op() {
        // Non-sourced resources don't reach the filesystem at all.
        let absent = ResourceParams::File(FileParams::Absent {
            path: FilePath::new("/tmp/never-touched"),
            sudo: false,
        });
        absent
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .expect("no-op");
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn file_sourced_errors_when_source_is_a_symlink_to_a_directory() {
        let dir = tempdir().unwrap();
        let real_dir = dir.path().join("real-dir");
        tokio::fs::create_dir(&real_dir).await.unwrap();
        let link = dir.path().join("link-to-dir");
        tokio::fs::symlink(&real_dir, &link).await.unwrap();

        let err = file_sourced(source_at(&link))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::FileSourceNotFile { .. }
        ));
    }

    /// A dangling symlink as source surfaces as `*Missing`, not the lower-
    /// level `FsError::Metadata` - the operator's mental model is "the
    /// source isn't there", and where exactly the chain breaks isn't useful
    /// at the diagnostic layer.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn file_sourced_dangling_symlink_reports_missing() {
        let dir = tempdir().unwrap();
        let dangling_target = dir.path().join("never-existed.txt");
        let link = dir.path().join("dangle.txt");
        tokio::fs::symlink(&dangling_target, &link).await.unwrap();

        let err = file_sourced(source_at(&link))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::FileSourceMissing { .. }
        ));
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn directory_sourced_dangling_symlink_reports_missing() {
        let dir = tempdir().unwrap();
        let dangling_target = dir.path().join("never-existed");
        let link = dir.path().join("dangle");
        tokio::fs::symlink(&dangling_target, &link).await.unwrap();

        let err = directory_sourced(source_at(&link))
            .validate_host_paths(root(), OsKind::Linux)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::DirectorySourceMissing { .. }
        ));
    }

    // -- host sources ---------------------------------------------------

    /// Each source `validate_host_paths` checks is one `host_sources`
    /// lists, as the kind it is checked as.
    #[test]
    fn the_host_sources_of_params_are_each_source_they_validate_as_a_file_or_a_directory() {
        let path = |path: &str| SourceName::within(root(), Path::new(path));
        let file = |path: &str| HostSource::File(PathBuf::from(path));
        let directory = |path: &str| HostSource::Directory(PathBuf::from(path));

        assert_eq!(
            file_sourced(path("/project/motd")).host_sources(root()),
            [file("/project/motd")]
        );
        assert_eq!(
            file_linked(path("/project/motd")).host_sources(root()),
            [file("/project/motd")]
        );
        assert_eq!(
            directory_sourced(path("/project/site")).host_sources(root()),
            [directory("/project/site")]
        );
        assert_eq!(
            directory_linked(path("/project/site")).host_sources(root()),
            [directory("/project/site")]
        );
    }

    #[tokio::test]
    async fn a_source_of_the_project_is_listed_and_looked_for_where_the_root_holds_it() {
        let motd = SourceName::InProject("files/motd".into());
        assert_eq!(
            file_sourced(motd.clone()).host_sources(Path::new("/stage/runs/a/project")),
            [HostSource::File(PathBuf::from(
                "/stage/runs/a/project/files/motd"
            ))]
        );

        let dir = tempdir().unwrap();
        std::fs::create_dir(dir.path().join("files")).unwrap();
        std::fs::write(dir.path().join("files/motd"), b"x").unwrap();
        let params = file_sourced(motd);
        let under_the_root = params.validate_host_paths(dir.path(), OsKind::Linux).await;
        under_the_root.expect("the source is there, under the root");
        // Under another root it is not there, and the error names the
        // source as the stream does, with no root in it.
        let elsewhere = dir.path().join("files");
        let err = params
            .validate_host_paths(&elsewhere, OsKind::Linux)
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "source host-path files/motd for @resource/file resource was not found"
        );
    }

    #[test]
    fn params_that_read_no_host_path_have_no_host_source() {
        let present = ResourceParams::Directory(DirectoryParams::Present {
            path: FilePath::new("/srv/site"),
            mode: None,
            user: None,
            group: None,
            keep_only: None,
            sudo: false,
        });

        assert_eq!(present.host_sources(root()), []);
    }

    fn undo_of(key: &AtomKey, sudo: bool, first: First) -> Undo<Resource> {
        Resource::undo(&Made {
            key,
            sudo,
            first,
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    /// A user, a group, a git checkout and a command that lusid made are
    /// each left: the type's undo says so, whether or not the item
    /// reached the thing under `sudo`, and gives no atom to probe.
    #[test]
    fn the_undo_of_a_user_a_group_a_git_checkout_and_a_command_lusid_made_each_answers_that_the_thing_is_left()
     {
        let made = First::Thing(Did::Made);
        for key in [
            AtomKey::new("user", "deploy"),
            AtomKey::new("group", "www"),
            AtomKey::new("git", "/srv/site"),
            AtomKey::new("command", "web/tool"),
        ] {
            for sudo in [false, true] {
                assert_eq!(undo_of(&key, sudo, made), Undo::Leave, "{key}, sudo {sudo}");
            }
        }
    }

    /// A key of no type lusid knows answers that it waits, as a type
    /// whose undo is not built would.
    #[test]
    fn the_undo_of_a_type_whose_undo_is_not_built_answers_that_its_key_waits() {
        let key = AtomKey::new("no-such-type", "thing");

        assert_eq!(undo_of(&key, false, First::Thing(Did::Made)), Undo::Wait);
    }

    /// A unit, a flatpak, a flatpak remote and a container that lusid
    /// made are each removed by their type's own atom.
    #[test]
    fn the_undo_of_a_unit_a_flatpak_a_flatpak_remote_and_a_container_lusid_made_is_its_type_s_atom()
    {
        let made = First::Thing(Did::Made);
        let unit = First::Unit {
            enabling: Did::Made,
            starting: Some(Did::Made),
        };
        for (key, first) in [
            (AtomKey::new("systemd", "nginx.service"), unit),
            (AtomKey::new("brew", "cask/firefox"), made),
            (AtomKey::new("defaults", "com.apple.dock/autohide"), made),
            (AtomKey::new("launchd", "com.example.sync"), made),
            (AtomKey::new("flatpak", "org.gnome.Maps"), made),
            (AtomKey::new("flatpak-remote", "flathub"), made),
            (AtomKey::new("podman", "web"), made),
            (
                AtomKey::new("registry", "HKCU\\Software\\Example\\\\level"),
                made,
            ),
            (AtomKey::new("winget", "jqlang.jq"), made),
            (AtomKey::new("scheduled-task", "lusid-test"), made),
            (AtomKey::new("windows-service", "lusid-test"), made),
            (AtomKey::new("windows-service", "lusid-test"), unit),
        ] {
            let Undo::Remove(undo) = undo_of(&key, false, first) else {
                panic!("{key} has an undo");
            };
            assert_eq!(undo.key(&""), key);
        }
    }
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;
    use crate::resources::file::FileResource;
    use lusid_operation::operations::file::FilePath;
    use rimu::SourceId;

    /// Every type of the catalog is the type of a key, but `secret`,
    /// whose file is a `file`: so a new type is one a list can name.
    #[test]
    fn every_type_of_the_catalog_but_secret_is_the_type_of_a_key() {
        for entry in catalog() {
            let is_secret = entry.resource_type == "secret";
            assert_eq!(
                is_key_type(entry.resource_type),
                !is_secret,
                "{}",
                entry.resource_type
            );
        }
        assert!(!is_key_type("motd"));
    }

    fn empty_span() -> Span {
        Span::new(SourceId::empty(), 0, 0)
    }

    /// A run that covers one of these authenticates to `sudo` as it
    /// starts: each type's answer, and each side of a type that has two.
    #[test]
    fn an_atom_says_whether_its_probe_and_its_change_start_sudo() {
        use serde_json::json;

        let under_sudo = |written: serde_json::Value| {
            let atom: Resource = serde_json::from_value(written.clone())
                .unwrap_or_else(|error| panic!("{written}: {error}"));
            let UnderSudo { probe, change } = atom.under_sudo();
            (probe, change)
        };
        // Probed as the worker's user, and changed under `sudo`.
        for written in [
            json!({ "Apt": { "Present": { "package": "curl" } } }),
            json!({ "Apt": { "Absent": { "package": "curl", "with": ["libcurl4t64"] } } }),
            json!({ "Pacman": { "Present": { "package": "curl" } } }),
            json!({ "Pacman": { "Absent": { "package": "curl", "with": ["libcurl"] } } }),
            json!({ "Aur": { "Present": { "package": "paru-bin" } } }),
            json!({ "Aur": { "Absent": { "package": "paru-bin", "with": [] } } }),
            json!({ "AptRepo": { "Present": {
                "name": "docker",
                "sources_path": "/etc/apt/sources.list.d/docker.sources",
                "sources_content": "Types: deb",
                "key_url": "https://download.docker.com/linux/debian/gpg",
                "key_path": "/etc/apt/keyrings/docker.asc",
            } } }),
            json!({ "AptRepo": { "Unmade": {
                "name": "docker",
                "sources_path": "/etc/apt/sources.list.d/docker.sources",
                "key_path": "/etc/apt/keyrings/docker.asc",
                "wrote": null,
            } } }),
            json!({ "AptRefresh": {} }),
            json!({ "AptUpgrade": {} }),
            json!({ "User": { "Absent": { "name": "deploy", "remove_home": false } } }),
            json!({ "Group": { "Absent": { "name": "deploy" } } }),
            json!({ "Systemd": { "name": "nginx.service", "enabled": true, "active": true, "user": false } }),
            json!({ "Flatpak": { "Absent": { "name": "org.gimp.GIMP", "user": false, "delete_data": false } } }),
            json!({ "FlatpakRemote": { "Absent": { "name": "flathub", "user": false } } }),
            json!({ "Launchd": { "Loaded": { "job": { "name": "com.example.backup", "user": false }, "plist": "/Library/LaunchDaemons/com.example.backup.plist" } } }),
        ] {
            assert_eq!(under_sudo(written.clone()), (false, true), "{written}");
        }
        // An item with `sudo: true`: both. And an upgrade of pacman's
        // packages, by its type: its probe fetches under `sudo`.
        for written in [
            json!({ "PacmanUpgrade": {} }),
            json!({ "File": { "Absent": { "path": "/etc/motd", "sudo": true } } }),
            json!({ "Directory": { "Absent": { "path": "/etc/app", "sudo": true } } }),
            json!({ "Podman": { "Absent": { "name": "redis", "sudo": true } } }),
            json!({ "Command": { "status": "Install", "is_installed": "false", "install": "true", "uninstall": null, "sudo": true } }),
            json!({ "Defaults": { "Absent": { "setting": { "domain": "com.apple.loginwindow", "key": "DisableFDEAutoLogin", "sudo": true } } } }),
            json!({ "Registry": { "Absent": { "place": { "hive": "Machine", "key": "SOFTWARE\\Policies\\Example", "name": "level" } } } }),
            json!({ "Winget": { "Absent": { "package": { "id": "jqlang.jq", "scope": "Machine" } } } }),
            json!({ "WingetUpgrade": { "scope": "Machine" } }),
            json!({ "WindowsService": { "Absent": { "name": "lusid-test" } } }),
            json!({ "ScheduledTask": { "Absent": { "name": "lusid-test", "sudo": true } } }),
            json!({ "ScheduledTask": { "Present": { "name": "lusid-test", "task": { "program": "x.exe", "arguments": "", "runs": { "AtBoot": { "account": "LocalService" } } } } } }),
        ] {
            assert_eq!(under_sudo(written.clone()), (true, true), "{written}");
        }
        // Neither.
        for written in [
            json!({ "File": { "Absent": { "path": "/home/me/.profile" } } }),
            json!({ "Directory": { "Absent": { "path": "/home/me/app" } } }),
            json!({ "Podman": { "Absent": { "name": "redis" } } }),
            json!({ "Command": { "status": "Install", "is_installed": "false", "install": "true", "uninstall": null } }),
            json!({ "Git": { "repo": "https://example.com/app.git", "path": "/srv/app", "version": null, "update": false, "force": false } }),
            json!({ "Brew": { "Present": { "package": "wget", "kind": "Formula" } } }),
            json!({ "Brew": { "Absent": { "package": "docker", "kind": "Cask" } } }),
            json!({ "BrewRefresh": {} }),
            json!({ "BrewUpgrade": {} }),
            json!({ "Defaults": { "Present": { "setting": { "domain": "com.apple.dock", "key": "autohide", "sudo": false }, "value": { "Bool": true } } } }),
            json!({ "Registry": { "Present": { "place": { "hive": "User", "key": "Software\\Example", "name": "level" }, "data": { "Dword": 2 } } } }),
            json!({ "Winget": { "Present": { "package": { "id": "jqlang.jq", "scope": "User" } } } }),
            json!({ "WingetUpgrade": { "scope": "User" } }),
            json!({ "ScheduledTask": { "Absent": { "name": "lusid-test", "sudo": false } } }),
            json!({ "ScheduledTask": { "Present": { "name": "lusid-test", "task": { "program": "x.exe", "arguments": "", "runs": "AtSignIn" } } } }),
            json!({ "Launchd": { "NotLoaded": { "job": { "name": "com.example.sync", "user": true } } } }),
            json!({ "Systemd": { "name": "syncthing.service", "enabled": true, "active": true, "user": true } }),
            json!({ "Flatpak": { "Absent": { "name": "org.gimp.GIMP", "user": true, "delete_data": false } } }),
            json!({ "FlatpakRemote": { "Absent": { "name": "flathub", "user": true } } }),
        ] {
            assert_eq!(under_sudo(written.clone()), (false, false), "{written}");
        }
    }

    // Rests on a path that starts with `/` being absolute on the machine
    // lusid runs on, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_file_sourced_from_the_secrets_directory_is_refused_for_windows_at_its_source_and_taken_for_linux_and_macos()
     {
        let (root, secrets) = (Path::new("/proj"), Path::new("/proj/secrets"));
        let sourced_from = |source: &str| {
            ResourceParams::File(FileParams::Sourced {
                source: SourceName::within(root, &root.join(source)),
                source_span: empty_span(),
                path: FilePath::new(r"C:\Users\ada\dest.txt"),
                mode: None,
                user: None,
                group: None,
                sudo: false,
            })
        };

        let secret = sourced_from("secrets/api.txt");
        for os in [OsKind::Linux, OsKind::Macos] {
            assert!(
                secret.secret_source_not_for(root, secrets, os).is_none(),
                "{os}"
            );
        }
        let refused = secret
            .secret_source_not_for(root, secrets, OsKind::Windows)
            .expect("a secret source, for Windows");
        assert!(
            matches!(
                &refused,
                HostPathValidationError::SecretSourceForWindows { .. }
            ),
            "{refused:?}"
        );
        assert!(
            refused.to_string().ends_with(
                "lies in the project's secrets directory, and lusid writes no secret's file for windows yet: a plan for windows takes no source from there"
            ),
            "{refused}"
        );

        // A source elsewhere in the project is no secret, for any system.
        for os in OsKind::all() {
            let plain = sourced_from("files/motd");
            assert!(
                plain.secret_source_not_for(root, secrets, *os).is_none(),
                "{os}"
            );
        }
    }

    // Rests on a path that starts with `/` being absolute on the machine
    // lusid runs on, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn resources_tag_is_secret_when_source_under_secrets_dir() {
        let params = ResourceParams::File(FileParams::Sourced {
            source: SourceName::within(Path::new("/proj"), Path::new("/proj/secrets/api.txt")),
            source_span: empty_span(),
            path: FilePath::new("/target/dest.txt"),
            mode: None,
            user: None,
            group: None,
            sudo: false,
        });
        let trees = params.resources(Path::new("/proj"), Path::new("/proj/secrets"));
        // Walk the first tree's leaves; the leading atom is `Sourced`.
        let leaf = collect_first_leaf(&trees[0]).expect("at least one leaf");
        match leaf {
            Resource::File(FileResource::Sourced { is_secret, .. }) => {
                assert!(*is_secret, "source under secrets_dir should mark is_secret");
            }
            other => panic!("expected File::Sourced, got {other:?}"),
        }
    }

    #[test]
    fn resources_leaves_is_secret_false_when_source_outside_secrets_dir() {
        let params = ResourceParams::File(FileParams::Sourced {
            source: SourceName::within(Path::new("/proj"), Path::new("/proj/files/app.conf")),
            source_span: empty_span(),
            path: FilePath::new("/target/app.conf"),
            mode: None,
            user: None,
            group: None,
            sudo: false,
        });
        let trees = params.resources(Path::new("/proj"), Path::new("/proj/secrets"));
        let leaf = collect_first_leaf(&trees[0]).expect("at least one leaf");
        match leaf {
            Resource::File(FileResource::Sourced { is_secret, .. }) => {
                assert!(
                    !is_secret,
                    "source outside secrets_dir should leave is_secret false"
                );
            }
            other => panic!("expected File::Sourced, got {other:?}"),
        }
    }

    fn collect_first_leaf(tree: &CausalityTree<Resource>) -> Option<&Resource> {
        use lusid_tree::Tree;
        match tree {
            Tree::Leaf { node, .. } => Some(node),
            Tree::Branch { children, .. } => children.iter().find_map(collect_first_leaf),
        }
    }
}
