//! User-facing resource types. See the crate README for the pipeline shape
//! and the conventions for adding a new resource.

use std::fmt::Display;
use std::path::{Path, PathBuf};

pub use crate::catalog::{CatalogEntry, catalog};
pub use crate::key::{AtomKey, AtomKeyError, Scope};
pub use crate::resources::*;

use async_trait::async_trait;
use lusid_causality::CausalityTree;
use lusid_ctx::Context;
use lusid_fs::FsError;
use lusid_operation::Operation;
use lusid_operation::operations::file::FileMode;
use lusid_operation::operations::podman_compose::PodmanComposeOperation;
pub use lusid_operation::{Left, Offline};
use lusid_params::{DeclaredParams, SourceName, in_a_file};
use rimu::Span;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod catalog;
pub mod key;
pub mod probe;
mod resources;

use crate::resources::apt::{Apt, AptChange, AptParams, AptResource, AptState};
use crate::resources::apt_repo::{
    AptRepo, AptRepoChange, AptRepoParams, AptRepoResource, AptRepoState,
};
use crate::resources::aur::{Aur, AurChange, AurParams, AurResource, AurState};
use crate::resources::command::{
    Command, CommandChange, CommandParams, CommandResource, CommandState,
};
use crate::resources::directory::{
    Directory, DirectoryChange, DirectoryParams, DirectoryResource, DirectoryState,
};
use crate::resources::file::{File, FileChange, FileParams, FileResource, FileState};
use crate::resources::flatpak::{
    Flatpak, FlatpakChange, FlatpakParams, FlatpakResource, FlatpakState,
};
use crate::resources::flatpak_remote::{
    FlatpakRemote, FlatpakRemoteChange, FlatpakRemoteParams, FlatpakRemoteResource,
    FlatpakRemoteState,
};
use crate::resources::git::{Git, GitChange, GitParams, GitResource, GitState};
use crate::resources::group::{Group, GroupChange, GroupParams, GroupResource, GroupState};
use crate::resources::pacman::{Pacman, PacmanChange, PacmanParams, PacmanResource, PacmanState};
use crate::resources::podman::{Podman, PodmanChange, PodmanParams, PodmanResource, PodmanState};
use crate::resources::podman_compose::{
    PodmanCompose, PodmanComposeChange, PodmanComposeParams, PodmanComposeResource,
    PodmanComposeState,
};
use crate::resources::secret::{Secret, SecretParams};
use crate::resources::systemd::{
    Systemd, SystemdChange, SystemdParams, SystemdResource, SystemdState,
};
use crate::resources::user::{User, UserChange, UserParams, UserResource, UserState};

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
    /// starts. Where something the atom requires is still to be applied,
    /// the atom cannot be probed yet, and a preview answers unknown for
    /// it. Where nothing is, the same error is a failed probe.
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
    AptRepo(AptRepoParams),
    Aur(AurParams),
    File(FileParams),
    Directory(DirectoryParams),
    Flatpak(FlatpakParams),
    FlatpakRemote(FlatpakRemoteParams),
    Pacman(PacmanParams),
    Podman(PodmanParams),
    PodmanCompose(PodmanComposeParams),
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
            AptRepo(params) => params.fmt(f),
            Aur(params) => params.fmt(f),
            File(params) => params.fmt(f),
            Directory(params) => params.fmt(f),
            Flatpak(params) => params.fmt(f),
            FlatpakRemote(params) => params.fmt(f),
            Pacman(params) => params.fmt(f),
            Podman(params) => params.fmt(f),
            PodmanCompose(params) => params.fmt(f),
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
/// atom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resource {
    Apt(AptResource),
    AptRepo(AptRepoResource),
    Aur(AurResource),
    File(FileResource),
    Directory(DirectoryResource),
    Flatpak(FlatpakResource),
    FlatpakRemote(FlatpakRemoteResource),
    Pacman(PacmanResource),
    Podman(PodmanResource),
    PodmanCompose(PodmanComposeResource),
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
            AptRepo(apt_repo) => apt_repo.fmt(f),
            Aur(aur) => aur.fmt(f),
            File(file) => file.fmt(f),
            Directory(directory) => directory.fmt(f),
            Flatpak(flatpak) => flatpak.fmt(f),
            FlatpakRemote(flatpak_remote) => flatpak_remote.fmt(f),
            Pacman(pacman) => pacman.fmt(f),
            Podman(podman) => podman.fmt(f),
            PodmanCompose(podman_compose) => podman_compose.fmt(f),
            Command(command) => command.fmt(f),
            Git(git) => git.fmt(f),
            Systemd(systemd) => systemd.fmt(f),
            User(user) => user.fmt(f),
            Group(group) => group.fmt(f),
        }
    }
}

