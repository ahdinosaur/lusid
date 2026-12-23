use async_trait::async_trait;
use displaydoc::Display as DisplaydocDisplay;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_fs::{self as fs, FsError};
use lusid_params::SourceName;
use lusid_system::OsKind;
use serde::{Deserialize, Serialize};
use std::{fmt::Display, path::PathBuf, pin::Pin, time::SystemTime};
use thiserror::Error;
use tokio::io::AsyncRead;
use tracing::info;

use crate::operations::file::{FileGroup, FileMode, FilePath, FileUser};
use crate::sudo::{
    SUDO_DEFAULT_DIR_MODE, UnsafeSudoPath, check_path_under_sudo, chown_spec, empty_stderr,
    empty_stdout, run_sudo_apply,
};
use crate::{Offline, OperationType};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DirectoryOperation {
    Create {
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },

    /// Atomically create (or replace) a symlink at `path` targeting `source`.
    /// Emitted by `@resource/directory state: "linked"`. Implemented via the same
    /// `fs::create_symlink_atomic` primitive as the file equivalent - kept in
    /// this enum so the streaming TUI message reads `Directory::*` for a
    /// directory resource, rather than `File::Write`. Under `sudo: true`,
    /// uses the same stage-symlink-then-atomic-rename shell shape as the
    /// file equivalent.
    CreateSymlink {
        source: SourceName,
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },

    /// Recursively copy `source` into `path`. Emitted by
    /// `@resource/directory state: "sourced"`; `source` is a host-path that must
    /// be reachable from the apply binary (already true in an apply on this
    /// machine, and pre-staged onto the same host for one in a dev VM or
    /// over SSH).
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

    /// Remove the directory at `path` itself, where it holds nothing, and
    /// nothing under it: `rmdir`. One that holds anything fails the
    /// operation and stays with all it holds, and so does a link at the
    /// path, a junction on Windows among them. Emitted by the undo of a directory lusid made, so that a
    /// directory that gained an entry since its probe is never emptied.
    RemoveEmpty {
        path: FilePath,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },

    /// Remove the named entries of the directory at `path`, each a file, a
    /// symlink or a directory tree. Emitted by `@resource/directory
    /// state: "present"` with `keep_only`, which names every entry the probe
    /// found beyond the list. Each name must pass [`is_valid_entry_name`].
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

impl DirectoryOperation {
    /// Whether the operation's item is marked `sudo: true`. On Linux and
    /// on macOS such an operation shells out under `sudo`. On Windows it
    /// is this process's own write, as `lusid_fs::tools::starts_a_tool_under_sudo`
    /// says.
    pub fn under_sudo(&self) -> bool {
        match self {
            DirectoryOperation::Create { sudo, .. }
            | DirectoryOperation::CreateSymlink { sudo, .. }
            | DirectoryOperation::CopyTree { sudo, .. }
            | DirectoryOperation::Remove { sudo, .. }
            | DirectoryOperation::RemoveEmpty { sudo, .. }
            | DirectoryOperation::RemoveEntries { sudo, .. }
            | DirectoryOperation::ChangeMode { sudo, .. }
            | DirectoryOperation::ChangeOwner { sudo, .. } => *sudo,
        }
    }
}

/// Is `name` one entry of a directory on a machine of `os`: a single path
/// component?
///
/// Linux and macOS: it is neither empty, `.` nor `..`, and holds no `/`
/// and no NUL byte.
///
/// Windows: it is a name Windows takes as it is written
/// ([`lusid_system::is_windows_name`]), so it holds no `\` either, and is
/// no second spelling of another entry's name.
///
/// The one rule for a name that gets joined onto a directory's path and
/// removed. A name that fails it would reach outside the directory (`..`,
/// `a/b`) or be the directory itself (the empty name, `.`), so the plan
/// parser refuses it, for the system the plan is for, and
/// [`DirectoryOperation::RemoveEntries`] checks it again, for the system
/// it runs on, before it removes anything.
pub fn is_valid_entry_name(os: OsKind, name: &str) -> bool {
    match os {
        OsKind::Linux | OsKind::Macos => {
            !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
        }
        OsKind::Windows => lusid_system::is_windows_name(name),
    }
}

/// Errors from applying a [`DirectoryOperation`]: filesystem I/O or a sudo
/// shell-out failure.
#[derive(Debug, Error, DisplaydocDisplay)]
pub enum DirectoryApplyError {
    /// {0}
    Fs(#[from] FsError),

    /// {0}
    Command(#[from] CommandError),

    /// refusing to operate on empty directory path under sudo
    EmptyPathUnderSudo,

    /// refusing to operate on '/' under sudo
    RootSlashUnderSudo,

    /// refusing to remove entry {name:?} of '{path}': not a single path component
    UnsafeEntryName { path: FilePath, name: String },
}

impl From<UnsafeSudoPath> for DirectoryApplyError {
    fn from(err: UnsafeSudoPath) -> Self {
        match err {
            UnsafeSudoPath::Empty => DirectoryApplyError::EmptyPathUnderSudo,
            UnsafeSudoPath::RootSlash => DirectoryApplyError::RootSlashUnderSudo,
        }
    }
}

impl Display for DirectoryOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            DirectoryOperation::Create { path, sudo } => {
                write!(f, "{}Directory::Create(path = {path})", prefix(*sudo))
            }
            DirectoryOperation::CreateSymlink { source, path, sudo } => {
                write!(
                    f,
                    "{}Directory::CreateSymlink(source = {source}, path = {path})",
                    prefix(*sudo)
                )
            }
            DirectoryOperation::CopyTree { source, path, sudo } => {
                write!(
                    f,
                    "{}Directory::CopyTree(source = {source}, path = {path})",
                    prefix(*sudo)
                )
            }
            DirectoryOperation::Remove { path, sudo } => {
                write!(f, "{}Directory::Remove(path = {path})", prefix(*sudo))
            }
            DirectoryOperation::RemoveEmpty { path, sudo } => {
                write!(f, "{}Directory::RemoveEmpty(path = {path})", prefix(*sudo))
            }
            DirectoryOperation::RemoveEntries {
                path,
                entries,
                sudo,
            } => {
                write!(
                    f,
                    "{}Directory::RemoveEntries(path = {path}, entries = [{}])",
                    prefix(*sudo),
                    entries.join(", ")
                )
            }
            DirectoryOperation::ChangeMode { path, mode, sudo } => {
                write!(
                    f,
                    "{}Directory::ChangeMode(path = {path}, mode = {mode})",
                    prefix(*sudo)
                )
            }
            DirectoryOperation::ChangeOwner {
                path,
                user,
                group,
                sudo,
            } => {
                write!(
                    f,
                    "{}Directory::ChangeOwner(path = {path}, user = {user:?}, group = {group:?})",
                    prefix(*sudo)
                )
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Directory;

#[async_trait]
impl OperationType for Directory {
    type Operation = DirectoryOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::AsLive
    }

    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = DirectoryApplyError;

    type ApplyStdout = Pin<Box<dyn AsyncRead + Send + 'static>>;
    type ApplyStderr = Pin<Box<dyn AsyncRead + Send + 'static>>;

    async fn apply(
        ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        match operation.clone() {
            DirectoryOperation::Create { path, sudo } => {
                info!(sudo, "[directory] create: {}", path);
                if fs::tools::starts_a_tool_under_sudo(sudo) {
                    apply_create_sudo(path).await
                } else {
                    Ok((
                        Box::pin(async move {
                            fs::create_dir(path.as_path()).await?;
                            Ok(())
                        }),
                        empty_stdout(),
                        empty_stderr(),
                    ))
                }
            }
            DirectoryOperation::CreateSymlink { source, path, sudo } => {
                info!(sudo, "[directory] create symlink: {} -> {}", path, source);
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
            DirectoryOperation::CopyTree { source, path, sudo } => {
                info!(sudo, "[directory] copy tree: {} -> {}", source, path);
                let source = source.location(ctx.root());
                if fs::tools::starts_a_tool_under_sudo(sudo) {
                    apply_copy_tree_sudo(source, path).await
                } else {
                    Ok((
                        Box::pin(async move {
                            fs::copy_dir(&source, path.as_path()).await?;
                            Ok(())
                        }),
                        empty_stdout(),
                        empty_stderr(),
                    ))
                }
            }
            DirectoryOperation::Remove { path, sudo } => {
                info!(sudo, "[directory] remove: {}", path);
                if fs::tools::starts_a_tool_under_sudo(sudo) {
                    apply_remove_sudo(path).await
                } else {
                    Ok((
                        Box::pin(async move {
                            fs::remove_dir(path.as_path()).await?;
                            Ok(())
                        }),
                        empty_stdout(),
                        empty_stderr(),
                    ))
                }
            }
            DirectoryOperation::RemoveEmpty { path, sudo } => {
                info!(sudo, "[directory] remove where empty: {}", path);
                if fs::tools::starts_a_tool_under_sudo(sudo) {
                    apply_remove_empty_sudo(path).await
                } else {
                    Ok((
                        Box::pin(async move {
                            fs::remove_empty_dir(path.as_path()).await?;
                            Ok(())
                        }),
                        empty_stdout(),
                        empty_stderr(),
                    ))
                }
            }
            DirectoryOperation::RemoveEntries {
                path,
                entries,
                sudo,
            } => {
                info!(sudo, "[directory] remove entries: {} {:?}", path, entries);
                let targets = entry_paths(&path, &entries)?;
                if fs::tools::starts_a_tool_under_sudo(sudo) {
                    apply_remove_entries_sudo(path, targets).await
                } else {
                    Ok((
                        Box::pin(async move {
                            for target in targets {
                                fs::remove_path(&target).await?;
                            }
                            Ok(())
                        }),
                        empty_stdout(),
                        empty_stderr(),
                    ))
                }
            }
            DirectoryOperation::ChangeMode { path, mode, sudo } => {
                info!(sudo, "[directory] change mode: {} -> {}", path, mode);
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
            DirectoryOperation::ChangeOwner {
                path,
                user,
                group,
                sudo,
            } => {
                info!(
                    sudo,
                    "[directory] change owner: {} -> user {:?} + group {:?}", path, user, group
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

async fn apply_create_sudo(
    path: FilePath,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), DirectoryApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    DirectoryApplyError,
> {
    check_path_under_sudo(&path)?;
    // `install -d` mirrors `mkdir -p` (idempotent re-create) and pins a
    // default mode. Intermediates inherit that mode too - documented
    // divergence from `create_dir_all` which uses umask for intermediates.
    let mode_str = format!("{:o}", SUDO_DEFAULT_DIR_MODE);
    let mut cmd = Command::new("install");
    cmd.arg("-d")
        .arg("-m")
        .arg(&mode_str)
        .arg("--")
        .arg(path.as_path());
    run_sudo_apply(cmd.sudo(), None).await
}

async fn apply_create_symlink_sudo(
    source: PathBuf,
    path: FilePath,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), DirectoryApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    DirectoryApplyError,
> {
    check_path_under_sudo(&path)?;
    // Same atomic-replace shape as `crate::operations::file::apply_create_symlink_sudo`.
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

async fn apply_copy_tree_sudo(
    source: PathBuf,
    path: FilePath,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), DirectoryApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    DirectoryApplyError,
> {
    check_path_under_sudo(&path)?;
    let mut cmd = Command::new("cp");
    cmd.args(fs::tools::copy_tree_flags().map_err(FsError::from)?)
        .arg("--")
        .arg(&source)
        .arg(path.as_path());
    run_sudo_apply(cmd.sudo(), None).await
}

/// Directory removes are always recursive. The `/` check is handled
/// up-front by [`check_path_under_sudo`].
async fn apply_remove_sudo(
    path: FilePath,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), DirectoryApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    DirectoryApplyError,
> {
    check_path_under_sudo(&path)?;
    let mut cmd = Command::new("rm");
    cmd.arg("-rf").arg("--").arg(path.as_path());
    run_sudo_apply(cmd.sudo(), None).await
}

/// `rmdir` removes the directory itself and fails on one that holds
/// anything, and on a symlink, as [`fs::remove_empty_dir`] does on the
/// user-mode path.
async fn apply_remove_empty_sudo(
    path: FilePath,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), DirectoryApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    DirectoryApplyError,
> {
    check_path_under_sudo(&path)?;
    let mut cmd = Command::new("rmdir");
    cmd.arg("--").arg(path.as_path());
    run_sudo_apply(cmd.sudo(), None).await
}

/// Join each entry name onto `path`, refusing the whole operation on the
/// first name that is not a single path component, before anything is
/// removed.
fn entry_paths(path: &FilePath, entries: &[String]) -> Result<Vec<PathBuf>, DirectoryApplyError> {
    entries
        .iter()
        .map(|name| {
            if is_valid_entry_name(OsKind::BUILT_FOR, name) {
                Ok(path.as_path().join(name))
            } else {
                Err(DirectoryApplyError::UnsafeEntryName {
                    path: path.clone(),
                    name: name.clone(),
                })
            }
        })
        .collect()
}

/// `rm -rf` unlinks a symlink and never follows it, as
/// [`fs::remove_path`] does on the user-mode path.
///
/// Note(cc): every target is one argument of a single `rm`, so a removal of
/// tens of thousands of entries fails whole with `E2BIG` and removes
/// nothing. If a directory that large is ever held to a list, feed the
/// targets to `xargs -0` on stdin instead.
async fn apply_remove_entries_sudo(
    path: FilePath,
    targets: Vec<PathBuf>,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), DirectoryApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    DirectoryApplyError,
> {
    check_path_under_sudo(&path)?;
    let mut cmd = Command::new("rm");
    cmd.arg("-rf").arg("--").args(targets);
    run_sudo_apply(cmd.sudo(), None).await
}

async fn apply_change_mode_sudo(
    path: FilePath,
    mode: FileMode,
) -> Result<
    (
        Pin<Box<dyn Future<Output = Result<(), DirectoryApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    DirectoryApplyError,
> {
    check_path_under_sudo(&path)?;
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
        Pin<Box<dyn Future<Output = Result<(), DirectoryApplyError>> + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
        Pin<Box<dyn AsyncRead + Send + 'static>>,
    ),
    DirectoryApplyError,
> {
    check_path_under_sudo(&path)?;
    let spec = chown_spec(user.as_ref(), group.as_ref());
    let mut cmd = Command::new("chown");
    cmd.arg(&spec).arg("--").arg(path.as_path());
    run_sudo_apply(cmd.sudo(), None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn entry_name_must_be_a_single_path_component() {
        for os in [OsKind::Linux, OsKind::Macos] {
            for name in ["ada", ".hidden", "a b", "-rf", "...", r"a\b", "NUL", "a:b"] {
                assert!(is_valid_entry_name(os, name), "{os}: {name:?}");
            }
            for name in ["", ".", "..", "a/b", "/", "/etc", "a/", "a\0b"] {
                assert!(!is_valid_entry_name(os, name), "{os}: {name:?}");
            }
        }
    }

    /// On Windows `\` joins parts too, and a name that ends in a period
    /// or names a device is another entry's, or none.
    #[test]
    fn an_entry_name_for_windows_is_a_name_windows_takes_as_written() {
        let windows = OsKind::Windows;
        for name in ["ada", ".hidden", "a b", "-rf", "motd.txt"] {
            assert!(is_valid_entry_name(windows, name), "{name:?}");
        }
        for name in [
            "", ".", "..", "...", "a/b", r"a\b", r"..\x", "a\0b", "a:b", "ada.", "ada ", "NUL",
            "con.txt",
        ] {
            assert!(!is_valid_entry_name(windows, name), "{name:?}");
        }
    }

    /// The undo of a directory removes the directory itself and nothing
    /// under it. One that holds a file fails the operation and stays with
    /// its file, and a link to a directory fails too: neither the link
    /// nor what it leads to is removed.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn remove_empty_removes_an_empty_directory_and_fails_and_leaves_one_that_holds_a_file() {
        let dir = tempdir().unwrap();
        let mut ctx = Context::create(dir.path()).unwrap();
        let remove_empty = |path: &std::path::Path| DirectoryOperation::RemoveEmpty {
            path: FilePath::new(path.to_string_lossy().into_owned()),
            sudo: false,
        };

        let empty = dir.path().join("empty");
        tokio::fs::create_dir(&empty).await.unwrap();
        let (output, _, _) = Directory::apply(&mut ctx, &remove_empty(&empty))
            .await
            .unwrap();
        output.await.expect("an empty directory is removed");
        assert!(!empty.exists());

        let held = dir.path().join("held");
        tokio::fs::create_dir(&held).await.unwrap();
        tokio::fs::write(held.join("kept"), b"x").await.unwrap();
        let (output, _, _) = Directory::apply(&mut ctx, &remove_empty(&held))
            .await
            .unwrap();
        let failed = output.await.expect_err("a directory that holds a file");
        assert!(matches!(failed, DirectoryApplyError::Fs(_)), "{failed:?}");
        assert_eq!(tokio::fs::read(held.join("kept")).await.unwrap(), b"x");

        let led_to = dir.path().join("led-to");
        tokio::fs::create_dir(&led_to).await.unwrap();
        let link = dir.path().join("link");
        tokio::fs::symlink(&led_to, &link).await.unwrap();
        let (output, _, _) = Directory::apply(&mut ctx, &remove_empty(&link))
            .await
            .unwrap();
        output.await.expect_err("a link is no directory");
        assert!(tokio::fs::symlink_metadata(&link).await.is_ok());
        assert!(led_to.is_dir());
    }

    /// One unsafe name refuses the whole operation: the entry beside the
    /// directory survives, and so does the safe name listed before it.
    #[tokio::test]
    async fn remove_entries_with_an_unsafe_name_removes_nothing() {
        let dir = tempdir().unwrap();
        let held = dir.path().join("held");
        tokio::fs::create_dir(&held).await.unwrap();
        tokio::fs::write(held.join("extra"), b"x").await.unwrap();
        tokio::fs::write(dir.path().join("outside"), b"x")
            .await
            .unwrap();

        let operation = DirectoryOperation::RemoveEntries {
            path: FilePath::new(held.to_string_lossy().into_owned()),
            entries: vec!["extra".into(), "../outside".into()],
            sudo: false,
        };
        let mut ctx = Context::create(dir.path()).unwrap();
        let result = Directory::apply(&mut ctx, &operation).await;

        match result {
            Err(DirectoryApplyError::UnsafeEntryName { name, .. }) => {
                assert_eq!(name, "../outside")
            }
            Err(other) => panic!("expected UnsafeEntryName, got {other:?}"),
            Ok(_) => panic!("expected UnsafeEntryName, got a running operation"),
        }
        assert!(held.join("extra").exists());
        assert!(dir.path().join("outside").exists());
    }
}
