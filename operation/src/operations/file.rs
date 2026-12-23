use async_trait::async_trait;
use displaydoc::Display as DisplaydocDisplay;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_fs::{self as fs, FsError};
use lusid_params::SourceName;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use std::{
    fmt::{Debug, Display},
    path::{Path, PathBuf},
    pin::Pin,
    time::SystemTime,
};
use thiserror::Error;
use tokio::io::AsyncRead;
use tracing::info;

use crate::sudo::{
    SUDO_DEFAULT_FILE_MODE, SUDO_SECRET_FILE_MODE, UnsafeSudoPath, check_path_under_sudo,
    chown_spec, empty_stderr, empty_stdout, run_sudo_apply, sudo_stage_path,
};
use crate::{Offline, OperationType};

/// Errors from applying a [`FileOperation`]: filesystem I/O, a sudo
/// shell-out, or a missing secret lookup during [`FileSource::Secret`]
/// resolution.
#[derive(Debug, Error, DisplaydocDisplay)]
pub enum FileApplyError {
    /// {0}
    Fs(#[from] FsError),

    /// {0}
    Command(#[from] CommandError),

    // Twin of `lusid_resource::resources::file::FileStateError::MissingSecret`
    // - the state-side fires when a file already exists (contents diffed
    // against the bundle); this apply-side variant is the backstop for
    // new-file writes, where state short-circuited on the missing path
    // without consulting the bundle.
    /// secret {name:?} referenced by file operation was not found in decrypted secrets bundle
    MissingSecret { name: String },

    /// refusing to operate on empty file path under sudo
    EmptyPathUnderSudo,

    /// refusing to operate on '/' under sudo
    RootSlashUnderSudo,
}

impl From<UnsafeSudoPath> for FileApplyError {
    fn from(err: UnsafeSudoPath) -> Self {
        match err {
            UnsafeSudoPath::Empty => FileApplyError::EmptyPathUnderSudo,
            UnsafeSudoPath::RootSlash => FileApplyError::RootSlashUnderSudo,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FileSource {
    Contents(Vec<u8>),

    /// Copy the source of this name into `path` atomically. It is read
    /// where the worker's machine holds it ([`SourceName::location`]).
    Path(SourceName),

    /// Reference to a decrypted secret by name; resolved against
    /// [`Context::secrets`] at apply time so plaintext never lives in the
    /// resource/change/operation tree.
    Secret(String),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FilePath(String);

impl FilePath {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl Display for FilePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FileMode(u32);

impl FileMode {
    pub fn new(value: u32) -> Self {
        Self(value)
    }

    pub fn as_u32(&self) -> u32 {
        self.0
    }
}

impl Display for FileMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:o}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FileUser(String);

impl FileUser {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for FileUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FileGroup(String);

impl FileGroup {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for FileGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The user and the group a file is to belong to, by name, where its item
/// declares them. A part that is `None` is left as the write leaves it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOwner {
    /// The user the file belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<FileUser>,
    /// The group the file belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<FileGroup>,
}

impl FileOwner {
    /// True where neither a user nor a group is named.
    pub fn is_empty(&self) -> bool {
        self.user.is_none() && self.group.is_none()
    }

    /// The names, as a write takes them.
    pub fn as_names(&self) -> fs::Owner<'_> {
        fs::Owner {
            user: self.user.as_ref().map(FileUser::as_str),
            group: self.group.as_ref().map(FileGroup::as_str),
        }
    }
}

impl Display for FileOwner {
    /// `user:group`, as `chown` takes them, with a part that is not named
    /// left empty.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = self.as_names();
        write!(
            f,
            "{}:{}",
            names.user.unwrap_or_default(),
            names.group.unwrap_or_default()
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FileOperation {
    Write {
        path: FilePath,
        source: FileSource,
        /// The mode the file is at once it is written, where its item
        /// declares one, and it is never readable by more than that mode
        /// lets read it. With none, a copy has its source's mode, and
        /// under `sudo` any write the default of its kind.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<FileMode>,
        /// The user and the group the file belongs to once it is written,
        /// where its item declares them. With no `sudo` the file at `path`
        /// is never the writer's first, where the worker may give it away;
        /// under `sudo`, `install` gives the owner once the bytes are in. A
        /// name that names nobody on the machine, or an owner a worker
        /// that is not root may not give, is left to the file's `user` and
        /// `group` atoms, which run after and say why they cannot give it.
        #[serde(default, skip_serializing_if = "FileOwner::is_empty")]
        owner: FileOwner,
        /// When set, the write happens via a user-cache stage file followed by
        /// `sudo -A install`, so target paths under `/etc/`, `/var/`, etc.
        /// land correctly in an apply on this machine (which runs as the
        /// calling user). When false, [`fs::write_file_atomic`] /
        /// [`fs::copy_file_atomic`] write directly as the current user.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Atomically create (or replace) a symlink at `path` targeting `source`.
    /// Emitted by `@resource/file state: "linked"`. Under `sudo`, replaces
    /// atomically by staging the symlink at a sibling temp path and then
    /// `mv -Tf`ing it over the destination - same `rename(2)` guarantee as
    /// the user-mode path.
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

impl FileOperation {
    /// Whether the operation's item is marked `sudo: true`. On Linux and
    /// on macOS such an operation shells out under `sudo`. On Windows it
    /// is this process's own write, as `lusid_fs::tools::starts_a_tool_under_sudo`
    /// says.
    pub fn under_sudo(&self) -> bool {
        match self {
            FileOperation::Write { sudo, .. }
            | FileOperation::CreateSymlink { sudo, .. }
            | FileOperation::Remove { sudo, .. }
            | FileOperation::ChangeMode { sudo, .. }
            | FileOperation::ChangeOwner { sudo, .. } => *sudo,
        }
    }
}

impl Display for FileOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            FileOperation::Write {
                path,
                source,
                mode,
                owner,
                sudo,
            } => {
                write!(f, "{}File::Write(path = {path}, source = ", prefix(*sudo))?;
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
            FileOperation::CreateSymlink { source, path, sudo } => write!(
                f,
                "{}File::CreateSymlink(source = {}, path = {})",
                prefix(*sudo),
                source,
                path
            ),
            FileOperation::Remove { path, sudo } => {
                write!(f, "{}File::Remove(path = {})", prefix(*sudo), path)
            }
            FileOperation::ChangeMode { path, mode, sudo } => {
                write!(
                    f,
                    "{}File::ChangeMode(path = {}, mode = {})",
                    prefix(*sudo),
                    path,
                    mode
                )
            }
            FileOperation::ChangeOwner {
                path,
                user,
                group,
                sudo,
            } => {
                write!(
                    f,
                    "{}File::ChangeOwner(path = {}, user = {:?}, group = {:?})",
                    prefix(*sudo),
                    path,
                    user,
                    group
                )
            }
        }
    }
}

/// Apply-time resolution of a [`FileSource`] for a write:
///
/// - `Bytes` covers inline plan-supplied contents.
/// - `SecretBytes` covers decrypted-secret plaintext. Treated separately
///   so the atomic-write helper can pin mode `0o600` on the temp file
///   from the moment it's `open(2)`'d, where the write is given no mode.
/// - `Copy` covers a path-sourced copy, from where this machine holds the
///   source.
///
/// Resolved up-front so the inner async block doesn't borrow `ctx` (and so
/// secret plaintext lives only as long as the `Vec<u8>` it's copied into).
enum WriteSource {
    Bytes(Vec<u8>),
    SecretBytes(Vec<u8>),
    Copy(PathBuf),
}

/// The mode of a decrypted secret whose write is given none. Matches
/// `lusid_resource::resources::secret::DEFAULT_MODE`. A secret's write is
/// given its mode wherever the run's tree holds the secret's mode atom,
/// which a `secret` item always makes, so this holds for a write made by
/// hand alone: its bytes never sit on disk under umask perms (typically
/// `0o644`), even briefly.
const SECRET_INITIAL_MODE: u32 = 0o600;

#[derive(Debug, Clone)]
pub struct File;

#[async_trait]
impl OperationType for File {
    type Operation = FileOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::AsLive
    }

    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = FileApplyError;

    type ApplyStdout = Pin<Box<dyn AsyncRead + Send + 'static>>;
    type ApplyStderr = Pin<Box<dyn AsyncRead + Send + 'static>>;

    async fn apply(
        ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        match operation.clone() {
            FileOperation::Write {
                path,
                source,
                mode,
                owner,
                sudo,
            } => {
                let mode = mode.map(|mode| mode.as_u32());
                let resolved: WriteSource = match source {
                    FileSource::Contents(bytes) => {
                        info!(
                            sudo,
                            "[file] write contents: {} ({} bytes)",
                            path,
                            bytes.len()
                        );
                        WriteSource::Bytes(bytes)
                    }
                    FileSource::Path(source) => {
                        info!(sudo, "[file] copy file: {} -> {}", source, path);
                        WriteSource::Copy(source.location(ctx.root()))
                    }
                    FileSource::Secret(name) => {
                        info!(sudo, "[file] write secret: {} -> {}", name, path);
                        let secret = ctx
                            .secrets()
                            .get(&name)
                            .ok_or_else(|| FileApplyError::MissingSecret { name: name.clone() })?;
                        WriteSource::SecretBytes(secret.expose_secret().as_bytes().to_vec())
                    }
                };
                if fs::tools::starts_a_tool_under_sudo(sudo) {
                    apply_write_sudo(ctx, path, resolved, mode, &owner).await
                } else {
                    Ok((
                        Box::pin(async move {
                            let path = path.as_path();
                            let owner = owner.as_names();
                            match (resolved, mode) {
                                (
                                    WriteSource::Bytes(bytes) | WriteSource::SecretBytes(bytes),
                                    Some(mode),
                                ) => {
                                    fs::write_file_atomic_at_mode(path, &bytes, mode, owner).await?
                                }
                                (WriteSource::Bytes(bytes), None) => {
                                    fs::write_file_atomic_with_initial_mode(
                                        path, &bytes, None, owner,
                                    )
                                    .await?
                                }
                                (WriteSource::SecretBytes(bytes), None) => {
                                    fs::write_file_atomic_with_initial_mode(
                                        path,
                                        &bytes,
                                        Some(SECRET_INITIAL_MODE),
                                        owner,
                                    )
                                    .await?
                                }
                                (WriteSource::Copy(source), mode) => {
                                    fs::copy_file_atomic_as(&source, path, mode, owner).await?
                                }
                            }
                            Ok(())
                        }),
                        empty_stdout(),
                        empty_stderr(),
                    ))
                }
            }
            FileOperation::CreateSymlink { source, path, sudo } => {
                info!(sudo, "[file] create symlink: {} -> {}", path, source);
                // The link leads to where this machine holds the source.
                let source = source.location(ctx.root());
                if fs::tools::starts_a_tool_under_sudo(sudo) {
                    apply_create_symlink_sudo(source, path).await
                } else {
                    Ok((
                        Box::pin(async move {
                            fs::create_symlink_atomic(&source, path.as_path()).await?;
                            Ok(())
                        }),
                        empty_stdout(),
                        empty_stderr(),
                    ))
                }
            }
            FileOperation::Remove { path, sudo } => {
                info!(sudo, "[file] remove file: {}", path);
                if fs::tools::starts_a_tool_under_sudo(sudo) {
                    apply_remove_sudo(path).await
                } else {
                    Ok((
                        Box::pin(async move {
                            fs::remove_file_or_link(path.as_path()).await?;
                            Ok(())
                        }),
                        empty_stdout(),
                        empty_stderr(),
                    ))
                }
            }
            FileOperation::ChangeMode { path, mode, sudo } => {
                info!(sudo, "[file] change mode: {} -> {}", path, mode);
                if fs::tools::starts_a_tool_under_sudo(sudo) {
                    apply_change_mode_sudo(path, mode).await
                } else {
                    Ok((
                        Box::pin(async move {
                            fs::change_mode(path.as_path(), mode.as_u32()).await?;
                            Ok(())
                        }),
                        empty_stdout(),
                        empty_stderr(),
                    ))
                }
            }
            FileOperation::ChangeOwner {
                path,
                user,
                group,
                sudo,
            } => {
                info!(
                    sudo,
                    "[file] change user: {} -> user {:?} + group {:?}", path, user, group
                );
                if fs::tools::starts_a_tool_under_sudo(sudo) {
                    apply_change_owner_sudo(path, user, group).await
                } else {
                    Ok((
                        Box::pin(async move {
                            fs::change_owner(
                                path.as_path(),
                                user.as_ref().map(|u| u.as_str()),
                                group.as_ref().map(|g| g.as_str()),
                            )
                            .await?;
                            Ok(())
                        }),
                        empty_stdout(),
                        empty_stderr(),
                    ))
                }
            }
        }
    }
}

/// Write `source` to `path` under `sudo`: `install` puts the file there
/// at `mode`, and with none at the default of the source's kind. It gives
/// the file the user and the group of `owner` that name someone here, and
/// leaves a name that names nobody to the file's own atoms, which then
/// fail as `chown` does: `install` refuses such a name and writes nothing.
///
/// Note(cc): `install` writes in place, so `path` names a file that is
/// not whole while the bytes go in. `operation/README.md`, "A file's write
/// and its mode", says what mode that file was seen to be at.
async fn apply_write_sudo(
    ctx: &mut Context,
    path: FilePath,
    source: WriteSource,
    mode: Option<u32>,
    owner: &FileOwner,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), FileApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    FileApplyError,
> {
    check_path_under_sudo(&path)?;
    // The stage is the worker's own copy, in its cache: its mode is its
    // kind's default, whatever mode `path` is to be at.
    let (stage, default_mode, cleanup) = match source {
        WriteSource::Bytes(bytes) => {
            let stage = sudo_stage_path(ctx).await?;
            fs::write_file_atomic_with_initial_mode(
                &stage,
                &bytes,
                Some(SUDO_DEFAULT_FILE_MODE),
                fs::Owner::default(),
            )
            .await?;
            (stage.clone(), SUDO_DEFAULT_FILE_MODE, Some(stage))
        }
        WriteSource::SecretBytes(bytes) => {
            let stage = sudo_stage_path(ctx).await?;
            fs::write_file_atomic_with_initial_mode(
                &stage,
                &bytes,
                Some(SUDO_SECRET_FILE_MODE),
                fs::Owner::default(),
            )
            .await?;
            (stage.clone(), SUDO_SECRET_FILE_MODE, Some(stage))
        }
        WriteSource::Copy(source_path) => (
            // Source is already on the operator's filesystem; `install` reads
            // it directly. No staging needed, no cleanup.
            source_path,
            SUDO_DEFAULT_FILE_MODE,
            None,
        ),
    };

    let mut cmd = Command::new("install");
    cmd.arg("-m")
        .arg(format!("{:o}", mode.unwrap_or(default_mode)));
    let owner = owner.as_names().known().map_err(FsError::from)?;
    if let Some(user) = owner.user {
        cmd.arg("-o").arg(user);
    }
    if let Some(group) = owner.group {
        cmd.arg("-g").arg(group);
    }
    cmd.arg("--").arg(&stage).arg(path.as_path());
    run_sudo_apply(cmd.sudo(), cleanup).await
}

async fn apply_create_symlink_sudo(
    source: PathBuf,
    path: FilePath,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), FileApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    FileApplyError,
> {
    check_path_under_sudo(&path)?;
    // Atomic replace: stage a sibling temp symlink and rename it over the
    // destination, by the script `fs::tools::link_over_script` gives for
    // the system. Both steps run as root via a single `sudo -A sh -c`,
    // since the sibling lives in the root-owned target directory.
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let stage = format!("{}.{}.tmp", path.as_path().display(), nanos);
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(fs::tools::link_over_script().map_err(FsError::from)?)
        .arg(&source)
        .arg(&stage)
        .arg(path.as_path());
    run_sudo_apply(cmd.sudo(), None).await
}

/// File-level `Remove` under sudo. Files are never removed recursively; the
/// caller in `Directory::apply` has its own helper for `rm -rf`. The `/`
/// check is handled up-front by [`check_path_under_sudo`].
async fn apply_remove_sudo(
    path: FilePath,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), FileApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    FileApplyError,
> {
    check_path_under_sudo(&path)?;
    let mut cmd = Command::new("rm");
    cmd.arg("-f").arg("--").arg(path.as_path());
    run_sudo_apply(cmd.sudo(), None).await
}

async fn apply_change_mode_sudo(
    path: FilePath,
    mode: FileMode,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), FileApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    FileApplyError,
> {
    check_path_under_sudo(&path)?;
    // `chmod` interprets numeric args as octal; emit the octal digits
    // without an `0o` prefix so it's unambiguous to busybox and coreutils
    // alike.
    let mode_str = format!("{:o}", mode.as_u32());
    let mut cmd = Command::new("chmod");
    cmd.arg(&mode_str).arg("--").arg(path.as_path());
    run_sudo_apply(cmd.sudo(), None).await
}

async fn apply_change_owner_sudo(
    path: FilePath,
    user: Option<FileUser>,
    group: Option<FileGroup>,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), FileApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    FileApplyError,
> {
    check_path_under_sudo(&path)?;
    let spec = chown_spec(user.as_ref(), group.as_ref());
    let mut cmd = Command::new("chown");
    cmd.arg(&spec).arg("--").arg(path.as_path());
    run_sudo_apply(cmd.sudo(), None).await
}

#[cfg(test)]
mod sudo_tests {
    use super::*;

    // `chown_spec` lives in `crate::sudo` now; tested there.

    #[test]
    fn write_with_sudo_serializes_field() {
        let op = FileOperation::Write {
            path: FilePath::new("/etc/foo"),
            source: FileSource::Contents(b"hello".to_vec()),
            mode: None,
            owner: Default::default(),
            sudo: true,
        };
        let json = serde_json::to_string(&op).unwrap();
        assert!(
            json.contains(r#""sudo":true"#),
            "sudo:true should appear on the wire: {json}"
        );
    }

    #[test]
    fn write_without_sudo_omits_field_from_wire() {
        // `skip_serializing_if = "Not::not"` should drop the field entirely
        // when false; this keeps the wire payload stable for the 99% case
        // and avoids gratuitous diff churn in any snapshot tests.
        let op = FileOperation::Write {
            path: FilePath::new("/tmp/foo"),
            source: FileSource::Contents(b"hello".to_vec()),
            mode: None,
            owner: Default::default(),
            sudo: false,
        };
        let json = serde_json::to_string(&op).unwrap();
        assert!(
            !json.contains("sudo"),
            "sudo:false should be omitted on the wire: {json}"
        );
        assert!(!json.contains("mode"), "no mode is no field: {json}");
    }

    #[test]
    fn write_with_sudo_missing_field_deserializes_to_false() {
        // `serde(default)` ensures older payloads (pre-sudo) deserialize
        // cleanly into the new shape with `sudo: false`.
        let json = r#"{"Write":{"path":"/tmp/foo","source":{"Contents":[]}}}"#;
        let op: FileOperation = serde_json::from_str(json).unwrap();
        match op {
            FileOperation::Write { sudo, .. } => {
                assert!(!sudo, "missing sudo should default to false")
            }
            other => panic!("expected Write, got {other:?}"),
        }
    }

    #[test]
    fn a_write_s_mode_is_on_the_wire_and_in_its_words_in_octal_where_it_has_one() {
        let op = FileOperation::Write {
            path: FilePath::new("/etc/foo"),
            source: FileSource::Contents(Vec::new()),
            mode: Some(FileMode::new(0o600)),
            owner: Default::default(),
            sudo: false,
        };

        let json = serde_json::to_string(&op).unwrap();
        assert!(json.contains(r#""mode":384"#), "{json}");
        assert_eq!(
            op.to_string(),
            "File::Write(path = /etc/foo, source = Contents(0 bytes), mode = 600)"
        );
    }

    #[test]
    fn a_write_s_owner_is_on_the_wire_and_in_its_words_where_it_has_one() {
        let write = |owner: FileOwner| FileOperation::Write {
            path: FilePath::new("/etc/foo"),
            source: FileSource::Contents(Vec::new()),
            mode: None,
            owner,
            sudo: false,
        };
        let op = write(FileOwner {
            user: Some(FileUser::new("www")),
            group: Some(FileGroup::new("adm")),
        });

        let json = serde_json::to_string(&op).unwrap();
        assert!(
            json.contains(r#""owner":{"user":"www","group":"adm"}"#),
            "{json}"
        );
        assert_eq!(
            op.to_string(),
            "File::Write(path = /etc/foo, source = Contents(0 bytes), owner = www:adm)"
        );
        let none = write(FileOwner::default());
        let json = serde_json::to_string(&none).unwrap();
        assert!(!json.contains("owner"), "no owner is no field: {json}");
        assert!(!none.to_string().contains("owner"));
    }

    #[test]
    fn display_prefixes_sudo_ops() {
        let op = FileOperation::Remove {
            path: FilePath::new("/etc/foo"),
            sudo: true,
        };
        let display = op.to_string();
        assert!(display.starts_with("[sudo] "), "got: {display}");
    }
}