/// Dispatcher over every resource's observed `State`.
///
/// Invariant: the variant always matches the originating `Resource` variant - see
/// [`Resource::change`] for the enforcement point.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ResourceState {
    Apt(AptState),
    AptRepo(AptRepoState),
    Aur(AurState),
    File(FileState),
    Directory(DirectoryState),
    Flatpak(FlatpakState),
    FlatpakRemote(FlatpakRemoteState),
    Pacman(PacmanState),
    Podman(PodmanState),
    PodmanCompose(PodmanComposeState),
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
            AptRepo(apt_repo) => apt_repo.fmt(f),
            Aur(aur) => aur.fmt(f),
            File(file) => file.fmt(f),
            Directory(directory) => directory.fmt(f),
            Flatpak(flatpak) => flatpak.fmt(f),
            FlatpakRemote(flatpak_remote) => flatpak_remote.fmt(f),
            Pacman(pacman) => pacman.fmt(f),
            Podman(podman) => podman.fmt(f),
            PodmanCompose(podman_compose) => podman_compose.fmt(f),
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

    #[error("apt-repo state error: {0}")]
    AptRepo(#[from] <AptRepo as ResourceType>::StateError),

    #[error("aur state error: {0}")]
    Aur(#[from] <Aur as ResourceType>::StateError),

    #[error("file state error: {0}")]
    File(#[from] <File as ResourceType>::StateError),

    #[error("directory state error: {0}")]
    Directory(#[from] <Directory as ResourceType>::StateError),

    #[error("flatpak state error: {0}")]
    Flatpak(#[from] <Flatpak as ResourceType>::StateError),

    #[error("flatpak-remote state error: {0}")]
    FlatpakRemote(#[from] <FlatpakRemote as ResourceType>::StateError),

    #[error("pacman state error: {0}")]
    Pacman(#[from] <Pacman as ResourceType>::StateError),

    #[error("podman state error: {0}")]
    Podman(#[from] <Podman as ResourceType>::StateError),

    #[error("podman-compose state error: {0}")]
    PodmanCompose(#[from] <PodmanCompose as ResourceType>::StateError),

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
            ResourceStateError::AptRepo(error) => AptRepo::cannot_probe_yet(error),
            ResourceStateError::Aur(error) => Aur::cannot_probe_yet(error),
            ResourceStateError::File(error) => File::cannot_probe_yet(error),
            ResourceStateError::Directory(error) => Directory::cannot_probe_yet(error),
            ResourceStateError::Flatpak(error) => Flatpak::cannot_probe_yet(error),
            ResourceStateError::FlatpakRemote(error) => FlatpakRemote::cannot_probe_yet(error),
            ResourceStateError::Pacman(error) => Pacman::cannot_probe_yet(error),
            ResourceStateError::Podman(error) => Podman::cannot_probe_yet(error),
            ResourceStateError::PodmanCompose(error) => PodmanCompose::cannot_probe_yet(error),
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
    AptRepo(AptRepoChange),
    Aur(AurChange),
    File(FileChange),
    Directory(DirectoryChange),
    Flatpak(FlatpakChange),
    FlatpakRemote(FlatpakRemoteChange),
    Pacman(PacmanChange),
    Podman(PodmanChange),
    PodmanCompose(PodmanComposeChange),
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
            AptRepo(apt_repo) => apt_repo.fmt(f),
            Aur(aur) => aur.fmt(f),
            File(file) => file.fmt(f),
            Directory(directory) => directory.fmt(f),
            Flatpak(flatpak) => flatpak.fmt(f),
            FlatpakRemote(flatpak_remote) => flatpak_remote.fmt(f),
            Pacman(pacman) => pacman.fmt(f),
            Podman(podman) => podman.fmt(f),
            PodmanCompose(podman_compose) => podman_compose.fmt(f),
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
            AptRepo(c) => c.kind(),
            Aur(c) => c.kind(),
            File(c) => c.kind(),
            Directory(c) => c.kind(),
            Flatpak(c) => c.kind(),
            FlatpakRemote(c) => c.kind(),
            Pacman(c) => c.kind(),
            Podman(c) => c.kind(),
            PodmanCompose(c) => c.kind(),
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
            ResourceParams::AptRepo(params) => typed::<AptRepo>(params, Resource::AptRepo),
            ResourceParams::Aur(params) => typed::<Aur>(params, Resource::Aur),
            ResourceParams::File(params) => typed::<File>(params, Resource::File)
                .into_iter()
                .map(|tree| tree.map(|r| mark_file_secret_source(r, root, secrets_dir)))
                .collect(),
            ResourceParams::Directory(params) => typed::<Directory>(params, Resource::Directory),
            ResourceParams::Flatpak(params) => typed::<Flatpak>(params, Resource::Flatpak),
            ResourceParams::FlatpakRemote(params) => {
                typed::<FlatpakRemote>(params, Resource::FlatpakRemote)
            }
            ResourceParams::Pacman(params) => typed::<Pacman>(params, Resource::Pacman),
            ResourceParams::Podman(params) => typed::<Podman>(params, Resource::Podman),
            ResourceParams::PodmanCompose(params) => {
                typed::<PodmanCompose>(params, Resource::PodmanCompose)
            }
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
            sudo,
        }) => Resource::File(file::FileResource::Sourced {
            is_secret: file::is_secret_source(&source, root, secrets_dir),
            source,
            path,
            mode,
            sudo,
        }),
        other => other,
    }
}

impl Resource {
    /// What this atom tells the atom that writes its thing: that atom's
    /// key, and the mode a write is to land the thing at. `Some` for the
    /// atom of a file's mode, and `None` for every other.
    ///
    /// A mode is an atom of its own, since it is probed and changed apart
    /// from the bytes. But a write makes a file anew, at some mode, so the
    /// atom that writes is told the mode its file is to be at
    /// ([`written_at`](Self::written_at)). The mode atom then finds
    /// nothing to do after a write, and still mends a mode that something
    /// else changed.
    ///
    /// Note(cc): a file's `user` and `group` are not told, so a write
    /// that replaces a file leaves it the writer's until their atoms run.
    /// A directory's mode is not either: a directory that is there is
    /// never made again.
    pub fn mode_of_its_thing(&self) -> Option<(AtomKey, FileMode)> {
        match self {
            Resource::File(resource) => resource.mode_of_its_file(),
            _ => None,
        }
    }

    /// This atom, told the mode a write is to land its thing at. An atom
    /// that writes no file is as it was.
    pub fn written_at(self, mode: FileMode) -> Self {
        match self {
            Resource::File(resource) => Resource::File(resource.written_at(mode)),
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
            Resource::Podman(resource) => {
                typed::<Podman>(
                    ctx,
                    resource,
                    ResourceState::Podman,
                    ResourceStateError::Podman,
                )
                .await
            }
            Resource::PodmanCompose(resource) => {
                typed::<PodmanCompose>(
                    ctx,
                    resource,
                    ResourceState::PodmanCompose,
                    ResourceStateError::PodmanCompose,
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
            (Resource::AptRepo(resource), ResourceState::AptRepo(state)) => {
                typed::<AptRepo>(resource, state, ResourceChange::AptRepo)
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
            (Resource::Flatpak(resource), ResourceState::Flatpak(state)) => {
                typed::<Flatpak>(resource, state, ResourceChange::Flatpak)
            }
            (Resource::FlatpakRemote(resource), ResourceState::FlatpakRemote(state)) => {
                typed::<FlatpakRemote>(resource, state, ResourceChange::FlatpakRemote)
            }
            (Resource::Pacman(resource), ResourceState::Pacman(state)) => {
                typed::<Pacman>(resource, state, ResourceChange::Pacman)
            }
            (Resource::Podman(resource), ResourceState::Podman(state)) => {
                typed::<Podman>(resource, state, ResourceChange::Podman)
            }
            (Resource::PodmanCompose(resource), ResourceState::PodmanCompose(state)) => {
                typed::<PodmanCompose>(resource, state, ResourceChange::PodmanCompose)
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
            Resource::AptRepo(resource) => AptRepo::offline(resource),
            Resource::Aur(resource) => Aur::offline(resource),
            Resource::File(resource) => File::offline(resource),
            Resource::Directory(resource) => Directory::offline(resource),
            Resource::Flatpak(resource) => Flatpak::offline(resource),
            Resource::FlatpakRemote(resource) => FlatpakRemote::offline(resource),
            Resource::Pacman(resource) => Pacman::offline(resource),
            Resource::Podman(resource) => Podman::offline(resource),
            Resource::PodmanCompose(resource) => PodmanCompose::offline(resource),
            Resource::Command(resource) => Command::offline(resource),
            Resource::Git(resource) => Git::offline(resource),
            Resource::Systemd(resource) => Systemd::offline(resource),
            Resource::User(resource) => User::offline(resource),
            Resource::Group(resource) => Group::offline(resource),
        }
    }

    /// This atom's key: what it is on the machine. `path` is the written
    /// path of the item that declared it, which keys an atom of a type
    /// that nothing on the machine names.
    pub fn key(&self, path: &impl Display) -> AtomKey {
        match self {
            Resource::Apt(resource) => Apt::key(resource, path),
            Resource::AptRepo(resource) => AptRepo::key(resource, path),
            Resource::Aur(resource) => Aur::key(resource, path),
            Resource::File(resource) => File::key(resource, path),
            Resource::Directory(resource) => Directory::key(resource, path),
            Resource::Flatpak(resource) => Flatpak::key(resource, path),
            Resource::FlatpakRemote(resource) => FlatpakRemote::key(resource, path),
            Resource::Pacman(resource) => Pacman::key(resource, path),
            Resource::Podman(resource) => Podman::key(resource, path),
            Resource::PodmanCompose(resource) => PodmanCompose::key(resource, path),
            Resource::Command(resource) => Command::key(resource, path),
            Resource::Git(resource) => Git::key(resource, path),
            Resource::Systemd(resource) => Systemd::key(resource, path),
            Resource::User(resource) => User::key(resource, path),
            Resource::Group(resource) => Group::key(resource, path),
        }
    }
}

/// Errors from [`ResourceParams::validate_host_paths`] - pre-apply checks that a
/// `host-path` source actually exists on the operator's machine and has the
/// expected type.
///
/// We catch typos and stale paths here rather than letting them surface as
/// confusing apply-time symlink/copy failures.
///
/// Variants attributable to a specific plan value carry the source's
/// [`Span`] so diagnostics can point back at the offending `.lusid` line -
/// see AGENTS.md "spans are load-bearing". The [`Self::Fs`] variant is a
/// low-level filesystem failure with no plan attribution, so it has no span.
/// Errors surfaced by [`ResourceParams::prepare`] - post-validation file I/O
/// (e.g. reading compose files for hash computation). Validation already
/// confirmed each path exists and has the expected type, so failures here
/// are the rare "file deleted between validate and prepare" race, a
/// permission problem, or a transient I/O issue. Span-attributable variants
/// carry the source span for diagnostics.
#[derive(Debug, Error)]
pub enum ResourcePrepareError {
    #[error("@resource/podman-compose: {0}")]
    PodmanCompose(#[from] crate::resources::podman_compose::PodmanComposePrepareError),
}

impl ResourcePrepareError {
    /// Where the plan wrote the source that could not be read: an entry of
    /// a compose resource's `files`, or its `env_file`. `None` for a source
    /// written in no file, as an entry of a list the run's parameters give.
    pub fn span(&self) -> Option<Span> {
        use crate::resources::podman_compose::PodmanComposePrepareError::{
            ComposeEnvFileRead, ComposeFileRead,
        };
        let span = match self {
            Self::PodmanCompose(ComposeFileRead { span, .. } | ComposeEnvFileRead { span, .. }) => {
                span
            }
        };
        in_a_file(span.clone())
    }
}

/// A `host-path` source that is not there, or is not what its field takes.
/// Each names the source as the stream does, by its [`SourceName`], and
/// never by where this machine looked for it.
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

    // A compose source's error names the module that reads it, a
    // resource's or a handler's operation's, as `COMPOSE_RESOURCE` and
    // `COMPOSE_OPERATION` spell them.
    #[error("compose file {path} (entry {index} of `files:`) for {module} was not found")]
    ComposeFileMissing {
        module: &'static str,
        path: SourceName,
        span: Span,
        index: usize,
    },

    #[error("compose file {path} (entry {index} of `files:`) for {module} is not a regular file")]
    ComposeFileNotFile {
        module: &'static str,
        path: SourceName,
        span: Span,
        index: usize,
    },

    #[error("compose env_file {path} for {module} was not found")]
    ComposeEnvFileMissing {
        module: &'static str,
        path: SourceName,
        span: Span,
    },

    #[error("compose env_file {path} for {module} is not a regular file")]
    ComposeEnvFileNotFile {
        module: &'static str,
        path: SourceName,
        span: Span,
    },

    #[error("compose working_dir {path} for {module} was not found")]
    ComposeWorkingDirMissing {
        module: &'static str,
        path: SourceName,
        span: Span,
    },

    #[error("compose working_dir {path} for {module} is not a directory")]
    ComposeWorkingDirNotDirectory {
        module: &'static str,
        path: SourceName,
        span: Span,
    },

    #[error(transparent)]
    Fs(#[from] FsError),
}

impl HostPathValidationError {
    /// Where the plan wrote the source: the span of its value, an item's
    /// field or an entry of a compose operation's `files`. `None` for a
    /// failure to read the disk, which names no source, and for a source
    /// written in no file, as an entry of a list the run's parameters
    /// give.
    pub fn span(&self) -> Option<Span> {
        let span = match self {
            Self::FileSourceMissing { span, .. }
            | Self::FileSourceNotFile { span, .. }
            | Self::DirectorySourceMissing { span, .. }
            | Self::DirectorySourceNotDirectory { span, .. }
            | Self::ComposeFileMissing { span, .. }
            | Self::ComposeFileNotFile { span, .. }
            | Self::ComposeEnvFileMissing { span, .. }
            | Self::ComposeEnvFileNotFile { span, .. }
            | Self::ComposeWorkingDirMissing { span, .. }
            | Self::ComposeWorkingDirNotDirectory { span, .. } => span,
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
            ResourceParams::PodmanCompose(params) => params
                .sources()
                .map(|sources| sources.host_sources(root))
                .unwrap_or_default(),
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
    /// Plan-attributable variants of [`HostPathValidationError`] carry the
    /// source field's span so callers can surface a diagnostic that points
    /// at the offending `.lusid` line - see AGENTS.md "spans are
    /// load-bearing".
    pub async fn validate_host_paths(&self, root: &Path) -> Result<(), HostPathValidationError> {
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
            })
            | ResourceParams::Directory(DirectoryParams::Linked {
                source,
                source_span,
                ..
            }) => check_source_is_directory(root, source, source_span).await,
            ResourceParams::PodmanCompose(params) => match params.sources() {
                Some(sources) => sources.check(root).await,
                None => Ok(()),
            },
            _ => Ok(()),
        }
    }

    /// Post-validation preparation: read host-side files referenced by params
    /// (today only compose YAML) and bake the resulting hash into the params
    /// for downstream change-time comparison.
    ///
    /// Called by the apply pipeline between [`Self::validate_host_paths`] and
    /// [`Self::resources`]. For non-compose variants this is a pass-through.
    /// The files are read where the project at `root` holds them.
    /// Validation runs first so a `ReadFailed` here is the rare
    /// "file deleted between validate and prepare" race or a permission
    /// error - both worth their own span-attributable diagnostic.
    pub async fn prepare(self, root: &Path) -> Result<Self, ResourcePrepareError> {
        match self {
            ResourceParams::PodmanCompose(p) => {
                Ok(ResourceParams::PodmanCompose(p.prepare(root).await?))
            }
            other => Ok(other),
        }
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

/// How [`HostPathValidationError`] names `@resource/podman-compose`.
pub const COMPOSE_RESOURCE: &str = "@resource/podman-compose";

/// How [`HostPathValidationError`] names `@operation/podman-compose`.
pub const COMPOSE_OPERATION: &str = "@operation/podman-compose";

/// The sources a compose project reads, each with where the plan wrote
/// it, for the resource and the operation alike. `files_spans` is parallel
/// to `files`, and `env_file_span` is there where `env_file` is.
struct ComposeSources<'a> {
    module: &'static str,
    files: &'a [SourceName],
    files_spans: &'a [Span],
    working_dir: &'a SourceName,
    working_dir_span: &'a Span,
    env_file: Option<&'a SourceName>,
    env_file_span: Option<&'a Span>,
}

impl ComposeSources<'_> {
    /// Each source, in the order [`check`](Self::check) checks them.
    fn host_sources(&self, root: &Path) -> Vec<HostSource> {
        self.files
            .iter()
            .map(|file| HostSource::File(file.location(root)))
            .chain([HostSource::Directory(self.working_dir.location(root))])
            .chain(
                self.env_file
                    .map(|env_file| HostSource::File(env_file.location(root))),
            )
            .collect()
    }

    async fn check(&self, root: &Path) -> Result<(), HostPathValidationError> {
        let module = self.module;
        // Each entry of `files` is named by its index, and points at its
        // own place in the list. A parser gives a span for each source it
        // names, so a source with none is a parser's fault.
        for (index, file) in self.files.iter().enumerate() {
            let span = self.files_spans[index].clone();
            let Some(metadata) = resolved_metadata(&file.location(root)).await? else {
                return Err(HostPathValidationError::ComposeFileMissing {
                    module,
                    path: file.clone(),
                    span,
                    index,
                });
            };
            if !metadata.is_file() {
                return Err(HostPathValidationError::ComposeFileNotFile {
                    module,
                    path: file.clone(),
                    span,
                    index,
                });
            }
        }

        let (path, span) = (self.working_dir, self.working_dir_span);
        let Some(metadata) = resolved_metadata(&path.location(root)).await? else {
            return Err(HostPathValidationError::ComposeWorkingDirMissing {
                module,
                path: path.clone(),
                span: span.clone(),
            });
        };
        if !metadata.is_dir() {
            return Err(HostPathValidationError::ComposeWorkingDirNotDirectory {
                module,
                path: path.clone(),
                span: span.clone(),
            });
        }

        if let Some(path) = self.env_file {
            let span = self
                .env_file_span
                .expect("a parsed env_file holds the span it was written at")
                .clone();
            let Some(metadata) = resolved_metadata(&path.location(root)).await? else {
                return Err(HostPathValidationError::ComposeEnvFileMissing {
                    module,
                    path: path.clone(),
                    span,
                });
            };
            if !metadata.is_file() {
                return Err(HostPathValidationError::ComposeEnvFileNotFile {
                    module,
                    path: path.clone(),
                    span,
                });
            }
        }
        Ok(())
    }
}

impl PodmanComposeParams {
    /// The sources a `present` project reads. `None` for an `absent` one,
    /// which reads none.
    fn sources(&self) -> Option<ComposeSources<'_>> {
        match self {
            PodmanComposeParams::Present {
                files,
                files_spans,
                working_dir,
                working_dir_span,
                env_file,
                env_file_span,
                ..
            } => Some(ComposeSources {
                module: COMPOSE_RESOURCE,
                files,
                files_spans,
                working_dir,
                working_dir_span,
                env_file: env_file.as_ref(),
                env_file_span: env_file_span.as_ref(),
            }),
            PodmanComposeParams::Absent { .. } => None,
        }
    }
}

/// The sources of an operation a plan declares in an `on_change`, where it
/// reads any. `None` for an operation that reads none.
fn operation_sources(operation: &Operation) -> Option<ComposeSources<'_>> {
    match operation {
        Operation::PodmanCompose(
            PodmanComposeOperation::Up {
                files,
                working_dir,
                env_file,
                spans,
                ..
            }
            | PodmanComposeOperation::Pull {
                files,
                working_dir,
                env_file,
                spans,
                ..
            },
        ) => Some(ComposeSources {
            module: COMPOSE_OPERATION,
            files,
            files_spans: &spans.files,
            working_dir,
            working_dir_span: &spans.working_dir,
            env_file: env_file.as_ref(),
            env_file_span: spans.env_file.as_ref(),
        }),
        _ => None,
    }
}

/// Each `host-path` source a handler's operation reads, as
/// [`ResourceParams::host_sources`] lists an item's: in the order
/// [`validate_operation_host_paths`] checks them, and where the machine
/// that holds the project at `root` holds each.
///
/// An operation that reads a new source lists it here, beside its check
/// there.
pub fn operation_host_sources(operation: &Operation, root: &Path) -> Vec<HostSource> {
    operation_sources(operation)
        .map(|sources| sources.host_sources(root))
        .unwrap_or_default()
}

/// Validate that each `host-path` source a handler's operation reads is
/// there, and is what its field takes, as
/// [`ResourceParams::validate_host_paths`] does for an item. The error
/// points at the place the plan wrote the source.
pub async fn validate_operation_host_paths(
    operation: &Operation,
    root: &Path,
) -> Result<(), HostPathValidationError> {
    match operation_sources(operation) {
        Some(sources) => sources.check(root).await,
        None => Ok(()),
    }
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

impl ResourceChange {
    /// Lower a change into the concrete operations that execute it, preserving any
    /// intra-change ordering (e.g. `apt update` before `apt install`).
    pub fn operations(self) -> Vec<CausalityTree<Operation>> {
        match self {
            ResourceChange::Apt(change) => Apt::operations(change),
            ResourceChange::AptRepo(change) => AptRepo::operations(change),
            ResourceChange::Aur(change) => Aur::operations(change),
            ResourceChange::File(change) => File::operations(change),
            ResourceChange::Directory(change) => Directory::operations(change),
            ResourceChange::Flatpak(change) => Flatpak::operations(change),
            ResourceChange::FlatpakRemote(change) => FlatpakRemote::operations(change),
            ResourceChange::Pacman(change) => Pacman::operations(change),
            ResourceChange::Podman(change) => Podman::operations(change),
            ResourceChange::PodmanCompose(change) => PodmanCompose::operations(change),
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

    #[tokio::test]
    async fn file_sourced_validates_when_source_is_a_file() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        tokio::fs::write(&source, b"x").await.unwrap();
        file_sourced(source_at(&source))
            .validate_host_paths(root())
            .await
            .expect("file source should validate");
    }

    #[tokio::test]
    async fn file_sourced_errors_when_source_is_missing() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("missing.txt");
        let err = file_sourced(source_at(&source))
            .validate_host_paths(root())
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
            .validate_host_paths(root())
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::FileSourceNotFile { .. }
        ));
    }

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
            .validate_host_paths(root())
            .await
            .expect("symlink to file should validate");
    }

    #[tokio::test]
    async fn directory_sourced_validates_when_source_is_a_directory() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src");
        tokio::fs::create_dir(&source).await.unwrap();
        directory_sourced(source_at(&source))
            .validate_host_paths(root())
            .await
            .expect("directory source should validate");
    }

    #[tokio::test]
    async fn directory_sourced_errors_when_source_is_missing() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("missing");
        let err = directory_sourced(source_at(&source))
            .validate_host_paths(root())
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
            .validate_host_paths(root())
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::DirectorySourceNotDirectory { .. }
        ));
    }

    // --- `state: "linked"` reuses the same file/directory checks ---------

    #[tokio::test]
    async fn file_linked_validates_when_source_is_a_file() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        tokio::fs::write(&source, b"x").await.unwrap();
        file_linked(source_at(&source))
            .validate_host_paths(root())
            .await
            .expect("file source should validate");
    }

    #[tokio::test]
    async fn file_linked_errors_when_source_is_missing() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("missing.txt");
        let err = file_linked(source_at(&source))
            .validate_host_paths(root())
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
            .validate_host_paths(root())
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
            .validate_host_paths(root())
            .await
            .expect("directory source should validate");
    }

    #[tokio::test]
    async fn directory_linked_errors_when_source_is_missing() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("missing");
        let err = directory_linked(source_at(&source))
            .validate_host_paths(root())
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
            .validate_host_paths(root())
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
        absent.validate_host_paths(root()).await.expect("no-op");
    }

    #[tokio::test]
    async fn file_sourced_errors_when_source_is_a_symlink_to_a_directory() {
        let dir = tempdir().unwrap();
        let real_dir = dir.path().join("real-dir");
        tokio::fs::create_dir(&real_dir).await.unwrap();
        let link = dir.path().join("link-to-dir");
        tokio::fs::symlink(&real_dir, &link).await.unwrap();

        let err = file_sourced(source_at(&link))
            .validate_host_paths(root())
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
    #[tokio::test]
    async fn file_sourced_dangling_symlink_reports_missing() {
        let dir = tempdir().unwrap();
        let dangling_target = dir.path().join("never-existed.txt");
        let link = dir.path().join("dangle.txt");
        tokio::fs::symlink(&dangling_target, &link).await.unwrap();

        let err = file_sourced(source_at(&link))
            .validate_host_paths(root())
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::FileSourceMissing { .. }
        ));
    }

    #[tokio::test]
    async fn directory_sourced_dangling_symlink_reports_missing() {
        let dir = tempdir().unwrap();
        let dangling_target = dir.path().join("never-existed");
        let link = dir.path().join("dangle");
        tokio::fs::symlink(&dangling_target, &link).await.unwrap();

        let err = directory_sourced(source_at(&link))
            .validate_host_paths(root())
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::DirectorySourceMissing { .. }
        ));
    }

    // -- compose --------------------------------------------------------

    fn compose_params(
        files: Vec<SourceName>,
        files_spans: Vec<Span>,
        working_dir: SourceName,
        env_file: Option<SourceName>,
        env_file_span: Option<Span>,
    ) -> ResourceParams {
        use crate::resources::podman_compose::PodmanComposeParams;
        ResourceParams::PodmanCompose(PodmanComposeParams::Present {
            project: "app".into(),
            project_span: empty_span(),
            files,
            files_spans,
            working_dir,
            working_dir_span: empty_span(),
            env_file,
            env_file_span,
            config_hash: None,
            sudo: false,
        })
    }

    #[tokio::test]
    async fn compose_validates_existing_files() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("compose.yaml");
        tokio::fs::write(&file, b"services: {}\n").await.unwrap();
        compose_params(
            vec![source_at(&file)],
            vec![empty_span()],
            source_at(dir.path()),
            None,
            None,
        )
        .validate_host_paths(root())
        .await
        .expect("should validate");
    }

    #[tokio::test]
    async fn compose_reports_missing_file_with_index() {
        let dir = tempdir().unwrap();
        let real = dir.path().join("real.yaml");
        tokio::fs::write(&real, b"x").await.unwrap();
        let missing = dir.path().join("missing.yaml");
        let err = compose_params(
            vec![source_at(&real), source_at(&missing)],
            vec![empty_span(), empty_span()],
            source_at(dir.path()),
            None,
            None,
        )
        .validate_host_paths(root())
        .await
        .unwrap_err();
        match err {
            HostPathValidationError::ComposeFileMissing { index, .. } => {
                assert_eq!(index, 1, "should report the second (missing) entry");
            }
            other => panic!("expected ComposeFileMissing, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn compose_reports_directory_as_not_file() {
        let dir = tempdir().unwrap();
        let subdir = dir.path().join("subdir");
        tokio::fs::create_dir(&subdir).await.unwrap();
        let err = compose_params(
            vec![source_at(&subdir)],
            vec![empty_span()],
            source_at(dir.path()),
            None,
            None,
        )
        .validate_host_paths(root())
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::ComposeFileNotFile { .. }
        ));
    }

    #[tokio::test]
    async fn compose_reports_missing_env_file() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("compose.yaml");
        tokio::fs::write(&file, b"x").await.unwrap();
        let missing_env = dir.path().join("missing.env");
        let err = compose_params(
            vec![source_at(&file)],
            vec![empty_span()],
            source_at(dir.path()),
            Some(source_at(&missing_env)),
            Some(empty_span()),
        )
        .validate_host_paths(root())
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::ComposeEnvFileMissing { .. }
        ));
    }

    #[tokio::test]
    async fn compose_reports_working_dir_not_directory() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("compose.yaml");
        tokio::fs::write(&file, b"x").await.unwrap();
        // working_dir points at a regular file, not a directory.
        let err = compose_params(
            vec![source_at(&file)],
            vec![empty_span()],
            source_at(&file),
            None,
            None,
        )
        .validate_host_paths(root())
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            HostPathValidationError::ComposeWorkingDirNotDirectory { .. }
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
        let compose = compose_params(
            vec![
                path("/project/app/compose.yaml"),
                path("/project/extra.yaml"),
            ],
            vec![empty_span(), empty_span()],
            path("/project/app"),
            Some(path("/project/app.env")),
            Some(empty_span()),
        );
        assert_eq!(
            compose.host_sources(root()),
            [
                file("/project/app/compose.yaml"),
                file("/project/extra.yaml"),
                directory("/project/app"),
                file("/project/app.env"),
            ]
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
        let under_the_root = params.validate_host_paths(dir.path()).await;
        under_the_root.expect("the source is there, under the root");
        // Under another root it is not there, and the error names the
        // source as the stream does, with no root in it.
        let elsewhere = dir.path().join("files");
        let err = params.validate_host_paths(&elsewhere).await.unwrap_err();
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
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;
    use crate::resources::file::FileResource;
    use lusid_operation::operations::file::FilePath;
    use rimu::SourceId;

    fn empty_span() -> Span {
        Span::new(SourceId::empty(), 0, 0)
    }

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
