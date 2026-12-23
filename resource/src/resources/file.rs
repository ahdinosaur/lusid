use std::fmt::{self, Display};
use std::path::Path;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_fs::{PathKind, SymlinkTarget};
use lusid_operation::{
    Operation,
    operations::file::{
        FileGroup, FileMode, FileOperation, FileOwner, FilePath, FileSource, FileUser,
    },
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, SourceName, StructFields};
use lusid_system::OsKind;
use rimu::{Span, Spanned};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::probe::{self, ProbeError};
use crate::refused::Written;
use crate::{
    AtomKey, ChangeKind, First, Made, Offline, Refused, ResourceChangeTrait, ResourceType, Undo,
    UndoReach, WhyLeft, Wrote,
};

/// Byte payload of a file as it appears in [`FileState`] / [`FileChange`].
///
/// Carrying the bytes lets downstream renderers (the TUI detail pane in
/// particular) show unified diffs of the change. For sources flagged as
/// secret, we ship `Redacted { len }` instead so the plaintext never hits
/// operator scrollback.
///
/// A redacted content holds its length and nothing worked out from its
/// bytes: no digest, salted or keyed or cut short. Whoever reads a state
/// or a change could hash each guess at a short secret and compare, and a
/// stream, a record and a change set hold every state and change. Whether
/// a secret changed is said by the state and the change that hold the
/// content, which the probe works out from the bytes themselves. So two
/// secrets of one length are the same `Redacted`, and no two of them are
/// to be compared to tell whether a secret changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Content {
    Bytes(#[serde(with = "base64_bytes")] Vec<u8>),
    Redacted { len: usize },
}

impl Content {
    /// Construct from raw bytes. When `redact` is set, the bytes are
    /// counted and dropped; otherwise they're carried verbatim.
    pub fn from_bytes(bytes: Vec<u8>, redact: bool) -> Self {
        if redact {
            Content::redacted(&bytes)
        } else {
            Content::Bytes(bytes)
        }
    }

    /// The [`Content::Redacted`] of `bytes`: their length, with none of
    /// them stored.
    pub fn redacted(bytes: &[u8]) -> Self {
        Content::Redacted { len: bytes.len() }
    }

