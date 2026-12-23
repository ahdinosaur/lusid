use std::fmt::{self, Display};
use std::path::Path;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_fs::{PathKind, SymlinkTarget};
use lusid_operation::{
    Operation,
    operations::{
        directory::{DirectoryOperation, is_valid_entry_name},
        file::{FileGroup, FileMode, FilePath, FileUser},
    },
};
use lusid_params::{
    DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, SourceName, StructFields,
    parse_list, parse_string,
};
use lusid_system::OsKind;
use rimu::{Span, Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::probe::{self, ProbeError};
use crate::refused::Written;
use crate::{
    AtomKey, ChangeKind, First, Made, Offline, Refused, ResourceChangeTrait, ResourceType, Undo,
    UndoReach, WhyLeft,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DirectoryParams {
    /// Recursive copy of the directory tree at `source` into `path`. Edits
    /// to `source` only propagate on the next apply. The state probe is
    /// intentionally weak (existence-as-directory at `path` ⇒ `Sourced`);
    /// content drift in `source` after first apply is not detected - declare
    /// `state: "absent"` and re-apply to force a refresh.
    /// Note(cc): a content-aware recursive diff is a follow-up; see Salt's
    /// `file.recurse`.
    Sourced {
        source: SourceName,
        /// Span of the `source` value in the plan source. Carried so
        /// host-path validation errors can point at the offending line.
        /// Skipped on the wire: validation runs pre-emit, so the span
        /// is unused downstream.
        #[serde(skip, default)]
        source_span: Span,
        path: FilePath,
        mode: Option<FileMode>,
        user: Option<FileUser>,
        group: Option<FileGroup>,
        /// See [`super::file::FileParams::Sourced::sudo`]. Wraps the
        /// recursive copy in `sudo -A` (and the follow-up chmod/chown).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },

    /// Materialise `path` as a symlink to the directory at `source` (a
    /// host-path on the machine running apply). Mirror of
    /// [`FileParams::Linked`](super::file::FileParams::Linked); same rationale
    /// for refusing `mode`/`user`/`group` here at the parser level, and
    /// same `Note(cc)` about absolute symlink targets - see
    /// [`FileParams::Linked`](super::file::FileParams::Linked) for the
    /// relative-target follow-up.
    Linked {
        source: SourceName,
        /// Span of the `source` value in the plan source. See
        /// [`DirectoryParams::Sourced::source_span`] for rationale.
        #[serde(skip, default)]
        source_span: Span,
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },

    Present {
        path: FilePath,
        mode: Option<FileMode>,
        user: Option<FileUser>,
        group: Option<FileGroup>,
        /// The names of the entries `path` keeps. When set, every other
        /// entry of the directory is removed, whatever it is, so an empty
        /// list empties it. `None` leaves the entries alone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keep_only: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Absent {
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
}

/// Parse one name of `keep_only`, for a machine of `os`. A name that is
/// not a single path component there is refused here, at plan load, so no
/// apply starts with one.
fn parse_entry_name(value: Spanned<Value>, os: OsKind) -> Result<String, Spanned<ParseError>> {
    let span = value.span();
    let name = parse_string(value)?;
    if is_valid_entry_name(os, &name) {
        return Ok(name);
    }
    let reason = match os {
        OsKind::Linux | OsKind::Macos => {
            "an entry name must be a single path component: not empty, not `.` or `..`, and with no `/` or NUL byte"
        }
        OsKind::Windows => {
            "an entry name must be a single path component that Windows takes as written: not empty, not `.` or `..`, with none of `< > : \" / \\ | ? *` and no control character, not ending in a space or a period, and no device's name, as `NUL`"
        }
    };
    Err(Spanned::new(
        ParseError::InvalidValue {
            reason,
            got: QuotedValue::new(Value::String(name)),
        },
        span,
    ))
}

impl DeclaredParams for DirectoryParams {
    const MEANS: &'static str = "A directory at a path on the machine.";

    const SHAPES: &'static [Shape] = {
        const SOURCE: Param = Param::new(
            "source",
            Kind::HostPath,
            "A directory beside the plan file, which must be there when the plan is read.",
        );
        const PATH: Param = Param::new(
            "path",
            Kind::TargetPath,
            "Where the directory is on the machine.",
        );
        const MODE: Param = Param::new("mode", Kind::Number, "The directory's mode, as `0o755`.");
        const USER: Param = Param::new("user", Kind::String, "The user that owns the directory.");
        const GROUP: Param =
            Param::new("group", Kind::String, "The group that owns the directory.");
        const SUDO: Param = Param::new(
            "sudo",
            Kind::Boolean,
            "True to read and write the directory under `sudo -A`. False where it is left out.",
        );
        &[
            Shape::when(
                "state",
                "sourced",
                "The directory holds a copy of the tree at `source`. Once it is there, a change to `source` is not copied.",
                &[SOURCE, PATH],
                &[MODE, USER, GROUP, SUDO],
            ),
            Shape::when(
                "state",
                "linked",
                "The path is a symlink to `source`.",
                &[SOURCE, PATH],
                &[SUDO],
            ),
            Shape::when(
                "state",
                "present",
                "The directory is there.",
                &[PATH],
                &[
                    MODE,
                    USER,
                    GROUP,
                    Param::new(
                        "keep_only",
                        Kind::StringList,
                        "The names of the entries the directory keeps. Every other entry is removed, so an empty list empties it.",
                    ),
                    SUDO,
                ],
            ),
            Shape::when(
                "state",
                "absent",
                "The directory and all it holds are not there.",
                &[PATH],
                &[SUDO],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let state =
            fields.take_discriminator("state", &["sourced", "linked", "present", "absent"])?;
        Ok(match state {
            "sourced" => {
                let (source, source_span) = fields.required_host_path_spanned("source")?.take();
                DirectoryParams::Sourced {
                    source,
                    source_span,
                    path: FilePath::new(fields.required_target_path("path")?),
                    mode: fields.optional_u32("mode")?.map(FileMode::new),
                    user: fields.optional_string("user")?.map(FileUser::new),
                    group: fields.optional_string("group")?.map(FileGroup::new),
                    sudo: fields.optional_bool("sudo")?.unwrap_or(false),
                }
            }
            "linked" => {
                let (source, source_span) = fields.required_host_path_spanned("source")?.take();
                DirectoryParams::Linked {
                    source,
                    source_span,
                    path: FilePath::new(fields.required_target_path("path")?),
                    sudo: fields.optional_bool("sudo")?.unwrap_or(false),
                }
            }
            "present" => DirectoryParams::Present {
                path: FilePath::new(fields.required_target_path("path")?),
                mode: fields.optional_u32("mode")?.map(FileMode::new),
                user: fields.optional_string("user")?.map(FileUser::new),
                group: fields.optional_string("group")?.map(FileGroup::new),
                keep_only: {
                    let os = fields.os();
                    fields.optional("keep_only", |value| {
                        parse_list(value, |name| parse_entry_name(name, os))
                    })?
                },
                sudo: fields.optional_bool("sudo")?.unwrap_or(false),
            },
            "absent" => DirectoryParams::Absent {
                path: FilePath::new(fields.required_target_path("path")?),
                sudo: fields.optional_bool("sudo")?.unwrap_or(false),
            },
            _ => unreachable!(),
        })
    }
}

impl DirectoryParams {
    /// What the item writes that a system may not take.
    fn written(&self) -> Written {
        match self {
            DirectoryParams::Sourced {
                mode, user, group, ..
            }
            | DirectoryParams::Present {
                mode, user, group, ..
            } => Written {
                linked: false,
                mode: mode.is_some(),
                user: user.is_some(),
                group: group.is_some(),
            },
            DirectoryParams::Linked { .. } => Written {
                linked: true,
                ..Written::default()
            },
            DirectoryParams::Absent { .. } => Written::default(),
        }
    }
}

impl Display for DirectoryParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DirectoryParams::Sourced { source, path, .. } => {
                write!(f, "Directory::Sourced(source = {source}, path = {path})")
            }
            DirectoryParams::Linked { source, path, .. } => {
                write!(f, "Directory::Linked(source = {source}, path = {path})")
            }
            DirectoryParams::Present {
                path,
                keep_only: Some(entries),
                ..
            } => write!(
                f,
                "Directory::Present(path = {path}, keep_only = [{}])",
                entries.join(", ")
            ),
            DirectoryParams::Present { path, .. } => write!(f, "Directory::Present(path = {path})"),
            DirectoryParams::Absent { path, .. } => write!(f, "Directory::Absent(path = {path})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DirectoryResource {
    Sourced {
        source: SourceName,
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Linked {
        source: SourceName,
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Present {
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Absent {
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// The undo of a directory lusid made ([`Directory::undo`]): nothing
    /// at the path, where what is there is a directory that holds
    /// nothing. No item of a plan makes this atom.
    ///
    /// `beside` is how many things the same run removes that are entries
    /// of the directory ([`DirectoryResource::removed_with`]). It bounds
    /// the probe, which lists no more than one entry past that many: one
    /// more than the run takes is enough to say that the directory will
    /// not be empty.
    Unmade {
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
        #[serde(default)]
        beside: usize,
    },
    /// `path` holds no entry beyond `entries`. An entry the list names and
    /// the directory lacks is not this atom's to make.
    KeepOnly {
        path: FilePath,
        entries: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Mode {
        path: FilePath,
        mode: FileMode,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    User {
        path: FilePath,
        user: FileUser,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Group {
        path: FilePath,
        group: FileGroup,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
}

impl DirectoryResource {
    /// Whether the atom's probe and its change shell out under `sudo`: its
    /// item's `sudo: true`.
    pub fn sudo(&self) -> bool {
        match self {
            DirectoryResource::Sourced { sudo, .. }
            | DirectoryResource::Linked { sudo, .. }
            | DirectoryResource::Present { sudo, .. }
            | DirectoryResource::Absent { sudo, .. }
            | DirectoryResource::Unmade { sudo, .. }
            | DirectoryResource::KeepOnly { sudo, .. }
            | DirectoryResource::Mode { sudo, .. }
            | DirectoryResource::User { sudo, .. }
            | DirectoryResource::Group { sudo, .. } => *sudo,
        }
    }

    /// For the undo of a directory: where the thing of `key` lies under
    /// the directory, read from the key alone. `None` for every other
    /// atom, for a key of a thing that is not under it, and for a key
    /// that names no path: a file and a directory are the things whose
    /// key is their path.
    pub fn holds<'key>(&self, key: &'key AtomKey) -> Option<Under<'key>> {
        let DirectoryResource::Unmade { path, .. } = self else {
            return None;
        };
        let names_a_path = [super::file::File::ID, Directory::ID].contains(&key.resource_type());
        if !names_a_path || key.aspect().is_some() {
            return None;
        }
        let directory = path.to_string();
        let (entry, is_entry) =
            lusid_system::entry_under(spelled_for(&directory), &directory, key.name())?;
        Some(Under { entry, is_entry })
    }

    /// For the undo of a directory: the same undo, told that the run
    /// removes `beside` things that are entries of the directory. Any
    /// other atom is returned as it is.
    pub fn removed_with(self, beside: usize) -> Self {
        match self {
            DirectoryResource::Unmade { path, sudo, .. } => {
                DirectoryResource::Unmade { path, sudo, beside }
            }
            other => other,
        }
    }

    /// For the undo of a directory, whose probe was `state`: the state
    /// with each entry counted out that the same run takes, the things
    /// of `taken`. A directory that holds nothing else reads as empty,
    /// since it is by the time its own removal runs: a thing under a
    /// directory is removed before it. Any other atom's state, and any
    /// other state, is returned as it is.
    pub fn counted_out(&self, state: DirectoryState, taken: &[AtomKey]) -> DirectoryState {
        let mut entries = match (self, state) {
            (DirectoryResource::Unmade { .. }, DirectoryState::Holds(entries)) => entries,
            (_, state) => return state,
        };
        let is_taken = |entry: &String| {
            let holds = |key| self.holds(key).filter(|under| under.is_entry);
            taken
                .iter()
                .any(|key| holds(key).is_some_and(|under| under.entry == entry))
        };
        entries.retain(|entry| !is_taken(entry));
        match entries.is_empty() {
            true => DirectoryState::Empty,
            false => DirectoryState::Holds(entries),
        }
    }

    /// For the undo of a directory, whose probe was `state`: why the
    /// directory is left, where something is at the path that a removal
    /// does not take. `None` for every other atom and state.
    pub fn left(&self, state: &DirectoryState) -> Option<WhyLeft> {
        match (self, state) {
            (DirectoryResource::Unmade { .. }, DirectoryState::Holds(_)) => Some(WhyLeft::NotEmpty),
            (DirectoryResource::Unmade { .. }, DirectoryState::NotADirectory) => {
                Some(WhyLeft::NotADirectory)
            }
            _ => None,
        }
    }
}

/// The system whose rule the path of a file's or a directory's key is
/// spelled by, read from its text: Windows for one from a drive's root,
/// and else the rule Linux and macOS share. A key holds its path as the
/// plan's parser held it to its system's one spelling, and no path passes
/// both rules, so the text says which separator joins its parts. A set's
/// entry names no system.
fn spelled_for(path: &str) -> OsKind {
    match lusid_system::is_absolute(OsKind::Windows, path) {
        true => OsKind::Windows,
        false => OsKind::Linux,
    }
}

/// The entries of `found`, a directory's as its machine of `os` lists
/// them, that a `keep_only` of `kept` removes: each that `kept` does not
/// name. A name is compared as that system reads one, so on Windows an
/// entry `Notes` is the `notes` a plan names, and stays. A named entry
/// is never removed.
fn entries_not_kept(os: OsKind, found: Vec<String>, kept: &[String]) -> Vec<String> {
    let is_kept = |name: &String| {
        kept.iter()
            .any(|kept| lusid_system::is_same_name(os, kept, name))
    };
    found.into_iter().filter(|name| !is_kept(name)).collect()
}

/// Where a thing lies under a directory lusid made
/// ([`DirectoryResource::holds`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Under<'key> {
    /// The name of the directory's own entry that the thing is, or lies
    /// under.
    pub entry: &'key str,
    /// Whether the thing is that entry itself, and not deeper.
    pub is_entry: bool,
}

impl Display for DirectoryResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DirectoryResource::Sourced { source, path, .. } => {
                write!(f, "DirectorySourced({source} -> {path})")
            }
            DirectoryResource::Linked { source, path, .. } => {
                write!(f, "DirectoryLinked({source} -> {path})")
            }
            DirectoryResource::Present { path, .. } => write!(f, "DirectoryPresent({path})"),
            DirectoryResource::Absent { path, .. } => write!(f, "DirectoryAbsent({path})"),
            DirectoryResource::Unmade { path, .. } => write!(f, "DirectoryUnmade({path})"),
            DirectoryResource::KeepOnly { path, entries, .. } => {
                write!(f, "DirectoryKeepOnly({path}, [{}])", entries.join(", "))
            }
            DirectoryResource::Mode { path, mode, .. } => {
                write!(f, "DirectoryMode({path}, mode = {mode})")
            }
            DirectoryResource::User { path, user, .. } => {
                write!(f, "DirectoryUser({path}, user = {user})")
            }
            DirectoryResource::Group { path, group, .. } => {
                write!(f, "DirectoryGroup({path}, group = {group})")
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DirectoryState {
    Sourced,
    NotSourced,
    Linked,
    /// The path is not the wanted link. `nothing_there` says whether the
    /// path held nothing: a link at the path, to anywhere or to nowhere,
    /// is something there.
    NotLinked {
        nothing_there: bool,
    },
    Present,
    Absent,
    /// For an undo: the path is a directory that holds nothing, or
    /// nothing but what the same run takes
    /// ([`DirectoryResource::counted_out`]).
    Empty,
    /// For an undo: the path is a directory that holds these entries,
    /// sorted. The probe lists no more than its bound, so a directory
    /// may hold more.
    Holds(Vec<String>),
    /// For an undo: something is at the path that is no directory, as a
    /// link is, wherever it leads.
    NotADirectory,
    /// The directory holds no entry beyond the kept names.
    OnlyKept,
    /// The directory holds these entries beyond the kept names, sorted.
    Extra(Vec<String>),
    ModeCorrect,
    ModeIncorrect,
    UserCorrect,
    UserIncorrect,
    GroupCorrect,
    GroupIncorrect,
}

impl Display for DirectoryState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use DirectoryState::*;
        let text = match self {
            Extra(entries) => return write!(f, "Extra([{}])", entries.join(", ")),
            Holds(entries) => return write!(f, "Holds([{}])", entries.join(", ")),
            Empty => "Empty",
            NotADirectory => "NotADirectory",
            OnlyKept => "OnlyKept",
            Sourced => "Sourced",
            NotSourced => "NotSourced",
            Linked => "Linked",
            NotLinked {
                nothing_there: true,
            } => "NotLinked(absent)",
            NotLinked {
                nothing_there: false,
            } => "NotLinked",
            Present => "Present",
            Absent => "Absent",
            ModeCorrect => "ModeCorrect",
            ModeIncorrect => "ModeIncorrect",
            UserCorrect => "UserCorrect",
            UserIncorrect => "UserIncorrect",
            GroupCorrect => "GroupCorrect",
            GroupIncorrect => "GroupIncorrect",
        };
        write!(f, "{text}")
    }
}

#[derive(Error, Debug)]
pub enum DirectoryStateError {
    #[error(transparent)]
    Probe(#[from] ProbeError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DirectoryChange {
    Create {
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Materialise `path` as a symlink to `source` - emitted for
    /// `state: "linked"`.
    CreateSymlink {
        source: SourceName,
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Recursively copy `source` to `path` - emitted for `state: "sourced"`.
    CopyTree {
        source: SourceName,
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Remove {
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Remove the directory at `path` itself, which holds nothing by the
    /// time the change is made, and nothing under it - emitted for the
    /// undo of a directory lusid made.
    RemoveEmpty {
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Remove the entries of `path` that `keep_only` does not name. One
    /// change per directory, naming every entry it removes.
    RemoveEntries {
        path: FilePath,
        entries: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    ChangeMode {
        path: FilePath,
        mode: FileMode,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    ChangeOwner {
        path: FilePath,
        user: Option<FileUser>,
        group: Option<FileGroup>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
}

impl Display for DirectoryChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DirectoryChange::Create { path, .. } => {
                write!(f, "Directory::Create(path = {path})")
            }
            DirectoryChange::CreateSymlink { source, path, .. } => {
                write!(
                    f,
                    "Directory::CreateSymlink(source = {source}, path = {path})"
                )
            }
            DirectoryChange::CopyTree { source, path, .. } => {
                write!(f, "Directory::CopyTree(source = {source}, path = {path})")
            }
            DirectoryChange::Remove { path, .. } => {
                write!(f, "Directory::Remove(path = {path})")
            }
            DirectoryChange::RemoveEmpty { path, .. } => {
                write!(f, "Directory::RemoveEmpty(path = {path})")
            }
            DirectoryChange::RemoveEntries { path, entries, .. } => {
                write!(
                    f,
                    "Directory::RemoveEntries(path = {path}, entries = [{}])",
                    entries.join(", ")
                )
            }
            DirectoryChange::ChangeMode { path, mode, .. } => {
                write!(f, "Directory::ChangeMode(path = {path}, mode = {mode})")
            }
            DirectoryChange::ChangeOwner {
                path, user, group, ..
            } => {
                write!(
                    f,
                    "Directory::ChangeOwner(path = {path}, user = {user:?}, group = {group:?})"
                )
            }
        }
    }
}

impl ResourceChangeTrait for DirectoryChange {
    fn kind(&self) -> ChangeKind {
        match self {
            DirectoryChange::Create { .. }
            | DirectoryChange::CreateSymlink { .. }
            | DirectoryChange::CopyTree { .. } => ChangeKind::Added,
            DirectoryChange::Remove { .. }
            | DirectoryChange::RemoveEmpty { .. }
            | DirectoryChange::RemoveEntries { .. } => ChangeKind::Removed,
            DirectoryChange::ChangeMode { .. } | DirectoryChange::ChangeOwner { .. } => {
                ChangeKind::Modified
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Directory;

#[async_trait]
impl ResourceType for Directory {
    const ID: &'static str = "directory";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux, OsKind::Macos, OsKind::Windows];

    /// A plan for Windows writes no link, no `mode`, no `user` and no
    /// `group`: the directory takes what its folder gives.
    fn refused_on(params: &Self::Params, os: OsKind) -> Option<Refused> {
        match os {
            OsKind::Linux | OsKind::Macos => None,
            OsKind::Windows => params.written().refused_on_windows(Self::ID),
        }
    }

    type Params = DirectoryParams;
    type Resource = DirectoryResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        // Mode/User/Group sub-atoms are common to `Sourced` and `Present`
        // (Linked rejects them at parse time, so it never reaches here).
        // `sudo` propagates into every sub-atom so chmod/chown on a
        // root-owned path doesn't EACCES after the parent's successful
        // sudo'd write.
        fn permission_atoms(
            path: &FilePath,
            mode: Option<FileMode>,
            user: Option<FileUser>,
            group: Option<FileGroup>,
            sudo: bool,
        ) -> Vec<CausalityTree<DirectoryResource>> {
            let mut nodes = Vec::new();
            if let Some(mode) = mode {
                nodes.push(CausalityTree::leaf(
                    CausalityMeta::requires(vec!["directory".into()]),
                    DirectoryResource::Mode {
                        path: path.clone(),
                        mode,
                        sudo,
                    },
                ));
            }
            if let Some(user) = user {
                nodes.push(CausalityTree::leaf(
                    CausalityMeta::requires(vec!["directory".into()]),
                    DirectoryResource::User {
                        path: path.clone(),
                        user,
                        sudo,
                    },
                ));
            }
            if let Some(group) = group {
                nodes.push(CausalityTree::leaf(
                    CausalityMeta::requires(vec!["directory".into()]),
                    DirectoryResource::Group {
                        path: path.clone(),
                        group,
                        sudo,
                    },
                ));
            }
            nodes
        }

        match params {
            DirectoryParams::Sourced {
                source,
                source_span: _,
                path,
                mode,
                user,
                group,
                sudo,
            } => {
                let mut nodes = vec![CausalityTree::leaf(
                    CausalityMeta::id("directory".into()),
                    DirectoryResource::Sourced {
                        source,
                        path: path.clone(),
                        sudo,
                    },
                )];
                nodes.extend(permission_atoms(&path, mode, user, group, sudo));
                nodes
            }

            DirectoryParams::Linked {
                source,
                source_span: _,
                path,
                sudo,
            } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                DirectoryResource::Linked { source, path, sudo },
            )],

            DirectoryParams::Present {
                path,
                mode,
                user,
                group,
                keep_only,
                sudo,
            } => {
                let mut nodes = vec![CausalityTree::leaf(
                    CausalityMeta::id("directory".into()),
                    DirectoryResource::Present {
                        path: path.clone(),
                        sudo,
                    },
                )];
                if let Some(entries) = keep_only {
                    nodes.push(CausalityTree::leaf(
                        CausalityMeta::requires(vec!["directory".into()]),
                        DirectoryResource::KeepOnly {
                            path: path.clone(),
                            entries,
                            sudo,
                        },
                    ));
                }
                nodes.extend(permission_atoms(&path, mode, user, group, sudo));
                nodes
            }

            DirectoryParams::Absent { path, sudo } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                DirectoryResource::Absent { path, sudo },
            )],
        }
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    /// A directory is made from the plan and the machine alone.
    fn fetch(_resource: &Self::Resource) -> crate::Fetch {
        crate::Fetch::Nothing
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: nothing at the path, which is all `NotSourced`
        // says, and which `NotLinked` says for a link. The kept entries, a
        // mode, a user and a group are aspects of a directory, and are
        // never made.
        let nothing_there = matches!(
            state,
            DirectoryState::NotSourced
                | DirectoryState::Absent
                | DirectoryState::NotLinked {
                    nothing_there: true
                }
        );
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A directory lusid made is removed only where it is empty: its undo
    /// is the atom that wants nothing at the path where what is there is
    /// a directory that holds nothing, reached as the item reached it.
    /// The kept entries, a mode, a user and a group are never made, and
    /// have none.
    ///
    /// A removal never deletes data lusid did not write. So a directory
    /// that holds anything the same run does not remove is left
    /// ([`WhyLeft::NotEmpty`]), the files of a `sourced` directory among
    /// what it holds, and so is anything at the path that is no
    /// directory ([`WhyLeft::NotADirectory`]): the entry does not say
    /// whether its item was `linked`, so a link there is not known to be
    /// lusid's.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        if made.key.aspect().is_some() || !made.first.made() {
            return Undo::Wait;
        }
        Undo::Remove(DirectoryResource::Unmade {
            path: FilePath::new(made.key.name()),
            sudo: made.sudo,
            beside: 0,
        })
    }

    /// The removal is an `rmdir` of the one directory the key names, which
    /// holds nothing by then.
    fn undo_reach() -> UndoReach {
        UndoReach::PathAlone
    }

    fn left(resource: &Self::Resource, state: &Self::State) -> Option<WhyLeft> {
        resource.left(state)
    }

    /// The directory itself, however it is asked to be, has no aspect.
    /// `sudo` is how the directory is reached, and no part of what it is.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        use DirectoryResource::*;
        let at = |path: &FilePath| AtomKey::new(Self::ID, path.to_string());
        match resource {
            Sourced { path, .. }
            | Linked { path, .. }
            | Present { path, .. }
            | Absent { path, .. }
            | Unmade { path, .. } => at(path),
            KeepOnly { path, .. } => at(path).with_aspect("keep-only"),
            Mode { path, .. } => at(path).with_aspect("mode"),
            User { path, .. } => at(path).with_aspect("user"),
            Group { path, .. } => at(path).with_aspect("group"),
        }
    }

    type State = DirectoryState;
    type StateError = DirectoryStateError;

    /// The probe reads the file system itself, and starts a program only
    /// under `sudo: true`: `sudo`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, DirectoryStateError::Probe(error) if error.program_not_found())
    }

    async fn state(
        ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        // `sudo` is propagated into every probe so target paths under
        // restricted parents (e.g. `/root/`, `/etc/sudoers.d/`) can
        // still be observed. The directory `Sourced` probe is still
        // intentionally weak (existence-as-directory ⇒ `Sourced`); see
        // the variant docstring.
        let state = match resource {
            DirectoryResource::Sourced { path, sudo, .. } => {
                if probe::path_exists(path.as_path(), *sudo).await? {
                    DirectoryState::Sourced
                } else {
                    DirectoryState::NotSourced
                }
            }

            DirectoryResource::Linked { source, path, sudo } => {
                probe_linked_state(&source.location(ctx.root()), path, *sudo).await?
            }

            DirectoryResource::Present { path, sudo }
            | DirectoryResource::Absent { path, sudo } => {
                if probe::path_exists(path.as_path(), *sudo).await? {
                    DirectoryState::Present
                } else {
                    DirectoryState::Absent
                }
            }

            // The path itself is read, and no link is followed: a link
            // at the path is something there that is no directory,
            // wherever it leads. Of a directory no more is listed than
            // one entry past what the run takes from it.
            DirectoryResource::Unmade { path, sudo, beside } => {
                let at = path.as_path();
                match probe::probe_symlink(at, *sudo).await? {
                    SymlinkTarget::Missing => DirectoryState::Absent,
                    SymlinkTarget::Symlink(_) => DirectoryState::NotADirectory,
                    SymlinkTarget::NotASymlink => {
                        if probe::kind_of(at, *sudo).await? != PathKind::Directory {
                            DirectoryState::NotADirectory
                        } else {
                            let most = beside.saturating_add(1);
                            let entries = probe::list_dir_start(at, most, *sudo).await?;
                            match entries.is_empty() {
                                true => DirectoryState::Empty,
                                false => DirectoryState::Holds(entries),
                            }
                        }
                    }
                }
            }

            DirectoryResource::KeepOnly {
                path,
                entries,
                sudo,
            } => {
                // A missing directory holds no entry to remove.
                if !probe::path_exists(path.as_path(), *sudo).await? {
                    DirectoryState::OnlyKept
                } else {
                    let found = probe::list_dir(path.as_path(), *sudo).await?;
                    let extra = entries_not_kept(OsKind::BUILT_FOR, found, entries);
                    if extra.is_empty() {
                        DirectoryState::OnlyKept
                    } else {
                        DirectoryState::Extra(extra)
                    }
                }
            }

            DirectoryResource::Mode { path, mode, sudo } => {
                if !probe::path_exists(path.as_path(), *sudo).await? {
                    DirectoryState::ModeIncorrect
                } else {
                    let actual_mode = probe::get_mode(path.as_path(), *sudo).await?;
                    let actual_mode = actual_mode & 0o7777;
                    if actual_mode == mode.as_u32() {
                        DirectoryState::ModeCorrect
                    } else {
                        DirectoryState::ModeIncorrect
                    }
                }
            }

            DirectoryResource::User { path, user, sudo } => {
                if !probe::path_exists(path.as_path(), *sudo).await? {
                    DirectoryState::UserIncorrect
                } else {
                    let actual_user = probe::get_owner_user(path.as_path(), *sudo).await?;
                    if actual_user.as_deref() == Some(user.as_str()) {
                        DirectoryState::UserCorrect
                    } else {
                        DirectoryState::UserIncorrect
                    }
                }
            }

            DirectoryResource::Group { path, group, sudo } => {
                if !probe::path_exists(path.as_path(), *sudo).await? {
                    DirectoryState::GroupIncorrect
                } else {
                    let actual_group = probe::get_owner_group(path.as_path(), *sudo).await?;
                    if actual_group.as_deref() == Some(group.as_str()) {
                        DirectoryState::GroupCorrect
                    } else {
                        DirectoryState::GroupIncorrect
                    }
                }
            }
        };

        Ok(state)
    }

    type Change = DirectoryChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (DirectoryResource::Sourced { source, path, sudo }, DirectoryState::NotSourced) => {
                Some(DirectoryChange::CopyTree {
                    source: source.clone(),
                    path: path.clone(),
                    sudo: *sudo,
                })
            }

            (DirectoryResource::Sourced { .. }, DirectoryState::Sourced) => None,

            (
                DirectoryResource::Linked { source, path, sudo },
                DirectoryState::NotLinked { .. },
            ) => Some(DirectoryChange::CreateSymlink {
                source: source.clone(),
                path: path.clone(),
                sudo: *sudo,
            }),

            (DirectoryResource::Linked { .. }, DirectoryState::Linked) => None,

            (DirectoryResource::Present { path, sudo }, DirectoryState::Absent) => {
                Some(DirectoryChange::Create {
                    path: path.clone(),
                    sudo: *sudo,
                })
            }

            (DirectoryResource::Present { .. }, DirectoryState::Present) => None,

            (DirectoryResource::Absent { path, sudo }, DirectoryState::Present) => {
                Some(DirectoryChange::Remove {
                    path: path.clone(),
                    sudo: *sudo,
                })
            }

            (DirectoryResource::Absent { .. }, DirectoryState::Absent) => None,

            (DirectoryResource::Unmade { path, sudo, .. }, DirectoryState::Empty) => {
                Some(DirectoryChange::RemoveEmpty {
                    path: path.clone(),
                    sudo: *sudo,
                })
            }

            (
                DirectoryResource::Unmade { .. },
                DirectoryState::Absent | DirectoryState::Holds(_) | DirectoryState::NotADirectory,
            ) => None,

            (DirectoryResource::KeepOnly { path, sudo, .. }, DirectoryState::Extra(extra)) => {
                Some(DirectoryChange::RemoveEntries {
                    path: path.clone(),
                    entries: extra.clone(),
                    sudo: *sudo,
                })
            }

            (DirectoryResource::KeepOnly { .. }, DirectoryState::OnlyKept) => None,

            (DirectoryResource::Mode { path, mode, sudo }, DirectoryState::ModeIncorrect) => {
                Some(DirectoryChange::ChangeMode {
                    path: path.clone(),
                    mode: *mode,
                    sudo: *sudo,
                })
            }

            (DirectoryResource::Mode { .. }, DirectoryState::ModeCorrect) => None,

            (DirectoryResource::User { path, user, sudo }, DirectoryState::UserIncorrect) => {
                Some(DirectoryChange::ChangeOwner {
                    path: path.clone(),
                    user: Some(user.clone()),
                    group: None,
                    sudo: *sudo,
                })
            }

            (DirectoryResource::User { .. }, DirectoryState::UserCorrect) => None,

            (DirectoryResource::Group { path, group, sudo }, DirectoryState::GroupIncorrect) => {
                Some(DirectoryChange::ChangeOwner {
                    path: path.clone(),
                    user: None,
                    group: Some(group.clone()),
                    sudo: *sudo,
                })
            }

            (DirectoryResource::Group { .. }, DirectoryState::GroupCorrect) => None,

            _ => {
                // TODO (mw): Return an error. Which means changing the trait's change method.
                // Or, alternatively, we have separate resources for each case, so there's no
                // possible mismatch.
                panic!("Unexpected case in change method for Directory resource.")
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let op = match change {
            DirectoryChange::Create { path, sudo } => {
                Operation::Directory(DirectoryOperation::Create { path, sudo })
            }
            DirectoryChange::CreateSymlink { source, path, sudo } => {
                Operation::Directory(DirectoryOperation::CreateSymlink { source, path, sudo })
            }
            DirectoryChange::CopyTree { source, path, sudo } => {
                Operation::Directory(DirectoryOperation::CopyTree { source, path, sudo })
            }
            DirectoryChange::Remove { path, sudo } => {
                Operation::Directory(DirectoryOperation::Remove { path, sudo })
            }
            DirectoryChange::RemoveEmpty { path, sudo } => {
                Operation::Directory(DirectoryOperation::RemoveEmpty { path, sudo })
            }
            DirectoryChange::RemoveEntries {
                path,
                entries,
                sudo,
            } => Operation::Directory(DirectoryOperation::RemoveEntries {
                path,
                entries,
                sudo,
            }),
            DirectoryChange::ChangeMode { path, mode, sudo } => {
                Operation::Directory(DirectoryOperation::ChangeMode { path, mode, sudo })
            }
            DirectoryChange::ChangeOwner {
                path,
                user,
                group,
                sudo,
            } => Operation::Directory(DirectoryOperation::ChangeOwner {
                path,
                user,
                group,
                sudo,
            }),
        };

        vec![CausalityTree::leaf(CausalityMeta::default(), op)]
    }
}

/// Probe `path` for whether it's a symlink with `source` as its lexical
/// target. Mirror of [`super::file::probe_linked_state`] - see the
/// non-canonicalisation rationale there.
async fn probe_linked_state(
    source: &Path,
    path: &FilePath,
    sudo: bool,
) -> Result<DirectoryState, DirectoryStateError> {
    Ok(match probe::probe_symlink(path.as_path(), sudo).await? {
        SymlinkTarget::Symlink(target) if target == source => DirectoryState::Linked,
        SymlinkTarget::Symlink(_) | SymlinkTarget::NotASymlink => DirectoryState::NotLinked {
            nothing_there: false,
        },
        SymlinkTarget::Missing => DirectoryState::NotLinked {
            nothing_there: true,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn file_path(p: &std::path::Path) -> FilePath {
        FilePath::new(p.to_string_lossy().into_owned())
    }

    // --- Sourced state probe (existence-as-directory) -------------------

    #[tokio::test]
    async fn sourced_existing_dir_reports_sourced_weakly() {
        // Pinning the deliberate weakness: a directory at `path` is taken
        // to mean "already sourced" regardless of content drift in `source`.
        let dir = tempdir().unwrap();
        let source = dir.path().join("src");
        tokio::fs::create_dir(&source).await.unwrap();
        let target = dir.path().join("dest");
        tokio::fs::create_dir(&target).await.unwrap();
        tokio::fs::write(source.join("only-in-source.txt"), b"x")
            .await
            .unwrap();

        let resource = DirectoryResource::Sourced {
            source: SourceName::within(dir.path(), &source),
            path: file_path(&target),
            sudo: false,
        };
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();
        let state = Directory::state(&mut ctx, &resource).await.unwrap();
        assert!(matches!(state, DirectoryState::Sourced));
    }

    #[tokio::test]
    async fn sourced_missing_path_reports_not_sourced() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src");
        tokio::fs::create_dir(&source).await.unwrap();
        let target = dir.path().join("dest");

        let resource = DirectoryResource::Sourced {
            source: SourceName::within(dir.path(), &source),
            path: file_path(&target),
            sudo: false,
        };
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();
        let state = Directory::state(&mut ctx, &resource).await.unwrap();
        assert!(matches!(state, DirectoryState::NotSourced));
    }

    // --- Linked state probe (lexical symlink target) --------------------

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn linked_correct_dir_symlink_reports_linked() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src");
        tokio::fs::create_dir(&source).await.unwrap();
        let target = dir.path().join("link");
        tokio::fs::symlink(&source, &target).await.unwrap();

        let state = probe_linked_state(&source, &file_path(&target), false)
            .await
            .unwrap();
        assert!(matches!(state, DirectoryState::Linked));
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn linked_wrong_symlink_target_reports_not_linked() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src");
        let other = dir.path().join("other");
        tokio::fs::create_dir(&source).await.unwrap();
        tokio::fs::create_dir(&other).await.unwrap();
        let target = dir.path().join("link");
        tokio::fs::symlink(&other, &target).await.unwrap();

        let state = probe_linked_state(&source, &file_path(&target), false)
            .await
            .unwrap();
        assert!(matches!(
            state,
            DirectoryState::NotLinked {
                nothing_there: false
            }
        ));
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_probe_of_a_linked_directory_tells_a_missing_path_from_one_that_holds_something() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src");
        tokio::fs::create_dir(&source).await.unwrap();
        let nothing_there = |state: DirectoryState| match state {
            DirectoryState::NotLinked { nothing_there } => nothing_there,
            other => panic!("expected NotLinked, got {other:?}"),
        };

        let missing = dir.path().join("missing");
        let state = probe_linked_state(&source, &file_path(&missing), false)
            .await
            .unwrap();
        assert!(nothing_there(state), "a missing path");

        let directory = dir.path().join("dest");
        tokio::fs::create_dir(&directory).await.unwrap();
        let state = probe_linked_state(&source, &file_path(&directory), false)
            .await
            .unwrap();
        assert!(!nothing_there(state), "a directory");

        let file = dir.path().join("regular.txt");
        tokio::fs::write(&file, b"x").await.unwrap();
        let state = probe_linked_state(&source, &file_path(&file), false)
            .await
            .unwrap();
        assert!(!nothing_there(state), "a file");

        // A link whose target is missing is a link at the path: the
        // probe reads the link itself and follows none.
        let leads_nowhere = dir.path().join("leads-nowhere");
        tokio::fs::symlink(dir.path().join("gone"), &leads_nowhere)
            .await
            .unwrap();
        let state = probe_linked_state(&source, &file_path(&leads_nowhere), false)
            .await
            .unwrap();
        assert!(!nothing_there(state), "a link whose target is missing");

        // The wanted link, though its own target is missing, is linked.
        let gone_source = dir.path().join("gone-source");
        let wanted = dir.path().join("wanted");
        tokio::fs::symlink(&gone_source, &wanted).await.unwrap();
        let state = probe_linked_state(&gone_source, &file_path(&wanted), false)
            .await
            .unwrap();
        assert!(matches!(state, DirectoryState::Linked));
    }

    // --- Entries held to a list (`keep_only`) ----------------------------

    fn keep_only(path: &std::path::Path, entries: &[&str]) -> DirectoryResource {
        DirectoryResource::KeepOnly {
            path: file_path(path),
            entries: entries.iter().map(|name| name.to_string()).collect(),
            sudo: false,
        }
    }

    /// One pass of what an apply does with the atom: probe, change,
    /// operation. Returns whether anything changed.
    async fn apply_once(ctx: &mut lusid_ctx::Context, resource: &DirectoryResource) -> bool {
        let state = Directory::state(ctx, resource).await.unwrap();
        let Some(change) = Directory::change(resource, &state) else {
            return false;
        };
        assert!(matches!(change.kind(), ChangeKind::Removed));
        for tree in Directory::operations(change) {
            let CausalityTree::Leaf { node, .. } = tree else {
                panic!("expected leaf");
            };
            let (output, _stdout, _stderr) = node.apply(ctx).await.unwrap();
            output.await.unwrap();
        }
        true
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn keep_only_removes_each_unnamed_entry_and_a_second_apply_changes_nothing() {
        let dir = tempdir().unwrap();
        let outside = dir.path().join("outside");
        tokio::fs::create_dir(&outside).await.unwrap();
        tokio::fs::write(outside.join("kept-by-being-elsewhere"), b"x")
            .await
            .unwrap();
        let held = dir.path().join("held");
        tokio::fs::create_dir(&held).await.unwrap();
        tokio::fs::write(held.join("ada"), b"ada's key")
            .await
            .unwrap();
        tokio::fs::write(held.join("grace"), b"x").await.unwrap();
        tokio::fs::write(held.join(".hidden"), b"x").await.unwrap();
        tokio::fs::create_dir(held.join("tree")).await.unwrap();
        tokio::fs::write(held.join("tree/inner"), b"x")
            .await
            .unwrap();
        tokio::fs::symlink(&outside, held.join("link"))
            .await
            .unwrap();

        // `absent-name` is kept and not there: the atom makes no entry.
        let resource = keep_only(&held, &["ada", "absent-name"]);
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();

        let state = Directory::state(&mut ctx, &resource).await.unwrap();
        match &state {
            DirectoryState::Extra(extra) => {
                assert_eq!(extra, &[".hidden", "grace", "link", "tree"])
            }
            other => panic!("expected Extra, got {other:?}"),
        }

        assert!(apply_once(&mut ctx, &resource).await);

        let left = probe::list_dir(&held, false).await.unwrap();
        assert_eq!(left, ["ada"]);
        assert_eq!(
            tokio::fs::read(held.join("ada")).await.unwrap(),
            b"ada's key"
        );
        // The symlink went, and what it pointed at stayed.
        assert!(outside.join("kept-by-being-elsewhere").exists());

        assert!(!apply_once(&mut ctx, &resource).await);
    }

    /// Windows reads a name in any case, so an entry there that differs
    /// from a kept name by case alone is the kept entry.
    #[test]
    fn a_kept_entry_is_never_removed_so_on_windows_an_entry_that_differs_from_a_kept_name_by_case_alone_stays()
     {
        let found = || vec!["Notes".to_owned(), "motd.txt".to_owned(), "old".to_owned()];
        let kept = [
            "notes".to_owned(),
            "motd.txt".to_owned(),
            "absent".to_owned(),
        ];

        assert_eq!(entries_not_kept(OsKind::Windows, found(), &kept), ["old"]);
        for os in [OsKind::Linux, OsKind::Macos] {
            assert_eq!(
                entries_not_kept(os, found(), &kept),
                ["Notes", "old"],
                "{os}"
            );
        }
        for os in [OsKind::Linux, OsKind::Macos, OsKind::Windows] {
            assert_eq!(entries_not_kept(os, found(), &[]), found(), "{os}");
        }
    }

    #[tokio::test]
    async fn keep_only_with_an_empty_list_empties_the_directory() {
        let dir = tempdir().unwrap();
        let held = dir.path().join("held");
        tokio::fs::create_dir(&held).await.unwrap();
        tokio::fs::write(held.join("ada"), b"x").await.unwrap();

        let resource = keep_only(&held, &[]);
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();

        assert!(apply_once(&mut ctx, &resource).await);
        assert!(held.is_dir());
        assert!(probe::list_dir(&held, false).await.unwrap().is_empty());
        assert!(!apply_once(&mut ctx, &resource).await);
    }

    #[tokio::test]
    async fn keep_only_on_a_missing_directory_has_nothing_to_remove() {
        let dir = tempdir().unwrap();
        let resource = keep_only(&dir.path().join("missing"), &["ada"]);
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();
        let state = Directory::state(&mut ctx, &resource).await.unwrap();
        assert!(matches!(state, DirectoryState::OnlyKept));
    }

    // --- Change-emission table -----------------------------------------

    #[test]
    fn change_for_sourced_not_sourced_emits_copy_tree() {
        let resource = DirectoryResource::Sourced {
            source: SourceName::Outside("/host/src".into()),
            path: FilePath::new("/target/dest"),
            sudo: false,
        };
        let change =
            Directory::change(&resource, &DirectoryState::NotSourced).expect("some change");
        match change {
            DirectoryChange::CopyTree {
                source,
                path,
                sudo: _,
            } => {
                assert_eq!(source, SourceName::Outside("/host/src".into()));
                assert_eq!(path.as_path(), std::path::Path::new("/target/dest"));
            }
            other => panic!("expected CopyTree, got {other:?}"),
        }
    }

    #[test]
    fn change_for_linked_not_linked_emits_create_symlink() {
        let resource = DirectoryResource::Linked {
            source: SourceName::Outside("/host/src".into()),
            path: FilePath::new("/target/dest"),
            sudo: false,
        };
        // The link is made the same way over either.
        for nothing_there in [true, false] {
            let state = DirectoryState::NotLinked { nothing_there };
            match Directory::change(&resource, &state).expect("some change") {
                DirectoryChange::CreateSymlink {
                    source,
                    path,
                    sudo: _,
                } => {
                    assert_eq!(source, SourceName::Outside("/host/src".into()));
                    assert_eq!(path.as_path(), std::path::Path::new("/target/dest"));
                }
                other => panic!("expected CreateSymlink, got {other:?}"),
            }
        }
    }
}

#[cfg(test)]
mod sudo_tests {
    use super::*;
    use rimu::SourceId;

    fn host_path(s: &str) -> FilePath {
        FilePath::new(s.to_string())
    }

    /// Mirror of the file-side test: `sudo` propagates from `DirectoryParams`
    /// into every emitted atom, including the permission sub-atoms. Same
    /// rationale - chmod/chown on a root-owned dir must also be sudo'd.
    #[test]
    fn sourced_with_sudo_propagates_to_all_sub_atoms() {
        let params = DirectoryParams::Sourced {
            source: SourceName::Outside("/host/src".into()),
            source_span: Span::new(SourceId::empty(), 0, 0),
            path: host_path("/etc/myapp"),
            mode: Some(FileMode::new(0o755)),
            user: Some(FileUser::new("root")),
            group: Some(FileGroup::new("root")),
            sudo: true,
        };
        let trees = Directory::resources(params);
        // Sourced + Mode + User + Group = 4 atoms.
        assert_eq!(trees.len(), 4);
        for tree in &trees {
            let resource = match tree {
                CausalityTree::Leaf { node, .. } => node,
                _ => panic!("expected leaf"),
            };
            let sudo = match resource {
                DirectoryResource::Sourced { sudo, .. } => *sudo,
                DirectoryResource::Mode { sudo, .. } => *sudo,
                DirectoryResource::User { sudo, .. } => *sudo,
                DirectoryResource::Group { sudo, .. } => *sudo,
                other => panic!("unexpected variant: {other:?}"),
            };
            assert!(sudo, "every atom under sudo:true should carry sudo:true");
        }
    }

    #[test]
    fn change_propagates_sudo_into_directory_operation() {
        let change = DirectoryChange::CopyTree {
            source: SourceName::Outside("/host/src".into()),
            path: host_path("/etc/myapp"),
            sudo: true,
        };
        let ops = Directory::operations(change);
        assert_eq!(ops.len(), 1);
        let op = match &ops[0] {
            CausalityTree::Leaf { node, .. } => node,
            _ => panic!("expected leaf"),
        };
        match op {
            Operation::Directory(DirectoryOperation::CopyTree { sudo, .. }) => {
                assert!(*sudo)
            }
            other => panic!("expected Directory(CopyTree), got {other:?}"),
        }
    }
}

#[cfg(test)]
mod keep_only_parse_tests {
    use super::*;
    use indexmap::IndexMap;
    use rimu::SourceId;

    use lusid_params::{ParamsContext, ParseParams};

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn present(extra: Vec<(&str, Value)>) -> Spanned<Value> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        map.insert("state".into(), s(Value::String("present".into())));
        map.insert("path".into(), s(Value::String("/etc/held".into())));
        for (key, value) in extra {
            map.insert(key.to_string(), s(value));
        }
        s(Value::Object(map))
    }

    fn names(names: &[&str]) -> Value {
        Value::List(
            names
                .iter()
                .map(|name| s(Value::String(name.to_string())))
                .collect(),
        )
    }

    fn kept(params: DirectoryParams) -> Option<Vec<String>> {
        match params {
            DirectoryParams::Present { keep_only, .. } => keep_only,
            other => panic!("expected Present, got {other:?}"),
        }
    }

    #[test]
    fn present_without_keep_only_leaves_the_entries_alone() {
        let params = DirectoryParams::parse_params(
            present(vec![]),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .unwrap();
        assert_eq!(kept(params.clone()), None);
        // Directory alone: no atom that could remove an entry.
        assert_eq!(Directory::resources(params).len(), 1);
    }

    #[test]
    fn present_with_an_empty_keep_only_is_a_list_and_not_an_absent_field() {
        let params = DirectoryParams::parse_params(
            present(vec![("keep_only", names(&[]))]),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .unwrap();
        assert_eq!(kept(params), Some(vec![]));
    }

    /// The holding atom waits for the directory and carries its `sudo`.
    #[test]
    fn present_with_keep_only_emits_an_atom_that_requires_the_directory() {
        let params = DirectoryParams::parse_params(
            present(vec![
                ("keep_only", names(&["ada", "grace"])),
                ("sudo", Value::Boolean(true)),
            ]),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .unwrap();
        let trees = Directory::resources(params);
        assert_eq!(trees.len(), 2);
        match &trees[1] {
            CausalityTree::Leaf {
                node:
                    DirectoryResource::KeepOnly {
                        path,
                        entries,
                        sudo,
                    },
                meta,
            } => {
                assert_eq!(path.as_path(), std::path::Path::new("/etc/held"));
                assert_eq!(entries, &["ada", "grace"]);
                assert!(*sudo);
                assert_eq!(meta.requires, vec!["directory".to_string()]);
            }
            other => panic!("expected a KeepOnly leaf, got {other:?}"),
        }
    }

    #[test]
    fn keep_only_refuses_a_name_that_is_not_a_single_path_component() {
        for bad in ["", ".", "..", "a/b", "/etc"] {
            let err = DirectoryParams::parse_params(
                present(vec![("keep_only", names(&["ada", bad]))]),
                &ParamsContext::new("/project", OsKind::Linux),
            )
            .expect_err("an unsafe name should be refused");
            let ParseError::Field { key, error } = err.inner() else {
                panic!("expected Field, got {err:?}");
            };
            assert_eq!(key, "keep_only");
            let ParseError::ListItem { index, error } = error.inner() else {
                panic!("expected ListItem, got {error:?}");
            };
            assert_eq!(*index, 1, "the refusal names the bad entry, {bad:?}");
            assert!(matches!(error.inner(), ParseError::InvalidValue { .. }));
        }
    }

    /// Only `present` holds its entries. On another state the field is an
    /// unknown one, never silently ignored.
    #[test]
    fn keep_only_is_refused_on_a_state_that_does_not_hold_entries() {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        map.insert("state".into(), s(Value::String("absent".into())));
        map.insert("path".into(), s(Value::String("/etc/held".into())));
        map.insert("keep_only".into(), s(names(&["ada"])));
        let err = DirectoryParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .unwrap_err();
        assert!(matches!(err.inner(), ParseError::UnknownField { key, .. } if key == "keep_only"));
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    fn span() -> Span {
        Span::new(rimu::SourceId::empty(), 0, 0)
    }

    #[test]
    fn a_directory_atom_s_key_is_its_location_and_its_aspect() {
        let path = || FilePath::new("/srv/www");
        let present = DirectoryParams::Present {
            path: path(),
            mode: Some(FileMode::new(0o755)),
            user: Some(FileUser::new("www")),
            group: Some(FileGroup::new("www")),
            keep_only: Some(vec!["index.html".into()]),
            sudo: true,
        };
        assert_eq!(
            written_keys::<Directory>(present),
            [
                "directory:/srv/www",
                "directory.keep-only:/srv/www",
                "directory.mode:/srv/www",
                "directory.user:/srv/www",
                "directory.group:/srv/www",
            ]
        );

        let sourced = DirectoryParams::Sourced {
            source: SourceName::Outside("/plan/www".into()),
            source_span: span(),
            path: path(),
            mode: Some(FileMode::new(0o755)),
            user: None,
            group: None,
            sudo: false,
        };
        assert_eq!(
            written_keys::<Directory>(sourced),
            ["directory:/srv/www", "directory.mode:/srv/www"]
        );

        let linked = DirectoryParams::Linked {
            source: SourceName::Outside("/plan/www".into()),
            source_span: span(),
            path: path(),
            sudo: false,
        };
        assert_eq!(written_keys::<Directory>(linked), ["directory:/srv/www"]);

        let absent = DirectoryParams::Absent {
            path: path(),
            sudo: false,
        };
        assert_eq!(written_keys::<Directory>(absent), ["directory:/srv/www"]);
    }

    #[test]
    fn two_directory_atoms_of_one_key_agree_on_one_state_one_value_and_one_sudo() {
        let path = || FilePath::new("/srv/www");
        let present = |mode, keep_only: &[&str], sudo| {
            ResourceParams::Directory(DirectoryParams::Present {
                path: path(),
                mode: Some(FileMode::new(mode)),
                user: None,
                group: None,
                keep_only: Some(keep_only.iter().map(|entry| entry.to_string()).collect()),
                sudo,
            })
        };
        let sourced = |source: &str| {
            ResourceParams::Directory(DirectoryParams::Sourced {
                source: SourceName::Outside(source.into()),
                source_span: span(),
                path: path(),
                mode: None,
                user: None,
                group: None,
                sudo: false,
            })
        };
        let plain = || present(0o755, &["a", "b"], false);

        assert_eq!(
            agreement(plain(), plain()),
            [
                "directory:/srv/www agrees",
                "directory.keep-only:/srv/www agrees",
                "directory.mode:/srv/www agrees",
            ]
        );
        // Each aspect is an atom of its own, so only the one that is asked
        // two ways differs.
        assert_eq!(
            agreement(plain(), present(0o700, &["a", "b"], false)),
            [
                "directory:/srv/www agrees",
                "directory.keep-only:/srv/www agrees",
                "directory.mode:/srv/www differs",
            ]
        );
        // A list is compared as it is written, its order included.
        assert_eq!(
            agreement(plain(), present(0o755, &["b", "a"], false)),
            [
                "directory:/srv/www agrees",
                "directory.keep-only:/srv/www differs",
                "directory.mode:/srv/www agrees",
            ]
        );
        // `sudo` is how each atom is reached, and two ways are no one way.
        assert_eq!(
            agreement(plain(), present(0o755, &["a", "b"], true)),
            [
                "directory:/srv/www differs",
                "directory.keep-only:/srv/www differs",
                "directory.mode:/srv/www differs",
            ]
        );
        assert_eq!(
            agreement(plain(), sourced("/plan/www")),
            ["directory:/srv/www differs"]
        );
        assert_eq!(
            agreement(sourced("/plan/www"), sourced("/plan/other")),
            ["directory:/srv/www differs"]
        );
        assert_eq!(
            agreement(sourced("/plan/www"), sourced("/plan/www")),
            ["directory:/srv/www agrees"]
        );
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_directory_atom_under_sudo_cannot_be_probed_yet_where_sudo_is_not_there() {
        cannot_probe_yet_without_its_program(|error| {
            Directory::cannot_probe_yet(&ProbeError::from(error).into())
        })
        .await;
    }

    #[test]
    fn a_directory_atom_applies_offline_as_on_a_live_machine() {
        let params = DirectoryParams::Present {
            path: FilePath::new("/srv/www"),
            mode: None,
            user: None,
            group: None,
            keep_only: None,
            sudo: true,
        };
        assert_eq!(
            crate::key::offline_answers::<Directory>(params),
            [Offline::AsLive]
        );
    }

    #[test]
    fn a_directory_atom_fetches_nothing() {
        let params = DirectoryParams::Present {
            path: FilePath::new("/srv/www"),
            mode: None,
            user: None,
            group: None,
            keep_only: None,
            sudo: true,
        };
        assert_eq!(
            crate::key::fetch_answers::<Directory>(params),
            [crate::Fetch::Nothing]
        );
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    fn path() -> FilePath {
        FilePath::new("/srv/www")
    }

    fn source() -> SourceName {
        SourceName::Outside("/plan/www".into())
    }

    #[test]
    fn a_directory_that_is_not_there_reads_as_made_and_one_there_as_found() {
        let sudo = false;
        let present = DirectoryResource::Present { path: path(), sudo };
        assert_eq!(
            Directory::first(&present, &DirectoryState::Absent),
            First::Thing(Did::Made)
        );
        assert_eq!(
            Directory::first(&present, &DirectoryState::Present),
            First::Thing(Did::Found)
        );

        // The probe of a sourced directory reads only whether the path
        // is there, so `NotSourced` is nothing there.
        let sourced = DirectoryResource::Sourced {
            source: source(),
            path: path(),
            sudo,
        };
        assert_eq!(
            Directory::first(&sourced, &DirectoryState::NotSourced),
            First::Thing(Did::Made)
        );
        assert_eq!(
            Directory::first(&sourced, &DirectoryState::Sourced),
            First::Thing(Did::Found)
        );
    }

    /// Made where the path held nothing, changed where it held a file, a
    /// directory or a link to somewhere else, which the probe folds into
    /// one state, and found where it was the wanted link.
    #[test]
    fn a_linked_directory_at_a_path_that_held_nothing_reads_as_made_and_over_something_as_changed()
    {
        let linked = DirectoryResource::Linked {
            source: source(),
            path: path(),
            sudo: false,
        };
        assert_eq!(
            Directory::first(
                &linked,
                &DirectoryState::NotLinked {
                    nothing_there: true
                }
            ),
            First::Thing(Did::Made)
        );
        assert_eq!(
            Directory::first(
                &linked,
                &DirectoryState::NotLinked {
                    nothing_there: false
                }
            ),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Directory::first(&linked, &DirectoryState::Linked),
            First::Thing(Did::Found)
        );
    }

    #[test]
    fn a_directory_wanted_gone_reads_as_changed_where_it_was_there_and_never_as_made() {
        let absent = DirectoryResource::Absent {
            path: path(),
            sudo: false,
        };
        assert_eq!(
            Directory::first(&absent, &DirectoryState::Present),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Directory::first(&absent, &DirectoryState::Absent),
            First::Thing(Did::Found)
        );
    }

    #[test]
    fn the_aspects_of_a_directory_read_as_changed_or_found_and_never_as_made() {
        let sudo = false;
        let keep_only = DirectoryResource::KeepOnly {
            path: path(),
            entries: vec!["index.html".into()],
            sudo,
        };
        let mode = DirectoryResource::Mode {
            path: path(),
            mode: FileMode::new(0o755),
            sudo,
        };
        let user = DirectoryResource::User {
            path: path(),
            user: FileUser::new("root"),
            sudo,
        };
        let group = DirectoryResource::Group {
            path: path(),
            group: FileGroup::new("root"),
            sudo,
        };
        use DirectoryState::*;
        for (atom, incorrect, correct) in [
            (keep_only, Extra(vec!["old.html".into()]), OnlyKept),
            (mode, ModeIncorrect, ModeCorrect),
            (user, UserIncorrect, UserCorrect),
            (group, GroupIncorrect, GroupCorrect),
        ] {
            assert_eq!(
                Directory::first(&atom, &incorrect),
                First::Thing(Did::Changed)
            );
            assert_eq!(Directory::first(&atom, &correct), First::Thing(Did::Found));
        }
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;
    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    use tempfile::tempdir;

    fn made(key: &AtomKey, sudo: bool, did: Did) -> Undo<DirectoryResource> {
        Directory::undo(&Made {
            key,
            sudo,
            first: First::Thing(did),
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    fn unmade(path: &Path, beside: usize) -> DirectoryResource {
        DirectoryResource::Unmade {
            path: FilePath::new(path.to_string_lossy().into_owned()),
            sudo: false,
            beside,
        }
    }

    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    async fn probed(dir: &Path, undo: &DirectoryResource) -> String {
        let mut ctx = Context::create(dir).unwrap();
        Directory::state(&mut ctx, undo).await.unwrap().to_string()
    }

    /// The undo of a directory lusid made is the atom that wants it gone
    /// only where it is empty, reached as the item reached it, and never
    /// `state: "absent"`, which removes all a directory holds. Its change
    /// is the one that removes the directory itself. A directory lusid
    /// found or changed has no undo, and neither has an aspect of one.
    #[test]
    fn the_undo_of_a_directory_lusid_made_wants_it_gone_only_where_it_is_empty() {
        let key = AtomKey::new("directory", "/srv/site");
        for sudo in [false, true] {
            let Undo::Remove(undo) = made(&key, sudo, Did::Made) else {
                panic!("a made directory has an undo");
            };
            let wanted = DirectoryResource::Unmade {
                path: FilePath::new("/srv/site"),
                sudo,
                beside: 0,
            };
            assert_eq!(undo, wanted);
            assert_eq!(Directory::key(&undo, &""), key);
            assert_eq!(undo.sudo(), sudo);
            let change = Directory::change(&undo, &DirectoryState::Empty).expect("a change");
            assert!(matches!(
                &change,
                DirectoryChange::RemoveEmpty { path, sudo: under } if path.to_string() == "/srv/site" && *under == sudo
            ));
            assert_eq!(change.kind(), ChangeKind::Removed);
            let operations = Directory::operations(change);
            assert!(matches!(
                operations.as_slice(),
                [CausalityTree::Leaf {
                    node: Operation::Directory(DirectoryOperation::RemoveEmpty { .. }),
                    ..
                }]
            ));
            for (state, why) in [
                (DirectoryState::Absent, None),
                (
                    DirectoryState::Holds(vec!["kept".into()]),
                    Some(WhyLeft::NotEmpty),
                ),
                (DirectoryState::NotADirectory, Some(WhyLeft::NotADirectory)),
            ] {
                assert!(Directory::change(&undo, &state).is_none(), "{state}");
                assert_eq!(undo.left(&state), why, "{state}");
            }
            assert_eq!(undo.left(&DirectoryState::Empty), None);
        }
        assert_eq!(made(&key, false, Did::Changed), Undo::Wait);
        assert_eq!(made(&key, false, Did::Found), Undo::Wait);
        for aspect in ["keep-only", "mode", "user", "group"] {
            let key = key.clone().with_aspect(aspect);
            assert_eq!(made(&key, false, Did::Made), Undo::Wait, "{aspect}");
        }
    }

    /// The undo's probe reads what is at the path: nothing, an empty
    /// directory, one that holds entries, or something that is no
    /// directory. It lists no more of a directory than one entry past
    /// what the run takes from it.
    // Rests on a link's probe, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_undo_s_probe_reads_an_empty_directory_one_that_holds_entries_and_what_is_no_directory()
     {
        let dir = tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        tokio::fs::create_dir(at("empty")).await.unwrap();
        tokio::fs::create_dir(at("held")).await.unwrap();
        for name in ["a", "b", "c"] {
            tokio::fs::write(at("held").join(name), b"x").await.unwrap();
        }
        tokio::fs::write(at("file"), b"x").await.unwrap();

        assert_eq!(probed(dir.path(), &unmade(&at("gone"), 0)).await, "Absent");
        assert_eq!(probed(dir.path(), &unmade(&at("empty"), 0)).await, "Empty");
        assert_eq!(
            probed(dir.path(), &unmade(&at("file"), 0)).await,
            "NotADirectory"
        );
        assert_eq!(
            probed(dir.path(), &unmade(&at("held"), 2)).await,
            "Holds([a, b, c])"
        );
        let mut ctx = Context::create(dir.path()).unwrap();
        for (beside, listed) in [(0, 1), (1, 2), (7, 3)] {
            let state = Directory::state(&mut ctx, &unmade(&at("held"), beside)).await;
            let DirectoryState::Holds(entries) = state.unwrap() else {
                panic!("a directory that holds entries");
            };
            assert_eq!(entries.len(), listed, "beside {beside}: {entries:?}");
        }
    }

    /// The undo's probe follows no link. A link at the path is something
    /// there that is no directory, whether it leads to an empty
    /// directory, to one that holds a file or to nothing, so the undo
    /// has no change and what the link leads to is never removed.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_undo_s_probe_follows_no_link_and_a_link_at_the_path_is_left_with_what_it_leads_to()
    {
        let dir = tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        tokio::fs::create_dir(at("empty")).await.unwrap();
        tokio::fs::create_dir(at("held")).await.unwrap();
        tokio::fs::write(at("held").join("kept"), b"x")
            .await
            .unwrap();
        for leads_to in ["empty", "held", "nowhere"] {
            let link = at(&format!("to-{leads_to}"));
            tokio::fs::symlink(at(leads_to), &link).await.unwrap();
            let undo = unmade(&link, 0);
            let mut ctx = Context::create(dir.path()).unwrap();

            let state = Directory::state(&mut ctx, &undo).await.unwrap();

            assert!(
                matches!(state, DirectoryState::NotADirectory),
                "{leads_to}: {state}"
            );
            assert!(Directory::change(&undo, &state).is_none(), "{leads_to}");
            assert_eq!(undo.left(&state), Some(WhyLeft::NotADirectory));
        }
    }

    /// Where a thing lies under a directory is read from its key: a file
    /// or a directory at a path under the directory's own, as the entry
    /// it is or lies under. A path that only starts with the same
    /// letters is not under it, and neither is an aspect, a thing of
    /// another type or the directory itself.
    #[test]
    fn a_key_lies_under_a_directory_s_undo_by_its_path() {
        let undo = unmade(Path::new("/srv/site"), 0);
        let under = |key: AtomKey| {
            undo.holds(&key)
                .map(|under| (under.entry.to_owned(), under.is_entry))
        };
        let entry = |name: &str, is_entry| Some((name.to_owned(), is_entry));
        assert_eq!(
            under(AtomKey::new("file", "/srv/site/index.html")),
            entry("index.html", true)
        );
        assert_eq!(
            under(AtomKey::new("directory", "/srv/site/css")),
            entry("css", true)
        );
        assert_eq!(
            under(AtomKey::new("file", "/srv/site/css/a.css")),
            entry("css", false)
        );
        for key in [
            AtomKey::new("file", "/srv/site"),
            AtomKey::new("file", "/srv/site-b/index.html"),
            AtomKey::new("file", "/srv/other"),
            AtomKey::new("git", "/srv/site/checkout"),
            AtomKey::new("file", "/srv/site/index.html").with_aspect("mode"),
        ] {
            assert_eq!(under(key.clone()), None, "{key}");
        }
        let root = unmade(Path::new("/"), 0);
        let etc = AtomKey::new("directory", "/etc");
        assert_eq!(root.holds(&etc).map(|under| under.entry), Some("etc"));
        let present = DirectoryResource::Present {
            path: FilePath::new("/srv/site"),
            sudo: false,
        };
        assert_eq!(present.holds(&AtomKey::new("file", "/srv/site/a")), None);
    }

    /// A Windows path's parts are joined by `\`, and a key holds the path
    /// as its plan wrote it. Read by `/`, a directory dropped with the
    /// file in it would count that file as an entry the run does not
    /// take, and be left.
    #[test]
    fn a_key_lies_under_a_windows_directory_s_undo_by_its_path_whose_parts_a_backslash_joins() {
        let undo = unmade(Path::new(r"C:\srv\site"), 0);
        let under = |key: AtomKey| {
            undo.holds(&key)
                .map(|under| (under.entry.to_owned(), under.is_entry))
        };
        let entry = |name: &str, is_entry| Some((name.to_owned(), is_entry));
        assert_eq!(
            under(AtomKey::new("file", r"C:\srv\site\index.html")),
            entry("index.html", true)
        );
        assert_eq!(
            under(AtomKey::new("directory", r"C:\srv\site\css")),
            entry("css", true)
        );
        assert_eq!(
            under(AtomKey::new("file", r"C:\srv\site\css\a.css")),
            entry("css", false)
        );
        for key in [
            AtomKey::new("file", r"C:\srv\site"),
            AtomKey::new("file", r"C:\srv\site-b\index.html"),
            AtomKey::new("file", r"D:\srv\site\index.html"),
            AtomKey::new("file", r"C:\srv\site\index.html").with_aspect("mode"),
        ] {
            assert_eq!(under(key.clone()), None, "{key}");
        }
        let root = unmade(Path::new(r"C:\"), 0);
        let users = AtomKey::new("directory", r"C:\Users");
        assert_eq!(root.holds(&users).map(|under| under.entry), Some("Users"));

        let undo = unmade(Path::new(r"C:\srv\site"), 2);
        let holds = |entries: &[&str]| {
            DirectoryState::Holds(entries.iter().map(|entry| (*entry).to_owned()).collect())
        };
        let taken = [
            AtomKey::new("file", r"C:\srv\site\index.html"),
            AtomKey::new("directory", r"C:\srv\site\css"),
            AtomKey::new("file", r"C:\srv\site\js\app.js"),
        ];
        let counted = |entries: &[&str]| undo.counted_out(holds(entries), &taken).to_string();
        assert_eq!(counted(&["css", "index.html"]), "Empty");
        assert_eq!(counted(&["css", "index.html", "theirs"]), "Holds([theirs])");
        assert_eq!(counted(&["js"]), "Holds([js])");
    }

    /// A directory that holds nothing but what the same run takes reads
    /// as empty. An entry the run does not take stays counted, and so
    /// does one that only holds, deeper, a thing the run takes.
    #[test]
    fn a_directory_s_entries_that_the_same_run_takes_are_counted_out() {
        let undo = unmade(Path::new("/srv/site"), 2);
        let holds = |entries: &[&str]| {
            DirectoryState::Holds(entries.iter().map(|entry| (*entry).to_owned()).collect())
        };
        let taken = [
            AtomKey::new("file", "/srv/site/index.html"),
            AtomKey::new("directory", "/srv/site/css"),
            AtomKey::new("file", "/srv/site/js/app.js"),
        ];
        let counted = |entries: &[&str]| undo.counted_out(holds(entries), &taken).to_string();
        assert_eq!(counted(&["css", "index.html"]), "Empty");
        assert_eq!(counted(&["css", "index.html", "theirs"]), "Holds([theirs])");
        assert_eq!(counted(&["js"]), "Holds([js])");
        assert_eq!(
            undo.counted_out(holds(&["css"]), &[]).to_string(),
            "Holds([css])"
        );
        let told = undo.clone().removed_with(5);
        assert!(matches!(told, DirectoryResource::Unmade { beside: 5, .. }));
    }
}