    pub fn len(&self) -> usize {
        match self {
            Content::Bytes(b) => b.len(),
            Content::Redacted { len } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Display for Content {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Content::Bytes(b) => write!(f, "Bytes({} bytes)", b.len()),
            Content::Redacted { len } => write!(f, "Redacted({len} bytes)"),
        }
    }
}

/// True when `source` points into (or under) `secrets_dir`, for the project
/// at `root`.
///
/// Comparison is lexical path-prefix-based, of where this machine holds the
/// source with `secrets_dir`. Both are expected to be absolute and free of
/// `.`/`..` components, each spelled one way by its text: a source where
/// its host path is parsed, and `root` and `secrets_dir` by the caller
/// (`lusid-apply`). They must be spelled by one rule, or a file under the
/// directory is not marked. A non-absolute `secrets_dir` short-circuits to
/// `false` rather than producing a confusing false match.
///
/// Note(cc): no symlink is followed, so a `source` that reaches
/// `secrets_dir` through a symlink elsewhere is not marked. Following one
/// needs the file to exist (cleared by `validate_host_paths`) and an async
/// I/O hop at construction time.
pub fn is_secret_source(source: &SourceName, root: &Path, secrets_dir: &Path) -> bool {
    if !secrets_dir.is_absolute() {
        return false;
    }
    source.location(root).starts_with(secrets_dir)
}

mod base64_bytes {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::Serializer;
    use serde::de::{self, Deserialize, Deserializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        STANDARD.decode(s.as_bytes()).map_err(de::Error::custom)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FileParams {
    /// Byte-copy from `source` (a host-path) into `path` (a target-path),
    /// atomically. Edits to `source` only propagate on the next apply. Use
    /// this for files whose contents are an artifact of the plan and whose
    /// bytes must live on the target - including an apply in a dev VM or
    /// over SSH, where the operator's filesystem isn't reachable.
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
        /// When set, the write and any follow-up `chmod`/`chown` run via
        /// `sudo -A`. Lets an apply on this machine (which runs as the
        /// calling user) land target paths under `/etc/`, `/var/`, etc.
        /// without an external stage-and-install workaround. State probe
        /// stays as the calling user, so `path` must still be readable to
        /// them (the common case: world-readable root-owned 0644 configs).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },

    /// Materialise `path` as a symlink to `source` (a host-path on the
    /// machine running apply). Edits to `source` propagate immediately -
    /// nothing to re-apply - which is the dotfiles ergonomic. Symlinks have
    /// no meaningful `mode`/`user`/`group` of their own on Linux (chmod
    /// follows the link, lchmod doesn't exist), and we don't want
    /// chmod/chown silently mutating the operator's source file via the
    /// link, so the parser refuses those fields here.
    ///
    /// Note(cc): the link leads to where the worker's machine holds
    /// `source`, an absolute path: the name joined to the project's
    /// directory there. So moving the source repo breaks every link.
    /// GNU stow defaults to relative for that reason; if relative-target
    /// becomes a use-case, add an opt-in `relative: true` field here and
    /// thread it through `FileChange::CreateSymlink` to the operation.
    Linked {
        source: SourceName,
        /// Span of the `source` value in the plan source. See
        /// [`FileParams::Sourced::source_span`] for rationale.
        #[serde(skip, default)]
        source_span: Span,
        path: FilePath,
        /// See [`FileParams::Sourced::sudo`]. For symlinks the only effect
        /// is the `ln`/`mv` shell-out runs as root, so a root-owned parent
        /// directory accepts the new link.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },

    Present {
        path: FilePath,
        mode: Option<FileMode>,
        user: Option<FileUser>,
        group: Option<FileGroup>,
        /// See [`FileParams::Sourced::sudo`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Absent {
        path: FilePath,
        /// See [`FileParams::Sourced::sudo`]. For `absent` the only effect
        /// is the `rm` runs as root.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
}

impl DeclaredParams for FileParams {
    const MEANS: &'static str = "A file at a path on the machine.";

    const SHAPES: &'static [Shape] = {
        const SOURCE: Param = Param::new(
            "source",
            Kind::HostPath,
            "A file beside the plan file, which must be there when the plan is read.",
        );
        const PATH: Param = Param::new(
            "path",
            Kind::TargetPath,
            "Where the file is on the machine.",
        );
        const MODE: Param = Param::new("mode", Kind::Number, "The file's mode, as `0o644`.");
        const USER: Param = Param::new("user", Kind::String, "The user that owns the file.");
        const GROUP: Param = Param::new("group", Kind::String, "The group that owns the file.");
        const SUDO: Param = Param::new(
            "sudo",
            Kind::Boolean,
            "True to read and write the file under `sudo -A`. False where it is left out.",
        );
        &[
            Shape::when(
                "state",
                "sourced",
                "The file holds a copy of `source`, written again when `source` differs.",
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
                "The file is there. One that is not is made empty.",
                &[PATH],
                &[MODE, USER, GROUP, SUDO],
            ),
            Shape::when(
                "state",
                "absent",
                "The file is not there.",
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
                // `source` is a `host-path`; the parser resolves a relative
                // string against the plan's source dir (or accepts a typed
                // `Value::HostPath` from a plan that uses `host_path("./...")`).
                // Either way it is held by its name; the original span is
                // kept for downstream diagnostics.
                let (source, source_span) = fields.required_host_path_spanned("source")?.take();
                FileParams::Sourced {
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
                // No `mode`/`user`/`group` here - see the variant docs. Any
                // such field will be left in `fields` and rejected by
                // `fields.finish()` below as an unknown key.
                let (source, source_span) = fields.required_host_path_spanned("source")?.take();
                FileParams::Linked {
                    source,
                    source_span,
                    path: FilePath::new(fields.required_target_path("path")?),
                    sudo: fields.optional_bool("sudo")?.unwrap_or(false),
                }
            }
            "present" => FileParams::Present {
                path: FilePath::new(fields.required_target_path("path")?),
                mode: fields.optional_u32("mode")?.map(FileMode::new),
                user: fields.optional_string("user")?.map(FileUser::new),
                group: fields.optional_string("group")?.map(FileGroup::new),
                sudo: fields.optional_bool("sudo")?.unwrap_or(false),
            },
            "absent" => FileParams::Absent {
                path: FilePath::new(fields.required_target_path("path")?),
                sudo: fields.optional_bool("sudo")?.unwrap_or(false),
            },
            _ => unreachable!(),
        })
    }
}

impl FileParams {
    /// What the item writes that a system may not take.
    fn written(&self) -> Written {
        match self {
            FileParams::Sourced {
                mode, user, group, ..
            }
            | FileParams::Present {
                mode, user, group, ..
            } => Written {
                linked: false,
                mode: mode.is_some(),
                user: user.is_some(),
                group: group.is_some(),
            },
            FileParams::Linked { .. } => Written {
                linked: true,
                ..Written::default()
            },
            FileParams::Absent { .. } => Written::default(),
        }
    }
}

impl Display for FileParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileParams::Sourced { source, path, .. } => {
                write!(f, "File::Sourced(source = {source}, path = {path})")
            }
            FileParams::Linked { source, path, .. } => {
                write!(f, "File::Linked(source = {source}, path = {path})")
            }
            FileParams::Present { path, .. } => write!(f, "File::Present(path = {path})"),
            FileParams::Absent { path, .. } => write!(f, "File::Absent(path = {path})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileResource {
    Sourced {
        source: SourceName,
        path: FilePath,
        /// True when `source` lies under the project's secrets directory.
        /// Set by [`ResourceParams::resources`](crate::ResourceParams::resources)
        /// using its `secrets_dir` argument; downstream `state`/`change`
        /// use it to decide whether file content is shipped verbatim or as
        /// [`Content::Redacted`].
        is_secret: bool,
        /// The mode a write lands the file at: the one the file's mode
        /// atom asks, which [`FileResource::told`] tells this atom once
        /// the atoms of each key are one. `None` as an item makes the
        /// atom, and where no item declares a mode for the file.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<FileMode>,
        /// The user and the group a write gives the file: those the file's
        /// `user` and `group` atoms ask, told as [`Self::Sourced::mode`]
        /// is. Each is `None` where no item declares it.
        #[serde(default, skip_serializing_if = "FileOwner::is_empty")]
        owner: FileOwner,
        /// See [`FileParams::Sourced::sudo`]. Propagated into the emitted
        /// `FileChange`/`FileOperation` so the write happens under
        /// `sudo -A`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Linked {
        source: SourceName,
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Contents sourced from a decrypted secret by name; resolved against
    /// [`Context::secrets`] at state/apply time so plaintext never travels
    /// through the resource/change tree. See `@resource/secret`.
    Secret {
        name: String,
        path: FilePath,
        /// See [`FileResource::Sourced::mode`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<FileMode>,
        /// See [`FileResource::Sourced::owner`].
        #[serde(default, skip_serializing_if = "FileOwner::is_empty")]
        owner: FileOwner,
        /// `@resource/secret` doesn't expose `sudo:` today; this is always
        /// `false`. Carried on the variant for shape-parity with other
        /// `FileResource` arms - cheap insurance against a future
        /// `@resource/secret` that wants to write to `/etc/`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Present {
        path: FilePath,
        /// See [`FileResource::Sourced::mode`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<FileMode>,
        /// See [`FileResource::Sourced::owner`].
        #[serde(default, skip_serializing_if = "FileOwner::is_empty")]
        owner: FileOwner,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Absent {
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// The undo of a file lusid made ([`File::undo`]): nothing at the
    /// path, where what is there is what lusid last wrote, `wrote`. No
    /// item of a plan makes this atom.
    Unmade {
        path: FilePath,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wrote: Option<Wrote>,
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

impl FileResource {
    /// Whether the atom's probe and its change shell out under `sudo`: its
    /// item's `sudo: true`.
    pub fn sudo(&self) -> bool {
        match self {
            FileResource::Sourced { sudo, .. }
            | FileResource::Linked { sudo, .. }
            | FileResource::Secret { sudo, .. }
            | FileResource::Present { sudo, .. }
            | FileResource::Absent { sudo, .. }
            | FileResource::Unmade { sudo, .. }
            | FileResource::Mode { sudo, .. }
            | FileResource::User { sudo, .. }
            | FileResource::Group { sudo, .. } => *sudo,
        }
    }
}

/// What the atom of one aspect of a file asks of it, which a write of the
/// file is told so that it lands the file so: its mode, its user or its
/// group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAspect {
    /// The mode of `file.mode:<path>`.
    Mode(FileMode),
    /// The user of `file.user:<path>`.
    User(FileUser),
    /// The group of `file.group:<path>`.
    Group(FileGroup),
}

impl FileResource {
    /// For the atom of a file's mode, user or group: the key of the atom
    /// that writes the file, and what it asks. `None` for every other atom.
    pub fn aspect_of_its_file(&self) -> Option<(AtomKey, FileAspect)> {
        match self {
            FileResource::Mode { path, mode, .. } => {
                Some((file_key(path), FileAspect::Mode(*mode)))
            }
            FileResource::User { path, user, .. } => {
                Some((file_key(path), FileAspect::User(user.clone())))
            }
            FileResource::Group { path, group, .. } => {
                Some((file_key(path), FileAspect::Group(group.clone())))
            }
            _ => None,
        }
    }

    /// This atom, told what the atom of an aspect of its file asks: a write
    /// of the file lands it at that mode, or gives it that user or group.
    /// An atom that writes no file is as it was.
    pub fn told(mut self, aspect: FileAspect) -> Self {
        use FileResource::*;
        match &mut self {
            Sourced { mode, owner, .. }
            | Secret { mode, owner, .. }
            | Present { mode, owner, .. } => match aspect {
                FileAspect::Mode(told) => *mode = Some(told),
                FileAspect::User(told) => owner.user = Some(told),
                FileAspect::Group(told) => owner.group = Some(told),
            },
            Linked { .. }
            | Absent { .. }
            | Unmade { .. }
            | Mode { .. }
            | User { .. }
            | Group { .. } => {}
        }
        self
    }

    /// What an apply of this atom leaves written at its path, read from
    /// `state`, its probe: the bytes of a `sourced` file, by their
    /// digest, a link for a `linked` one, and no bytes for a `present`
    /// one, which lusid makes empty. A secret's content, which a state
    /// holds redacted, is said as that alone ([`Wrote::Secret`]): a set
    /// is read by every user of its machine, who could check a guess at
    /// a secret against its digest, which
    /// [`wrote_of_a_secret`](Self::wrote_of_a_secret) makes for the file
    /// that only the set's owner reads. `None` for an atom that writes
    /// no file.
    pub fn wrote(&self, state: &FileState) -> Option<Wrote> {
        match (self, state) {
            (
                FileResource::Sourced { .. },
                FileState::Sourced { content }
                | FileState::NotSourced {
                    desired: content, ..
                },
            ) => match content {
                Content::Bytes(bytes) => Some(Wrote::bytes(bytes)),
                Content::Redacted { .. } => Some(Wrote::Secret),
            },
            (FileResource::Secret { .. }, _) => Some(Wrote::Secret),
            (FileResource::Linked { .. }, _) => Some(Wrote::Link),
            (FileResource::Present { .. }, _) => Some(Wrote::bytes(&[])),
            _ => None,
        }
    }

    /// What an apply of this atom leaves written at its path, where that
    /// is a secret's bytes: their digest, made here from the plaintext,
    /// which no state holds. `None` for every other atom.
    ///
    /// What this returns is for the file beside a managed set that only
    /// the set's owner reads, and for nothing that is sent, logged or
    /// written anywhere else: a guess at a secret can be checked against
    /// it.
    pub async fn wrote_of_a_secret(&self, ctx: &Context) -> Result<Option<Wrote>, FileStateError> {
        match self {
            FileResource::Sourced {
                source,
                is_secret: true,
                ..
            } => {
                let source = source.location(ctx.root());
                let bytes = probe::read_file_to_bytes(&source, false).await?;
                Ok(Some(Wrote::bytes(&bytes)))
            }
            FileResource::Secret { name, .. } => {
                let secret = ctx
                    .secrets()
                    .get(name)
                    .ok_or_else(|| FileStateError::MissingSecret { name: name.clone() })?;
                Ok(Some(Wrote::bytes(secret.expose_secret().as_bytes())))
            }
            _ => Ok(None),
        }
    }

    /// For the undo of a file whose entry says lusid wrote a secret's
    /// bytes there ([`Wrote::Secret`]): the same undo, holding the file
    /// against `wrote`, the digest of those bytes. Any other atom is
    /// returned as it is.
    ///
    /// The atom this returns holds that digest, so it is probed and
    /// never sent, logged or written.
    pub fn held_against(self, wrote: Wrote) -> Self {
        match self {
            FileResource::Unmade {
                path,
                wrote: Some(Wrote::Secret),
                sudo,
            } => FileResource::Unmade {
                path,
                wrote: Some(wrote),
                sudo,
            },
            other => other,
        }
    }

    /// Whether this is the undo of a file whose entry says lusid wrote a
    /// secret's bytes there, and holds no digest to tell by.
    pub fn undoes_a_secret(&self) -> bool {
        matches!(
            self,
            FileResource::Unmade {
                wrote: Some(Wrote::Secret),
                ..
            }
        )
    }

    /// For the undo of a file, whose probe was `state`: why the file is
    /// left, where something is at the path that is not what lusid last
    /// wrote. `None` for every other atom and state.
    pub fn left(&self, state: &FileState) -> Option<WhyLeft> {
        match (self, state) {
            (FileResource::Unmade { .. }, FileState::NotAsWritten) => Some(WhyLeft::NotAsWritten),
            (FileResource::Unmade { .. }, FileState::NothingRecorded) => {
                Some(WhyLeft::NothingRecorded)
            }
            _ => None,
        }
    }
}

/// The key of the file at `path` itself, with no aspect.
fn file_key(path: &FilePath) -> AtomKey {
    AtomKey::new(File::ID, path.to_string())
}

impl Display for FileResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileResource::Sourced { source, path, .. } => {
                write!(f, "FileSourced({source} -> {path})")
            }
            FileResource::Linked { source, path, .. } => {
                write!(f, "FileLinked({source} -> {path})")
            }
            FileResource::Secret { name, path, .. } => {
                write!(f, "FileSecret(secret = {name} -> {path})")
            }
            FileResource::Present { path, .. } => write!(f, "FilePresent({path})"),
            FileResource::Absent { path, .. } => write!(f, "FileAbsent({path})"),
            FileResource::Unmade { path, .. } => write!(f, "FileUnmade({path})"),
            FileResource::Mode { path, mode, .. } => write!(f, "FileMode({path}, mode = {mode})"),
            FileResource::User { path, user, .. } => write!(f, "FileUser({path}, user = {user})"),
            FileResource::Group { path, group, .. } => {
                write!(f, "FileGroup({path}, group = {group})")
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FileState {
    /// File at `path` matches its declared `source`/`secret` byte-for-byte.
    /// `content` is the matching bytes (or redacted equivalent for secrets).
    Sourced {
        content: Content,
    },

    /// File at `path` differs from (or is absent versus) its declared
    /// `source`/`secret`. `current` is `None` when the target doesn't
    /// exist yet; `desired` is the source bytes (or redacted equivalent).
    NotSourced {
        current: Option<Content>,
        desired: Content,
    },

    Linked,

    /// The path is not the wanted link. `nothing_there` says whether the
    /// path held nothing: a link at the path, to anywhere or to nowhere,
    /// is something there.
    NotLinked {
        nothing_there: bool,
    },
    Present,
    Absent,
    /// For a file's undo: something is at the path, and it is not what
    /// lusid last wrote.
    NotAsWritten,
    /// For a file's undo: something is at the path, and the undo holds
    /// nothing to tell by whether it is what lusid last wrote. Nothing
    /// of it was read.
    NothingRecorded,
    ModeCorrect,
    ModeIncorrect,
    UserCorrect,
    UserIncorrect,
    GroupCorrect,
    GroupIncorrect,
}

impl Display for FileState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use FileState::*;
        match self {
            Sourced { content } => write!(f, "Sourced({content})"),
            NotSourced { current, desired } => match current {
                Some(current) => write!(f, "NotSourced(current = {current}, desired = {desired})"),
                None => write!(f, "NotSourced(absent, desired = {desired})"),
            },
            Linked => write!(f, "Linked"),
            NotLinked {
                nothing_there: true,
            } => write!(f, "NotLinked(absent)"),
            NotLinked {
                nothing_there: false,
            } => write!(f, "NotLinked"),
            Present => write!(f, "Present"),
            Absent => write!(f, "Absent"),
            NotAsWritten => write!(f, "NotAsWritten"),
            NothingRecorded => write!(f, "NothingRecorded"),
            ModeCorrect => write!(f, "ModeCorrect"),
            ModeIncorrect => write!(f, "ModeIncorrect"),
            UserCorrect => write!(f, "UserCorrect"),
            UserIncorrect => write!(f, "UserIncorrect"),
            GroupCorrect => write!(f, "GroupCorrect"),
            GroupIncorrect => write!(f, "GroupIncorrect"),
        }
    }
}

#[derive(Error, Debug)]
pub enum FileStateError {
    #[error(transparent)]
    Probe(#[from] ProbeError),

    /// Fires at state probe time when diffing on-disk contents against a
    /// declared secret. Apply-side twin:
    /// [`FileApplyError::MissingSecret`](lusid_operation::operations::file::FileApplyError::MissingSecret).
    #[error(
        "secret {name:?} referenced by file resource was not found in decrypted secrets bundle"
    )]
    MissingSecret { name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FileChange {
    /// Apply-time write of `source`'s bytes to `path`. `before` and `after`
    /// are present-time snapshots (current target bytes, desired source
    /// bytes) carried for diff display; the operation still resolves
    /// `source` at apply time and is the authoritative byte sink.
    Write {
        path: FilePath,
        source: FileSource,
        /// The mode the write lands the file at, where its item declares
        /// one: [`FileResource::Sourced::mode`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<FileMode>,
        /// The user and the group the write gives the file, where its item
        /// declares them: [`FileResource::Sourced::owner`].
        #[serde(default, skip_serializing_if = "FileOwner::is_empty")]
        owner: FileOwner,
        before: Option<Content>,
        after: Content,
        /// Propagates the resource atom's `sudo:` flag to the emitted
        /// `FileOperation::Write`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    CreateSymlink {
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

impl FileChange {
    /// The change with what it replaces left out: a write with no `before`,
    /// and any other change as it is, since it holds only what it leaves.
    ///
    /// Two writes that are equal so leave one file: the same path, bytes of
    /// the same source, mode and owner, written under the same `sudo`. A
    /// secret's bytes are there by their length alone
    /// ([`Content::Redacted`]).
    pub fn less_what_it_replaces(&self) -> Self {
        match self.clone() {
            FileChange::Write {
                path,
                source,
                mode,
                owner,
                before: _,
                after,
                sudo,
            } => FileChange::Write {
                path,
                source,
                mode,
                owner,
                before: None,
                after,
                sudo,
            },
            other => other,
        }
    }
}

impl Display for FileChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileChange::Write {
                path,
                source,
                mode,
                owner,
                ..
            } => {
                write!(f, "File::Write(path = {path}, source = ")?;
                match source {
                    FileSource::Contents(contents) => {
                        write!(f, "Contents({} bytes)", contents.len())?
                    }
                    FileSource::Path(source_path) => write!(f, "Path({source_path})")?,
                    FileSource::Secret(name) => write!(f, "Secret({name})")?,
                }
                if let Some(mode) = mode {
                    write!(f, ", mode = {mode}")?;
                }
                if !owner.is_empty() {
                    write!(f, ", owner = {owner}")?;
                }
                write!(f, ")")
            }
            FileChange::CreateSymlink { source, path, .. } => {
                write!(f, "File::CreateSymlink(source = {source}, path = {path})")
            }
            FileChange::Remove { path, .. } => write!(f, "File::Remove(path = {path})"),
            FileChange::ChangeMode { path, mode, .. } => {
                write!(f, "File::ChangeMode(path = {path}, mode = {mode})")
            }
            FileChange::ChangeOwner {
                path, user, group, ..
            } => write!(
                f,
                "File::ChangeOwner(path = {path}, user = {user:?}, group = {group:?})"
            ),
        }
    }
}

impl ResourceChangeTrait for FileChange {
    fn kind(&self) -> ChangeKind {
        match self {
            // `before: None` means the target did not previously have these
            // bytes (no file or non-regular file), so the write introduces
            // new state. `Some` means we are overwriting existing bytes.
            FileChange::Write { before: None, .. } => ChangeKind::Added,
            FileChange::Write {
                before: Some(_), ..
            } => ChangeKind::Modified,
            FileChange::CreateSymlink { .. } => ChangeKind::Added,
            FileChange::Remove { .. } => ChangeKind::Removed,
            FileChange::ChangeMode { .. } | FileChange::ChangeOwner { .. } => ChangeKind::Modified,
        }
    }
}

#[derive(Debug, Clone)]
pub struct File;

#[async_trait]
impl ResourceType for File {
    const ID: &'static str = "file";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux, OsKind::Macos, OsKind::Windows];

    /// A plan for Windows writes no link, no `mode`, no `user` and no
    /// `group`: the file takes what its folder gives. So no atom of a
    /// file's mode or owner is made for a Windows machine, and no write
    /// there is told one ([`FileResource::told`]).
    fn refused_on(params: &Self::Params, os: OsKind) -> Option<Refused> {
        match os {
            OsKind::Linux | OsKind::Macos => None,
            OsKind::Windows => params.written().refused_on_windows(Self::ID),
        }
    }

    type Params = FileParams;
    type Resource = FileResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        // Mode/User/Group sub-atoms are common to `Sourced` and `Present`
        // (Linked rejects them at parse time, so it never reaches here).
        // `sudo` is propagated into every sub-atom: chmod/chown on a
        // root-owned path also need sudo, otherwise the follow-up atoms
        // would EACCES after a successful sudo'd write.
        fn permission_atoms(
            path: &FilePath,
            mode: Option<FileMode>,
            user: Option<FileUser>,
            group: Option<FileGroup>,
            sudo: bool,
        ) -> Vec<CausalityTree<FileResource>> {
            let mut nodes = Vec::new();
            if let Some(mode) = mode {
                nodes.push(CausalityTree::leaf(
                    CausalityMeta::requires(vec!["file".into()]),
                    FileResource::Mode {
                        path: path.clone(),
                        mode,
                        sudo,
                    },
                ));
            }
            if let Some(user) = user {
                nodes.push(CausalityTree::leaf(
                    CausalityMeta::requires(vec!["file".into()]),
                    FileResource::User {
                        path: path.clone(),
                        user,
                        sudo,
                    },
                ));
            }
            if let Some(group) = group {
                nodes.push(CausalityTree::leaf(
                    CausalityMeta::requires(vec!["file".into()]),
                    FileResource::Group {
                        path: path.clone(),
                        group,
                        sudo,
                    },
                ));
            }
            nodes
        }

        match params {
            FileParams::Sourced {
                source,
                source_span: _,
                path,
                mode,
                user,
                group,
                sudo,
            } => {
                let mut nodes = vec![CausalityTree::leaf(
                    CausalityMeta::id("file".into()),
                    FileResource::Sourced {
                        source,
                        path: path.clone(),
                        // Real value set by `ResourceParams::resources`,
                        // which knows the secrets dir; leaving false here
                        // keeps `File` itself secrets-agnostic.
                        is_secret: false,
                        mode: None,
                        owner: FileOwner::default(),
                        sudo,
                    },
                )];
                nodes.extend(permission_atoms(&path, mode, user, group, sudo));
                nodes
            }

            FileParams::Linked {
                source,
                source_span: _,
                path,
                sudo,
            } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                FileResource::Linked { source, path, sudo },
            )],

            FileParams::Present {
                path,
                mode,
                user,
                group,
                sudo,
            } => {
                let mut nodes = vec![CausalityTree::leaf(
                    CausalityMeta::id("file".into()),
                    FileResource::Present {
                        path: path.clone(),
                        mode: None,
                        owner: FileOwner::default(),
                        sudo,
                    },
                )];
                nodes.extend(permission_atoms(&path, mode, user, group, sudo));
                nodes
            }

            FileParams::Absent { path, sudo } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                FileResource::Absent { path, sudo },
            )],
        }
    }

    /// A file applies offline as on a live machine, but one that holds a
    /// secret: a secret is decrypted with the machine's own key, which a
    /// root has none of, and its plaintext would be in every machine made
    /// from the root.
    fn offline(resource: &Self::Resource) -> Offline {
        match resource {
            FileResource::Secret { .. } => Offline::PlanError,
            _ => Offline::AsLive,
        }
    }

    /// A file's content comes from the plan and its project.
    fn fetch(_resource: &Self::Resource) -> crate::Fetch {
        crate::Fetch::Nothing
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: nothing at the path, which `NotLinked` says for
        // a link. A mode, a user and a group are aspects of a file, and
        // are never made.
        let nothing_there = matches!(
            state,
            FileState::NotSourced { current: None, .. }
                | FileState::Absent
                | FileState::NotLinked {
                    nothing_there: true
                }
        );
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A file lusid made is deleted where it is as lusid last wrote it:
    /// its undo is the atom that wants nothing at the path where what is
    /// there is what the entry says lusid wrote, reached as the item
    /// reached it. A mode, a user and a group are never made, and have
    /// none.
    ///
    /// A removal never deletes data lusid did not write. So a file a
    /// person edited since, one put by hand at the path of an entry whose
    /// operation never ran, and one whose entry holds nothing of what
    /// lusid wrote, as one of an earlier version does, are each left
    /// ([`WhyLeft`]).
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        if made.key.aspect().is_some() || !made.first.made() {
            return Undo::Wait;
        }
        Undo::Remove(FileResource::Unmade {
            path: FilePath::new(made.key.name()),
            wrote: made.wrote.cloned(),
            sudo: made.sudo,
        })
    }

    /// The removal deletes the one path the key names, and follows no link.
    fn undo_reach() -> UndoReach {
        UndoReach::PathAlone
    }

    fn wrote(resource: &Self::Resource, state: &Self::State) -> Option<Wrote> {
        resource.wrote(state)
    }

    fn left(resource: &Self::Resource, state: &Self::State) -> Option<WhyLeft> {
        resource.left(state)
    }

    /// The file itself, however it is asked to be, has no aspect. `sudo`
    /// is how the file is reached, and no part of what it is.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        use FileResource::*;
        let at = file_key;
        match resource {
            Sourced { path, .. }
            | Linked { path, .. }
            | Secret { path, .. }
            | Present { path, .. }
            | Absent { path, .. }
            | Unmade { path, .. } => at(path),
            Mode { path, .. } => at(path).with_aspect("mode"),
            User { path, .. } => at(path).with_aspect("user"),
            Group { path, .. } => at(path).with_aspect("group"),
        }
    }

    type State = FileState;
    type StateError = FileStateError;

    /// The probe reads the file system itself, and starts a program only
    /// under `sudo: true`: `sudo`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, FileStateError::Probe(error) if error.program_not_found())
    }

    async fn state(
        ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        // `sudo` is propagated into every probe so target paths under
        // restricted parents (e.g. `/etc/sudoers.d/`, which is `0750
        // root:root` on Arch) can still be observed. The `source` side
        // of `Sourced` is always on the operator's filesystem, so reads
        // there never need sudo.
        let state = match resource {
            FileResource::Sourced {
                source,
                path,
                is_secret,
                sudo,
                ..
            } => {
                let source = source.location(ctx.root());
                let source_bytes = probe::read_file_to_bytes(&source, false).await?;
                if !probe::path_exists(path.as_path(), *sudo).await? {
                    FileState::NotSourced {
                        current: None,
                        desired: Content::from_bytes(source_bytes, *is_secret),
                    }
                } else {
                    let path_bytes = probe::read_file_to_bytes(path.as_path(), *sudo).await?;
                    if path_bytes == source_bytes {
                        FileState::Sourced {
                            content: Content::from_bytes(path_bytes, *is_secret),
                        }
                    } else {
                        FileState::NotSourced {
                            current: Some(Content::from_bytes(path_bytes, *is_secret)),
                            desired: Content::from_bytes(source_bytes, *is_secret),
                        }
                    }
                }
            }

            FileResource::Linked { source, path, sudo } => {
                probe_linked_state(&source.location(ctx.root()), path, *sudo).await?
            }

            FileResource::Secret {
                name, path, sudo, ..
            } => {
                // Compare the file's current contents against the
                // decrypted secret plaintext. A missing secret here
                // (e.g. typo in the plan's `name` field) surfaces as
                // `MissingSecret` rather than a silent NotSourced.
                let secret = ctx
                    .secrets()
                    .get(name)
                    .ok_or_else(|| FileStateError::MissingSecret { name: name.clone() })?;
                let secret_bytes = secret.expose_secret().as_bytes();
                let desired = Content::redacted(secret_bytes);
                if !probe::path_exists(path.as_path(), *sudo).await? {
                    FileState::NotSourced {
                        current: None,
                        desired,
                    }
                } else {
                    let path_bytes = probe::read_file_to_bytes(path.as_path(), *sudo).await?;
                    if path_bytes.as_slice() == secret_bytes {
                        FileState::Sourced {
                            content: Content::redacted(&path_bytes),
                        }
                    } else {
                        FileState::NotSourced {
                            current: Some(Content::redacted(&path_bytes)),
                            desired,
                        }
                    }
                }
            }

            FileResource::Present { path, sudo, .. } => {
                if probe::path_exists(path.as_path(), *sudo).await? {
                    FileState::Present
                } else {
                    FileState::Absent
                }
            }

            // The path itself is read, and no link followed: a link at
            // the path is something there, to anywhere or to nowhere, and
            // the remove takes the link and never what it leads to.
            FileResource::Absent { path, sudo } => {
                match probe::probe_symlink(path.as_path(), *sudo).await? {
                    SymlinkTarget::Missing => FileState::Absent,
                    SymlinkTarget::Symlink(_) | SymlinkTarget::NotASymlink => FileState::Present,
                }
            }

            // The path itself is read, as above. A link is as written
            // where lusid wrote a link, wherever it leads now: a link
            // lusid made whose source has gone is still lusid's to
            // remove. Bytes are read only of a regular file, so nothing
            // is read of a directory or of a pipe a person put there,
            // and no further than one byte past what lusid wrote, so a
            // file that has grown since costs no more to read than the
            // one lusid wrote. Where the entry holds nothing of what
            // lusid wrote, nothing of the file is read, and neither is
            // it where the entry says a secret and the driver put no
            // digest in its place ([`FileResource::held_against`]).
            FileResource::Unmade { path, wrote, sudo } => {
                let at = path.as_path();
                let as_written = match (probe::probe_symlink(at, *sudo).await?, wrote) {
                    (SymlinkTarget::Missing, _) => None,
                    // Nothing to hold what is there against.
                    (_, None | Some(Wrote::Secret)) => return Ok(FileState::NothingRecorded),
                    (SymlinkTarget::Symlink(_), wrote) => Some(*wrote == Some(Wrote::Link)),
                    (SymlinkTarget::NotASymlink, Some(wrote @ Wrote::Bytes { len, .. })) => {
                        let regular = probe::kind_of(at, *sudo).await? == PathKind::File;
                        Some(
                            regular
                                && Wrote::bytes(
                                    &probe::read_file_start(at, len.saturating_add(1), *sudo)
                                        .await?,
                                ) == *wrote,
                        )
                    }
                    (SymlinkTarget::NotASymlink, _) => Some(false),
                };
                match as_written {
                    None => FileState::Absent,
                    Some(true) => FileState::Present,
                    Some(false) => FileState::NotAsWritten,
                }
            }

            FileResource::Mode { path, mode, sudo } => {
                if !probe::path_exists(path.as_path(), *sudo).await? {
                    FileState::ModeIncorrect
                } else {
                    let actual_mode = probe::get_mode(path.as_path(), *sudo).await?;
                    let actual_mode = actual_mode & 0o7777;
                    if actual_mode == mode.as_u32() {
                        FileState::ModeCorrect
                    } else {
                        FileState::ModeIncorrect
                    }
                }
            }

            FileResource::User { path, user, sudo } => {
                if !probe::path_exists(path.as_path(), *sudo).await? {
                    FileState::UserIncorrect
                } else {
                    let actual_user = probe::get_owner_user(path.as_path(), *sudo).await?;
                    if actual_user.as_deref() == Some(user.as_str()) {
                        FileState::UserCorrect
                    } else {
                        FileState::UserIncorrect
                    }
                }
            }

            FileResource::Group { path, group, sudo } => {
                if !probe::path_exists(path.as_path(), *sudo).await? {
                    FileState::GroupIncorrect
                } else {
                    let actual_group = probe::get_owner_group(path.as_path(), *sudo).await?;
                    if actual_group.as_deref() == Some(group.as_str()) {
                        FileState::GroupCorrect
                    } else {
                        FileState::GroupIncorrect
                    }
                }
            }
        };

        Ok(state)
    }

    type Change = FileChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (
                FileResource::Sourced {
                    source,
                    path,
                    mode,
                    owner,
                    sudo,
                    ..
                },
                FileState::NotSourced { current, desired },
            ) => Some(FileChange::Write {
                path: path.clone(),
                source: FileSource::Path(source.clone()),
                mode: *mode,
                owner: owner.clone(),
                before: current.clone(),
                after: desired.clone(),
                sudo: *sudo,
            }),

            (FileResource::Sourced { .. }, FileState::Sourced { .. }) => None,

            (FileResource::Linked { source, path, sudo }, FileState::NotLinked { .. }) => {
                Some(FileChange::CreateSymlink {
                    source: source.clone(),
                    path: path.clone(),
                    sudo: *sudo,
                })
            }

            (FileResource::Linked { .. }, FileState::Linked) => None,

            (
                FileResource::Secret {
                    name,
                    path,
                    mode,
                    owner,
                    sudo,
                },
                FileState::NotSourced { current, desired },
            ) => Some(FileChange::Write {
                path: path.clone(),
                source: FileSource::Secret(name.clone()),
                mode: *mode,
                owner: owner.clone(),
                before: current.clone(),
                after: desired.clone(),
                sudo: *sudo,
            }),

            (FileResource::Secret { .. }, FileState::Sourced { .. }) => None,

            (
                FileResource::Present {
                    path,
                    mode,
                    owner,
                    sudo,
                },
                FileState::Absent,
            ) => Some(FileChange::Write {
                path: path.clone(),
                source: FileSource::Contents(Vec::new()),
                mode: *mode,
                owner: owner.clone(),
                before: None,
                after: Content::Bytes(Vec::new()),
                sudo: *sudo,
            }),

            (FileResource::Present { .. }, FileState::Present) => None,

            (FileResource::Absent { path, sudo }, FileState::Present) => Some(FileChange::Remove {
                path: path.clone(),
                sudo: *sudo,
            }),

            (FileResource::Absent { .. }, FileState::Absent) => None,

            (FileResource::Unmade { path, sudo, .. }, FileState::Present) => {
                Some(FileChange::Remove {
                    path: path.clone(),
                    sudo: *sudo,
                })
            }

            (
                FileResource::Unmade { .. },
                FileState::Absent | FileState::NotAsWritten | FileState::NothingRecorded,
            ) => None,

            (FileResource::Mode { path, mode, sudo }, FileState::ModeIncorrect) => {
                Some(FileChange::ChangeMode {
                    path: path.clone(),
                    mode: *mode,
                    sudo: *sudo,
                })
            }

            (FileResource::Mode { .. }, FileState::ModeCorrect) => None,

            (FileResource::User { path, user, sudo }, FileState::UserIncorrect) => {
                Some(FileChange::ChangeOwner {
                    path: path.clone(),
                    user: Some(user.clone()),
                    group: None,
                    sudo: *sudo,
                })
            }

            (FileResource::User { .. }, FileState::UserCorrect) => None,

            (FileResource::Group { path, group, sudo }, FileState::GroupIncorrect) => {
                Some(FileChange::ChangeOwner {
                    path: path.clone(),
                    user: None,
                    group: Some(group.clone()),
                    sudo: *sudo,
                })
            }

            (FileResource::Group { .. }, FileState::GroupCorrect) => None,

            _ => {
                // TODO (mw): Return an error. Which means changing the trait's change method.
                // Or, alternatively, we have separate resources for each case, so there's no
                // possible mismatch.
                panic!("Unexpected case in change method for File resource.")
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let op = match change {
            FileChange::Write {
                path,
                source,
                mode,
                owner,
                before: _,
                after: _,
                sudo,
            } => Operation::File(FileOperation::Write {
                path,
                source,
                mode,
                owner,
                sudo,
            }),
            FileChange::CreateSymlink { source, path, sudo } => {
                Operation::File(FileOperation::CreateSymlink { source, path, sudo })
            }
            FileChange::Remove { path, sudo } => {
                Operation::File(FileOperation::Remove { path, sudo })
            }
            FileChange::ChangeMode { path, mode, sudo } => {
                Operation::File(FileOperation::ChangeMode { path, mode, sudo })
            }
            FileChange::ChangeOwner {
                path,
                user,
                group,
                sudo,
            } => Operation::File(FileOperation::ChangeOwner {
                path,
                user,
                group,
                sudo,
            }),
        };

        vec![CausalityTree::leaf(CausalityMeta::default(), op)]
    }
}

/// Probe `path` for whether it's a symlink with the desired `source` target.
///
/// Comparison is *lexical*: `target` is whatever `readlink(2)` returned,
/// compared as a `PathBuf` against `source`, where this machine holds the
/// source. We deliberately don't canonicalize - `source` is the absolute
/// path the source's name gives here, and any pre-existing symlink
/// that `readlink`s to a different string - even one that resolves to the
/// same inode - should re-create. Otherwise the operator can never see drift
/// between a plan declaring `./foo` and an existing link with a different
/// declaration.
///
/// The link itself is read and never followed, so a link whose target is
/// missing is a link at the path, and not nothing there.
async fn probe_linked_state(
    source: &Path,
    path: &FilePath,
    sudo: bool,
) -> Result<FileState, FileStateError> {
    Ok(match probe::probe_symlink(path.as_path(), sudo).await? {
        SymlinkTarget::Symlink(target) if target == source => FileState::Linked,
        // A link to somewhere else, or something that is no link: the
        // link is made over it.
        SymlinkTarget::Symlink(_) | SymlinkTarget::NotASymlink => FileState::NotLinked {
            nothing_there: false,
        },
        SymlinkTarget::Missing => FileState::NotLinked {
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

    // --- Sourced state probe (byte-equality) ----------------------------

    #[tokio::test]
    async fn sourced_byte_equal_reports_sourced() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        let target = dir.path().join("dest.txt");
        tokio::fs::write(&source, b"hello").await.unwrap();
        tokio::fs::write(&target, b"hello").await.unwrap();

        let resource = FileResource::Sourced {
            mode: None,
            owner: Default::default(),
            source: SourceName::within(dir.path(), &source),
            path: file_path(&target),
            is_secret: false,
            sudo: false,
        };
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();
        let state = File::state(&mut ctx, &resource).await.unwrap();
        match state {
            FileState::Sourced {
                content: Content::Bytes(bytes),
            } => assert_eq!(bytes, b"hello"),
            other => panic!("expected Sourced(Bytes), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn sourced_byte_diff_reports_not_sourced() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        let target = dir.path().join("dest.txt");
        tokio::fs::write(&source, b"new").await.unwrap();
        tokio::fs::write(&target, b"old").await.unwrap();

        let resource = FileResource::Sourced {
            mode: None,
            owner: Default::default(),
            source: SourceName::within(dir.path(), &source),
            path: file_path(&target),
            is_secret: false,
            sudo: false,
        };
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();
        let state = File::state(&mut ctx, &resource).await.unwrap();
        match state {
            FileState::NotSourced {
                current: Some(Content::Bytes(c)),
                desired: Content::Bytes(d),
            } => {
                assert_eq!(c, b"old");
                assert_eq!(d, b"new");
            }
            other => panic!("expected NotSourced(Bytes, Bytes), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn sourced_missing_path_reports_not_sourced() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        tokio::fs::write(&source, b"x").await.unwrap();
        let target = dir.path().join("dest.txt");

        let resource = FileResource::Sourced {
            mode: None,
            owner: Default::default(),
            source: SourceName::within(dir.path(), &source),
            path: file_path(&target),
            is_secret: false,
            sudo: false,
        };
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();
        let state = File::state(&mut ctx, &resource).await.unwrap();
        match state {
            FileState::NotSourced {
                current: None,
                desired: Content::Bytes(d),
            } => assert_eq!(d, b"x"),
            other => panic!("expected NotSourced(None, Bytes), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn sourced_with_is_secret_redacts_content() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        let target = dir.path().join("dest.txt");
        tokio::fs::write(&source, b"super-secret").await.unwrap();

        let resource = FileResource::Sourced {
            mode: None,
            owner: Default::default(),
            source: SourceName::within(dir.path(), &source),
            path: file_path(&target),
            is_secret: true,
            sudo: false,
        };
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();
        let state = File::state(&mut ctx, &resource).await.unwrap();
        match state {
            FileState::NotSourced {
                current: None,
                desired: Content::Redacted { len },
            } => {
                assert_eq!(len, "super-secret".len());
            }
            other => panic!("expected NotSourced with Redacted desired, got {other:?}"),
        }
    }

    // --- Linked state probe (lexical-symlink-target) --------------------

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn linked_correct_symlink_reports_linked() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        tokio::fs::write(&source, b"x").await.unwrap();
        let target = dir.path().join("link.txt");
        tokio::fs::symlink(&source, &target).await.unwrap();

        let state = probe_linked_state(&source, &file_path(&target), false)
            .await
            .unwrap();
        assert!(matches!(state, FileState::Linked));
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn linked_wrong_symlink_target_reports_not_linked() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        let other = dir.path().join("other.txt");
        tokio::fs::write(&source, b"x").await.unwrap();
        tokio::fs::write(&other, b"y").await.unwrap();
        let target = dir.path().join("link.txt");
        tokio::fs::symlink(&other, &target).await.unwrap();

        let state = probe_linked_state(&source, &file_path(&target), false)
            .await
            .unwrap();
        assert!(matches!(
            state,
            FileState::NotLinked {
                nothing_there: false
            }
        ));
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_probe_of_a_link_tells_a_missing_path_from_one_that_holds_something() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("src.txt");
        tokio::fs::write(&source, b"x").await.unwrap();
        let nothing_there = |state: FileState| match state {
            FileState::NotLinked { nothing_there } => nothing_there,
            other => panic!("expected NotLinked, got {other:?}"),
        };

        let missing = dir.path().join("missing.txt");
        let state = probe_linked_state(&source, &file_path(&missing), false)
            .await
            .unwrap();
        assert!(nothing_there(state), "a missing path");

        let file = dir.path().join("regular.txt");
        tokio::fs::write(&file, b"x").await.unwrap();
        let state = probe_linked_state(&source, &file_path(&file), false)
            .await
            .unwrap();
        assert!(!nothing_there(state), "a file");

        let directory = dir.path().join("dir");
        tokio::fs::create_dir(&directory).await.unwrap();
        let state = probe_linked_state(&source, &file_path(&directory), false)
            .await
            .unwrap();
        assert!(!nothing_there(state), "a directory");

        // A link whose target is missing is a link at the path: the
        // probe reads the link itself and follows none.
        let leads_nowhere = dir.path().join("leads-nowhere.txt");
        tokio::fs::symlink(dir.path().join("gone.txt"), &leads_nowhere)
            .await
            .unwrap();
        let state = probe_linked_state(&source, &file_path(&leads_nowhere), false)
            .await
            .unwrap();
        assert!(!nothing_there(state), "a link whose target is missing");

        // The wanted link, though its own target is missing, is linked.
        let gone_source = dir.path().join("gone-source.txt");
        let wanted = dir.path().join("wanted.txt");
        tokio::fs::symlink(&gone_source, &wanted).await.unwrap();
        let state = probe_linked_state(&gone_source, &file_path(&wanted), false)
            .await
            .unwrap();
        assert!(matches!(state, FileState::Linked));
    }

    // --- Change-emission table -----------------------------------------

    #[test]
    fn change_for_sourced_not_sourced_writes_path_source() {
        let resource = FileResource::Sourced {
            mode: None,
            owner: Default::default(),
            source: SourceName::Outside("/host/src.txt".into()),
            path: FilePath::new("/target/dest.txt"),
            is_secret: false,
            sudo: false,
        };
        let change = File::change(
            &resource,
            &FileState::NotSourced {
                current: None,
                desired: Content::Bytes(b"hello".to_vec()),
            },
        )
        .expect("some change");
        match change {
            FileChange::Write {
                path,
                source: FileSource::Path(s),
                before,
                after,
                mode: _,
                owner: _,
                sudo: _,
            } => {
                assert_eq!(path.as_path(), std::path::Path::new("/target/dest.txt"));
                assert_eq!(s, SourceName::Outside("/host/src.txt".into()));
                assert!(before.is_none());
                assert!(matches!(after, Content::Bytes(b) if b == b"hello"));
            }
            other => panic!("expected Write{{Path}}, got {other:?}"),
        }
    }

    #[test]
    fn change_for_linked_not_linked_emits_create_symlink() {
        let resource = FileResource::Linked {
            source: SourceName::Outside("/host/src.txt".into()),
            path: FilePath::new("/target/dest.txt"),
            sudo: false,
        };
        // The link is made the same way over either.
        for nothing_there in [true, false] {
            let state = FileState::NotLinked { nothing_there };
            match File::change(&resource, &state).expect("some change") {
                FileChange::CreateSymlink {
                    source,
                    path,
                    sudo: _,
                } => {
                    assert_eq!(source, SourceName::Outside("/host/src.txt".into()));
                    assert_eq!(path.as_path(), std::path::Path::new("/target/dest.txt"));
                }
                other => panic!("expected CreateSymlink, got {other:?}"),
            }
        }
    }
}

#[cfg(test)]
mod serde_tests {
    use super::*;

    /// Nothing of a redacted content is worked out from its bytes, so
    /// two secrets of one length are written alike, and what is written
    /// is the length alone.
    #[test]
    fn a_redacted_content_holds_its_length_and_nothing_of_its_bytes() {
        let redacted = Content::redacted(b"pin4827");

        assert_eq!(redacted, Content::redacted(b"pin9310"));
        assert_ne!(redacted, Content::redacted(b"pin48271"));
        assert_eq!(
            serde_json::to_value(&redacted).unwrap(),
            serde_json::json!({ "Redacted": { "len": 7 } })
        );
        assert_eq!(redacted.to_string(), "Redacted(7 bytes)");
    }

    #[test]
    fn content_bytes_round_trip_through_base64() {
        let original = Content::Bytes(vec![0, 1, 2, 0xff, 0xfe]);
        let json = serde_json::to_string(&original).unwrap();
        // Encoded as base64 string, not a JSON array.
        assert!(json.contains('"'), "expected base64 string, got {json}");
        let back: Content = serde_json::from_str(&json).unwrap();
        assert_eq!(original, back);
    }

    #[test]
    fn wire_payload_redacts_plaintext_for_secret_state() {
        // FileState carrying a redacted Content must not include the
        // plaintext anywhere in its JSON representation - the whole point
        // of redaction is that operator terminal scrollback never sees it.
        let plaintext = "the-password-is-hunter2";
        let not_sourced = FileState::NotSourced {
            current: Some(Content::redacted(plaintext.as_bytes())),
            desired: Content::redacted(plaintext.as_bytes()),
        };
        let json = serde_json::to_string(&not_sourced).unwrap();
        assert!(
            !json.contains(plaintext),
            "plaintext leaked into NotSourced wire payload: {json}"
        );

        let sourced = FileState::Sourced {
            content: Content::redacted(plaintext.as_bytes()),
        };
        let json = serde_json::to_string(&sourced).unwrap();
        assert!(
            !json.contains(plaintext),
            "plaintext leaked into Sourced wire payload: {json}"
        );
    }

    #[test]
    fn wire_payload_redacts_plaintext_for_secret_change() {
        let plaintext = "topsecret-api-key-value";
        let change = FileChange::Write {
            mode: None,
            owner: Default::default(),
            path: FilePath::new("/etc/secret"),
            source: FileSource::Secret("api-key".into()),
            before: Some(Content::redacted(plaintext.as_bytes())),
            after: Content::redacted(plaintext.as_bytes()),
            sudo: false,
        };
        let json = serde_json::to_string(&change).unwrap();
        assert!(
            !json.contains(plaintext),
            "plaintext leaked into wire payload: {json}"
        );
    }

    // Rests on a path that starts with `/` being absolute on the machine
    // lusid runs on, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn is_secret_source_matches_prefix() {
        let root = Path::new("/proj");
        let secrets_dir = Path::new("/proj/secrets");
        let named = |location: &str| SourceName::within(root, Path::new(location));
        assert!(is_secret_source(
            &named("/proj/secrets/api.txt"),
            root,
            secrets_dir
        ));
        assert!(is_secret_source(
            &named("/proj/secrets/nested/api.txt"),
            root,
            secrets_dir
        ));
        assert!(!is_secret_source(
            &named("/proj/other/api.txt"),
            root,
            secrets_dir
        ));
        // Non-absolute secrets_dir short-circuits to false.
        assert!(!is_secret_source(
            &named("/proj/secrets/api.txt"),
            root,
            Path::new("relative/secrets"),
        ));
    }

    // Rests on a path that starts with `/` being absolute on the machine
    // lusid runs on, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_source_under_the_secrets_directory_is_marked_wherever_the_project_stands() {
        let secret = SourceName::InProject("secrets/api.txt".into());
        for root in ["/proj", "/stage/runs/a/project"] {
            let root = Path::new(root);
            assert!(is_secret_source(&secret, root, &root.join("secrets")));
        }
        // A secrets directory outside the project marks a source there.
        let outside = SourceName::Outside("/keys/api.txt".into());
        assert!(is_secret_source(
            &outside,
            Path::new("/proj"),
            Path::new("/keys")
        ));
        assert!(!is_secret_source(
            &secret,
            Path::new("/proj"),
            Path::new("/keys")
        ));
    }
}

#[cfg(test)]
mod sudo_tests {
    use super::*;

    fn host_path(s: &str) -> FilePath {
        FilePath::new(s.to_string())
    }

    /// `sudo: true` on a `Sourced` resource propagates into every emitted
    /// atom - including the Mode/User/Group sub-atoms. This is load-bearing:
    /// if the parent write runs as root but the follow-up chmod/chown run
    /// as the calling user, those would EACCES against the now-root-owned
    /// path. The invariant is "all-sudo or no-sudo within one resource".
    #[test]
    fn sourced_with_sudo_propagates_to_all_sub_atoms() {
        let params = FileParams::Sourced {
            source: SourceName::Outside("/host/src".into()),
            source_span: Span::new(rimu::SourceId::empty(), 0, 0),
            path: host_path("/etc/foo"),
            mode: Some(FileMode::new(0o644)),
            user: Some(FileUser::new("root")),
            group: Some(FileGroup::new("root")),
            sudo: true,
        };
        let trees = File::resources(params);
        // Sourced + Mode + User + Group = 4 atoms.
        assert_eq!(trees.len(), 4);
        for tree in &trees {
            let resource = match tree {
                CausalityTree::Leaf { node, .. } => node,
                _ => panic!("expected leaf"),
            };
            let sudo = match resource {
                FileResource::Sourced { sudo, .. } => *sudo,
                FileResource::Mode { sudo, .. } => *sudo,
                FileResource::User { sudo, .. } => *sudo,
                FileResource::Group { sudo, .. } => *sudo,
                other => panic!("unexpected variant: {other:?}"),
            };
            assert!(sudo, "every atom under sudo:true should carry sudo:true");
        }
    }

    /// Mirror of the above: no-sudo stays no-sudo. Pins the default-false
    /// path so a serde misconfiguration that flipped the default would be
    /// caught.
    #[test]
    fn sourced_without_sudo_leaves_every_sub_atom_at_false() {
        let params = FileParams::Sourced {
            source: SourceName::Outside("/host/src".into()),
            source_span: Span::new(rimu::SourceId::empty(), 0, 0),
            path: host_path("/home/me/foo"),
            mode: Some(FileMode::new(0o644)),
            user: None,
            group: None,
            sudo: false,
        };
        let trees = File::resources(params);
        for tree in &trees {
            let resource = match tree {
                CausalityTree::Leaf { node, .. } => node,
                _ => panic!("expected leaf"),
            };
            let sudo = match resource {
                FileResource::Sourced { sudo, .. } => *sudo,
                FileResource::Mode { sudo, .. } => *sudo,
                other => panic!("unexpected variant: {other:?}"),
            };
            assert!(!sudo);
        }
    }

    #[test]
    fn change_propagates_sudo_from_sourced_resource() {
        let resource = FileResource::Sourced {
            mode: None,
            owner: Default::default(),
            source: SourceName::Outside("/host/src".into()),
            path: host_path("/etc/foo"),
            is_secret: false,
            sudo: true,
        };
        let state = FileState::NotSourced {
            current: None,
            desired: Content::Bytes(b"hi".to_vec()),
        };
        let change = File::change(&resource, &state).expect("Some change");
        match change {
            FileChange::Write { sudo, .. } => assert!(sudo, "Write should carry sudo:true"),
            other => panic!("expected Write, got {other:?}"),
        }
    }

    #[test]
    fn operations_propagates_sudo_into_file_operation() {
        let change = FileChange::Write {
            mode: None,
            owner: Default::default(),
            path: host_path("/etc/foo"),
            source: FileSource::Contents(b"hi".to_vec()),
            before: None,
            after: Content::Bytes(b"hi".to_vec()),
            sudo: true,
        };
        let ops = File::operations(change);
        assert_eq!(ops.len(), 1);
        let op = match &ops[0] {
            CausalityTree::Leaf { node, .. } => node,
            _ => panic!("expected leaf"),
        };
        match op {
            Operation::File(FileOperation::Write { sudo, .. }) => {
                assert!(*sudo, "FileOperation::Write should carry sudo:true")
            }
            other => panic!("expected File(Write), got {other:?}"),
        }
    }

    /// Each atom that writes a file: sourced, a secret, and present.
    fn atoms_that_write(path: &str) -> Vec<FileResource> {
        vec![
            FileResource::Sourced {
                source: SourceName::Outside("/host/src".into()),
                path: host_path(path),
                is_secret: false,
                mode: None,
                owner: Default::default(),
                sudo: false,
            },
            FileResource::Secret {
                name: "api-key".into(),
                path: host_path(path),
                mode: None,
                owner: Default::default(),
                sudo: false,
            },
            FileResource::Present {
                path: host_path(path),
                mode: None,
                owner: Default::default(),
                sudo: false,
            },
        ]
    }

    /// The operation an atom's change makes for a file that is not there.
    fn write_of_a_new_file(resource: &FileResource) -> FileOperation {
        let state = match resource {
            FileResource::Present { .. } => FileState::Absent,
            _ => FileState::NotSourced {
                current: None,
                desired: Content::Bytes(Vec::new()),
            },
        };
        let change = File::change(resource, &state).expect("a file that is not there is written");
        match File::operations(change).remove(0) {
            CausalityTree::Leaf {
                node: Operation::File(operation),
                ..
            } => operation,
            other => panic!("expected one file operation, got {other:?}"),
        }
    }

    #[test]
    fn an_atom_that_writes_a_file_writes_it_with_what_it_was_told_and_with_nothing_untold() {
        let owner = FileOwner {
            user: Some(FileUser::new("www")),
            group: Some(FileGroup::new("adm")),
        };
        for resource in atoms_that_write("/etc/foo") {
            let untold = write_of_a_new_file(&resource);
            let FileOperation::Write {
                mode: None,
                owner: untold_owner,
                ..
            } = untold
            else {
                panic!("expected a write at no mode, got {untold:?}");
            };
            assert_eq!(untold_owner, FileOwner::default());

            let told = resource
                .told(FileAspect::Mode(FileMode::new(0o600)))
                .told(FileAspect::User(FileUser::new("www")))
                .told(FileAspect::Group(FileGroup::new("adm")));
            let told = write_of_a_new_file(&told);
            let FileOperation::Write {
                mode,
                owner: told_owner,
                ..
            } = told
            else {
                panic!("expected a write, got {told:?}");
            };
            assert_eq!(mode, Some(FileMode::new(0o600)));
            assert_eq!(told_owner, owner);
        }
    }

    #[test]
    fn the_atoms_of_a_file_s_aspects_name_the_atom_that_writes_it_and_no_other_atom_tells_one() {
        let path = host_path("/etc/foo");
        let aspects = [
            FileResource::Mode {
                path: path.clone(),
                mode: FileMode::new(0o600),
                sudo: false,
            },
            FileResource::User {
                path: path.clone(),
                user: FileUser::new("www"),
                sudo: false,
            },
            FileResource::Group {
                path: path.clone(),
                group: FileGroup::new("adm"),
                sudo: false,
            },
        ];
        let asked = [
            FileAspect::Mode(FileMode::new(0o600)),
            FileAspect::User(FileUser::new("www")),
            FileAspect::Group(FileGroup::new("adm")),
        ];

        let others = [
            FileAspect::Mode(FileMode::new(0o644)),
            FileAspect::User(FileUser::new("other")),
            FileAspect::Group(FileGroup::new("other")),
        ];

        for (atom, asked) in aspects.iter().zip(asked) {
            let (writer, told) = atom
                .aspect_of_its_file()
                .expect("an aspect's atom tells it");
            assert_eq!(told, asked);
            for resource in atoms_that_write("/etc/foo") {
                assert_eq!(File::key(&resource, &""), writer);
            }
            // An atom that writes no file is as it was, whatever it is told.
            for other in others.iter().cloned() {
                assert_eq!(atom.clone().told(other), *atom);
            }
        }
        for resource in atoms_that_write("/etc/foo") {
            assert_eq!(resource.aspect_of_its_file(), None);
        }
    }

    /// `serde(default)` on `sudo` lets older payloads (pre-sudo wire) round-
    /// trip through the new types as `sudo: false`. Pins the back-compat
    /// contract for at least one variant of `FileResource` and `FileChange`;
    /// the contract is the same on every other variant by construction.
    #[test]
    fn file_resource_back_compat_deserializes_missing_sudo_to_false() {
        let json = r#"{"Sourced":{"source":{"Outside":"/h"},"path":"/t","is_secret":false}}"#;
        let resource: FileResource = serde_json::from_str(json).expect("parse old payload");
        match resource {
            FileResource::Sourced { sudo, .. } => assert!(!sudo),
            other => panic!("expected Sourced, got {other:?}"),
        }
    }

    #[test]
    fn file_change_back_compat_deserializes_missing_sudo_to_false() {
        let json = r#"{"CreateSymlink":{"source":{"Outside":"/h"},"path":"/t"}}"#;
        let change: FileChange = serde_json::from_str(json).expect("parse old payload");
        match change {
            FileChange::CreateSymlink { sudo, .. } => assert!(!sudo),
            other => panic!("expected CreateSymlink, got {other:?}"),
        }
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
    fn a_file_atom_s_key_is_its_location_and_its_aspect() {
        let path = || FilePath::new("/etc/nftables.conf");
        let sourced = FileParams::Sourced {
            source: SourceName::Outside("/plan/nftables.conf".into()),
            source_span: span(),
            path: path(),
            mode: Some(FileMode::new(0o644)),
            user: Some(FileUser::new("root")),
            group: Some(FileGroup::new("root")),
            sudo: true,
        };
        assert_eq!(
            written_keys::<File>(sourced),
            [
                "file:/etc/nftables.conf",
                "file.mode:/etc/nftables.conf",
                "file.user:/etc/nftables.conf",
                "file.group:/etc/nftables.conf",
            ]
        );

        let present = FileParams::Present {
            path: path(),
            mode: None,
            user: None,
            group: Some(FileGroup::new("root")),
            sudo: false,
        };
        assert_eq!(
            written_keys::<File>(present),
            ["file:/etc/nftables.conf", "file.group:/etc/nftables.conf"]
        );

        let linked = FileParams::Linked {
            source: SourceName::Outside("/plan/nftables.conf".into()),
            source_span: span(),
            path: path(),
            sudo: false,
        };
        assert_eq!(written_keys::<File>(linked), ["file:/etc/nftables.conf"]);

        let absent = FileParams::Absent {
            path: path(),
            sudo: false,
        };
        assert_eq!(written_keys::<File>(absent), ["file:/etc/nftables.conf"]);
    }

    #[test]
    fn two_file_atoms_of_one_key_agree_on_one_state_one_source_one_value_and_one_sudo() {
        let path = || FilePath::new("/etc/nftables.conf");
        let sourced = |source: &str, mode, sudo| {
            ResourceParams::File(FileParams::Sourced {
                source: SourceName::Outside(source.into()),
                source_span: span(),
                path: path(),
                mode: Some(FileMode::new(mode)),
                user: None,
                group: None,
                sudo,
            })
        };
        let plain = || sourced("/plan/nftables.conf", 0o644, false);
        let content = "file:/etc/nftables.conf";
        let mode = "file.mode:/etc/nftables.conf";

        assert_eq!(
            agreement(plain(), plain()),
            [format!("{content} agrees"), format!("{mode} agrees")]
        );
        // Two sources are two wants, whatever bytes the two hold: the atom
        // holds where its content comes from, and reads nothing of it.
        assert_eq!(
            agreement(plain(), sourced("/plan/other.conf", 0o644, false)),
            [format!("{content} differs"), format!("{mode} agrees")]
        );
        // A source is compared as it is spelled.
        assert_eq!(
            agreement(plain(), sourced("/plan/./nftables.conf", 0o644, false)),
            [format!("{content} differs"), format!("{mode} agrees")]
        );
        // Each aspect is an atom of its own, so only the one that is asked
        // two ways differs.
        assert_eq!(
            agreement(plain(), sourced("/plan/nftables.conf", 0o600, false)),
            [format!("{content} agrees"), format!("{mode} differs")]
        );
        // `sudo` is how each atom is reached, and two ways are no one way.
        assert_eq!(
            agreement(plain(), sourced("/plan/nftables.conf", 0o644, true)),
            [format!("{content} differs"), format!("{mode} differs")]
        );

        // Another state is another want, where the two could both hold too.
        let present = ResourceParams::File(FileParams::Present {
            path: path(),
            mode: None,
            user: None,
            group: None,
            sudo: false,
        });
        let linked = ResourceParams::File(FileParams::Linked {
            source: SourceName::Outside("/plan/nftables.conf".into()),
            source_span: span(),
            path: path(),
            sudo: false,
        });
        assert_eq!(agreement(plain(), present), [format!("{content} differs")]);
        assert_eq!(agreement(plain(), linked), [format!("{content} differs")]);
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_file_atom_under_sudo_cannot_be_probed_yet_where_sudo_is_not_there() {
        cannot_probe_yet_without_its_program(|error| {
            File::cannot_probe_yet(&ProbeError::from(error).into())
        })
        .await;
    }

    #[test]
    fn a_file_atom_applies_offline_as_on_a_live_machine() {
        let path = || FilePath::new("/etc/nftables.conf");
        let sourced = FileParams::Sourced {
            source: SourceName::Outside("/plan/nftables.conf".into()),
            source_span: rimu::Span::new(rimu::SourceId::empty(), 0, 0),
            path: path(),
            mode: Some(FileMode::new(0o644)),
            user: None,
            group: None,
            sudo: true,
        };
        assert_eq!(
            crate::key::offline_answers::<File>(sourced),
            [Offline::AsLive, Offline::AsLive]
        );
        let absent = FileParams::Absent {
            path: path(),
            sudo: false,
        };
        assert_eq!(
            crate::key::offline_answers::<File>(absent),
            [Offline::AsLive]
        );
    }

    #[test]
    fn a_file_atom_fetches_nothing() {
        let sourced = FileParams::Sourced {
            source: SourceName::Outside("/plan/nftables.conf".into()),
            source_span: rimu::Span::new(rimu::SourceId::empty(), 0, 0),
            path: FilePath::new("/etc/nftables.conf"),
            mode: Some(FileMode::new(0o644)),
            user: None,
            group: None,
            sudo: true,
        };
        assert_eq!(
            crate::key::fetch_answers::<File>(sourced),
            [crate::Fetch::Nothing, crate::Fetch::Nothing]
        );
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    fn path() -> FilePath {
        FilePath::new("/etc/motd")
    }

    fn sourced() -> FileResource {
        FileResource::Sourced {
            source: SourceName::Outside("/plan/motd".into()),
            path: path(),
            is_secret: false,
            mode: None,
            owner: FileOwner::default(),
            sudo: false,
        }
    }

    fn differs(current: Option<&[u8]>) -> FileState {
        FileState::NotSourced {
            current: current.map(|bytes| Content::Bytes(bytes.to_vec())),
            desired: Content::Bytes(b"new".to_vec()),
        }
    }

    #[test]
    fn a_file_that_is_not_there_reads_as_made() {
        assert_eq!(
            File::first(&sourced(), &differs(None)),
            First::Thing(Did::Made)
        );
        let present = FileResource::Present {
            path: path(),
            mode: None,
            owner: FileOwner::default(),
            sudo: false,
        };
        assert_eq!(
            File::first(&present, &FileState::Absent),
            First::Thing(Did::Made)
        );
        assert_eq!(
            File::first(&present, &FileState::Present),
            First::Thing(Did::Found)
        );
    }

    #[test]
    fn a_file_that_differed_reads_as_changed_and_one_already_as_wanted_as_found() {
        assert_eq!(
            File::first(&sourced(), &differs(Some(b"old"))),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            File::first(
                &sourced(),
                &FileState::Sourced {
                    content: Content::Bytes(b"new".to_vec())
                }
            ),
            First::Thing(Did::Found)
        );
    }

    /// Made where the path held nothing, changed where it held a file, a
    /// directory or a link to somewhere else, which the probe folds into
    /// one state, and found where it was the wanted link.
    #[test]
    fn a_link_at_a_path_that_held_nothing_reads_as_made_and_over_something_as_changed() {
        let linked = FileResource::Linked {
            source: SourceName::Outside("/plan/motd".into()),
            path: path(),
            sudo: false,
        };
        assert_eq!(
            File::first(
                &linked,
                &FileState::NotLinked {
                    nothing_there: true
                }
            ),
            First::Thing(Did::Made)
        );
        assert_eq!(
            File::first(
                &linked,
                &FileState::NotLinked {
                    nothing_there: false
                }
            ),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            File::first(&linked, &FileState::Linked),
            First::Thing(Did::Found)
        );
    }

    #[test]
    fn a_file_wanted_gone_reads_as_changed_where_it_was_there_and_never_as_made() {
        let absent = FileResource::Absent {
            path: path(),
            sudo: false,
        };
        assert_eq!(
            File::first(&absent, &FileState::Present),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            File::first(&absent, &FileState::Absent),
            First::Thing(Did::Found)
        );
    }

    /// The undo of a file lusid made is the atom that wants nothing at
    /// its path where what is there is what the entry says lusid wrote,
    /// reached under `sudo` where the entry says so, and its change is a
    /// remove. A file lusid found or changed, and a mode, a user and a
    /// group, have none.
    #[test]
    fn the_undo_of_a_file_lusid_made_is_the_atom_that_wants_it_gone_where_it_is_as_the_entry_says_lusid_wrote_it_and_no_other_reading_or_aspect_has_one()
     {
        let key = file_key(&path());
        let wrote = Wrote::bytes(b"as lusid wrote it");
        let made = |key: &AtomKey, sudo: bool, did: Did, wrote: Option<&Wrote>| {
            let first = First::Thing(did);
            File::undo(&Made {
                key,
                sudo,
                first,
                wrote,
                key_file: None,
                added: &[],
            })
        };
        for sudo in [false, true] {
            let Undo::Remove(undo) = made(&key, sudo, Did::Made, Some(&wrote)) else {
                panic!("a made file is removed");
            };
            let unmade = FileResource::Unmade {
                path: path(),
                wrote: Some(wrote.clone()),
                sudo,
            };
            assert_eq!(undo, unmade);
            assert_eq!(File::key(&undo, &"dropped"), key, "the undo is of the key");
            let change = File::change(&undo, &FileState::Present).expect("a file there is removed");
            assert_eq!(change.kind(), ChangeKind::Removed);
            assert!(File::change(&undo, &FileState::Absent).is_none());
            assert_eq!(undo.left(&FileState::Absent), None);
            // A file that is not as lusid wrote it is left, by no change.
            assert!(File::change(&undo, &FileState::NotAsWritten).is_none());
            assert_eq!(
                undo.left(&FileState::NotAsWritten),
                Some(WhyLeft::NotAsWritten)
            );
        }
        // An entry that holds nothing of what lusid wrote still has its
        // undo, which leaves whatever is there.
        let Undo::Remove(untold) = made(&key, false, Did::Made, None) else {
            panic!("a made file is removed");
        };
        assert!(File::change(&untold, &FileState::NothingRecorded).is_none());
        assert_eq!(
            untold.left(&FileState::NothingRecorded),
            Some(WhyLeft::NothingRecorded)
        );
        assert_eq!(made(&key, false, Did::Changed, Some(&wrote)), Undo::Wait);
        assert_eq!(made(&key, false, Did::Found, Some(&wrote)), Undo::Wait);
        for aspect in ["mode", "user", "group"] {
            let key = key.clone().with_aspect(aspect);
            assert_eq!(made(&key, false, Did::Made, None), Undo::Wait, "{aspect}");
        }
        // By the key's type, for any atom.
        let first = First::Thing(Did::Made);
        let made = |key: &AtomKey| {
            crate::Resource::undo(&Made {
                key,
                sudo: false,
                first,
                wrote: None,
                key_file: None,
                added: &[],
            })
        };
        assert!(matches!(made(&key), Undo::Remove(crate::Resource::File(_))));
        assert_eq!(
            made(&AtomKey::new("no-such-type", "thing")),
            Undo::Wait,
            "no undo is built"
        );
    }

    /// What an apply leaves written: the digest of a `sourced` file's
    /// bytes, whether the probe found them there or not, a link, and no
    /// bytes for a `present` file. Of a secret's content it is that it
    /// is one, and no digest: none reaches a set.
    #[test]
    fn what_lusid_wrote_is_the_digest_of_a_sourced_file_s_bytes_a_link_or_no_bytes_and_of_a_secret_s_content_that_it_is_one()
     {
        let bytes = b"hello\n".to_vec();
        let digest = Wrote::Bytes {
            sha256: "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03".into(),
            len: 6,
        };
        let found = FileState::Sourced {
            content: Content::Bytes(bytes.clone()),
        };
        assert_eq!(sourced().wrote(&found), Some(digest.clone()));
        assert_eq!(sourced().wrote(&differs(None)), Some(Wrote::bytes(b"new")));
        assert_ne!(Wrote::bytes(b"new"), digest);

        let secret_content = FileState::NotSourced {
            current: None,
            desired: Content::redacted(&bytes),
        };
        assert_eq!(sourced().wrote(&secret_content), Some(Wrote::Secret));
        // A file's mode decides nothing: only a secret's content is
        // kept out of the set.
        let told = FileAspect::Mode(FileMode::new(0o440));
        assert_eq!(sourced().told(told).wrote(&found), Some(digest.clone()));
        let secret = FileResource::Secret {
            name: "token".into(),
            path: path(),
            mode: None,
            owner: FileOwner::default(),
            sudo: false,
        };
        assert_eq!(secret.wrote(&secret_content), Some(Wrote::Secret));

        let linked = FileResource::Linked {
            source: SourceName::Outside("/plan/motd".into()),
            path: path(),
            sudo: false,
        };
        assert_eq!(linked.wrote(&FileState::Linked), Some(Wrote::Link));
        let present = FileResource::Present {
            path: path(),
            mode: None,
            owner: FileOwner::default(),
            sudo: false,
        };
        assert_eq!(present.wrote(&FileState::Absent), Some(Wrote::bytes(b"")));
        assert_eq!(
            serde_json::to_string(&[digest, Wrote::Link, Wrote::Secret]).unwrap(),
            r#"[{"bytes":{"sha256":"5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03","len":6}},"link","secret"]"#
        );
    }

    /// The probe of a file's undo reads the path itself, and finds the
    /// file there only where it is what lusid wrote: a regular file of
    /// those bytes, or a link where lusid wrote a link, whatever it leads
    /// to. Anything else at the path is not as written, with nothing of
    /// a directory read.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_probe_of_a_file_s_undo_finds_the_file_there_only_where_it_is_what_lusid_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();
        tokio::fs::write(dir.path().join("file"), b"x")
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("grown"), b"x and more since")
            .await
            .unwrap();
        tokio::fs::create_dir(dir.path().join("dir")).await.unwrap();
        tokio::fs::symlink(dir.path().join("gone"), dir.path().join("dangling"))
            .await
            .unwrap();
        let bytes = |bytes: &[u8]| Some(Wrote::bytes(bytes));
        let cases = [
            ("nothing", bytes(b"x"), "Absent"),
            ("nothing", None, "Absent"),
            ("file", bytes(b"x"), "Present"),
            ("file", bytes(b"y"), "NotAsWritten"),
            ("file", Some(Wrote::Link), "NotAsWritten"),
            ("file", None, "NothingRecorded"),
            // A file that has grown past what lusid wrote, as a log does,
            // is not as written, though it starts with those bytes.
            ("grown", bytes(b"x"), "NotAsWritten"),
            ("grown", bytes(b""), "NotAsWritten"),
            ("grown", bytes(b"x and more since"), "Present"),
            ("dir", bytes(b""), "NotAsWritten"),
            ("dangling", Some(Wrote::Link), "Present"),
            ("dangling", bytes(b"x"), "NotAsWritten"),
            ("dangling", None, "NothingRecorded"),
            // A secret's file with no digest put in the entry's place
            // is read no further than its path.
            ("nothing", Some(Wrote::Secret), "Absent"),
            ("file", Some(Wrote::Secret), "NothingRecorded"),
            ("dangling", Some(Wrote::Secret), "NothingRecorded"),
        ];
        for (name, wrote, found) in cases {
            let undo = FileResource::Unmade {
                path: FilePath::new(dir.path().join(name).to_string_lossy().into_owned()),
                wrote: wrote.clone(),
                sudo: false,
            };
            let state = File::state(&mut ctx, &undo).await.unwrap();
            assert_eq!(state.to_string(), found, "{name}, {wrote:?}");
        }
    }

    /// The undo of a secret's file holds no digest as the core has it,
    /// and takes the one the driver read from beside the set. The digest
    /// is made from the plaintext, by the atom that writes the file, and
    /// by no other atom.
    #[tokio::test]
    async fn the_undo_of_a_secret_s_file_is_held_against_the_digest_made_of_the_secret_s_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = lusid_ctx::Context::create(dir.path()).unwrap();
        tokio::fs::write(dir.path().join("token"), b"pin4827")
            .await
            .unwrap();
        let writes = |is_secret: bool| FileResource::Sourced {
            source: SourceName::InProject("token".into()),
            path: path(),
            is_secret,
            mode: None,
            owner: FileOwner::default(),
            sudo: false,
        };
        let wrote = writes(true).wrote_of_a_secret(&ctx).await.unwrap();
        assert_eq!(wrote, Some(Wrote::bytes(b"pin4827")));
        assert_eq!(writes(false).wrote_of_a_secret(&ctx).await.unwrap(), None);

        let undo = |wrote: Option<Wrote>| FileResource::Unmade {
            path: path(),
            wrote,
            sudo: true,
        };
        let digest = wrote.unwrap();
        assert!(undo(Some(Wrote::Secret)).undoes_a_secret());
        assert_eq!(
            undo(Some(Wrote::Secret)).held_against(digest.clone()),
            undo(Some(digest.clone()))
        );
        // No other undo takes one: its entry says what lusid wrote.
        for other in [None, Some(Wrote::Link), Some(Wrote::bytes(b""))] {
            assert!(!undo(other.clone()).undoes_a_secret());
            assert_eq!(
                undo(other.clone()).held_against(digest.clone()),
                undo(other)
            );
        }
        // Nothing that prints what lusid wrote shows a digest.
        let printed = format!("{:?}", undo(Some(digest.clone())));
        assert!(printed.contains("Bytes { len: 7, .. }"), "{printed}");
    }

    /// The probe of a file a plan wants gone reads the path itself: a
    /// link is something there, whatever it leads to.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_wanted_gone_is_there_where_a_link_whose_target_is_missing_is_at_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = lusid_ctx::Context::create(dir.path()).unwrap();
        let at = |name: &str| FileResource::Absent {
            path: FilePath::new(dir.path().join(name).to_string_lossy().into_owned()),
            sudo: false,
        };
        let state = File::state(&mut ctx, &at("nothing")).await.unwrap();
        assert!(matches!(state, FileState::Absent), "{state:?}");

        tokio::fs::write(dir.path().join("file"), b"x")
            .await
            .unwrap();
        let state = File::state(&mut ctx, &at("file")).await.unwrap();
        assert!(matches!(state, FileState::Present), "{state:?}");

        tokio::fs::symlink(dir.path().join("gone"), dir.path().join("dangling"))
            .await
            .unwrap();
        let state = File::state(&mut ctx, &at("dangling")).await.unwrap();
        assert!(matches!(state, FileState::Present), "{state:?}");
    }

    #[test]
    fn a_mode_a_user_and_a_group_of_a_file_read_as_changed_or_found_and_never_as_made() {
        let sudo = false;
        let mode = FileResource::Mode {
            path: path(),
            mode: FileMode::new(0o644),
            sudo,
        };
        let user = FileResource::User {
            path: path(),
            user: FileUser::new("root"),
            sudo,
        };
        let group = FileResource::Group {
            path: path(),
            group: FileGroup::new("root"),
            sudo,
        };
        for (atom, incorrect, correct) in [
            (mode, FileState::ModeIncorrect, FileState::ModeCorrect),
            (user, FileState::UserIncorrect, FileState::UserCorrect),
            (group, FileState::GroupIncorrect, FileState::GroupCorrect),
        ] {
            assert_eq!(File::first(&atom, &incorrect), First::Thing(Did::Changed));
            assert_eq!(File::first(&atom, &correct), First::Thing(Did::Found));
        }
    }
}
