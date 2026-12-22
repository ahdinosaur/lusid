//! Async filesystem helpers used by lusid operations and resources.
//!
//! Every function wraps a `tokio::fs` / `nix` / `filetime` call with a contextual
//! [`FsError`] variant - errors always include the offending path(s), so diagnostics
//! don't require parsing raw `io::Error` messages.
//!
//! Highlights:
//! - [`write_file_atomic`] / [`copy_file_atomic`]: write to a sibling temp file, copy
//!   the destination's metadata (or the source's permission bits and times,
//!   respectively), then rename. This means readers never observe a half-written file.
//! - [`write_file_durable`] / [`sync_dir_all`]: the writes that hold across a machine
//!   that goes down, where the atomic ones hold across a process that is cut.
//! - [`change_owner`] / [`change_owner_by_id`]: uid/gid changes, Unix-only.
//! - [`copy_dir`]: shells out to `cp`, with the flags [`tools`] gives for the system.
//! - [`tools`]: what a system's `cp` and its rename over a path are handed.
//!
//! A mode, an owner, a link and a directory's sync are Unix's. A build for
//! Windows leaves each function that rests on one out. In its place is one
//! that refuses with [`NoWindowsCase`], which names the piece, but for
//! [`get_owner_user`] and [`get_owner_group`]: each gives an entry of Unix's
//! user database, which that build has no type for, so their callers hold
//! the refusal.
//
// TODO(cc): like `lusid-cmd`, this crate relies on tokio features (`fs`, `io-util`,
// `process`) that are enabled transitively via the workspace rather than declared in
// its own `Cargo.toml`. `cargo check -p lusid-fs` in isolation fails. Declare the
// needed tokio features locally.

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
#[cfg(unix)]
use std::time::SystemTime;

#[cfg(unix)]
use filetime::FileTime;
#[cfg(unix)]
use nix::unistd::{Group, User};
use thiserror::Error;
use tokio::fs::{self};
use tokio::io::AsyncReadExt as _;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use lusid_system::NoWindowsCase;

pub mod tools;

#[derive(Error, Debug)]
pub enum FsError {
    #[error("Cannot create directory '{path}': {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Failed to spawn copy from '{from}' to '{to}': {source}")]
    CopyDirSpawn {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Failed waiting for copy from '{from}' to '{to}': {source}")]
    CopyDirWait {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Copy command returned non-zero status from '{from}' to '{to}'")]
    CopyDirStatus { from: PathBuf, to: PathBuf },

    #[error("Cannot read directory '{path}': {source}")]
    ReadDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot iterate directory '{path}': {source}")]
    ReadDirEntry {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot remove directory '{path}': {source}")]
    RemoveDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot read metadata '{path}': {source}")]
    Metadata {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot change mode '{path}' to {mode}: {source}")]
    ChangeMode {
        path: PathBuf,
        mode: u32,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot set permissions '{path}': {source}")]
    SetPermissions {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot change owner '{path}' to user {uid:?} + group {gid:?}: {source}")]
    ChangeOwner {
        path: PathBuf,
        uid: Option<u32>,
        gid: Option<u32>,
        #[source]
        source: std::io::Error,
    },

    #[cfg(unix)]
    #[error("Failed to get user from name: {user}")]
    UserFromName {
        user: String,
        #[source]
        source: nix::Error,
    },

    #[cfg(unix)]
    #[error("Failed to get user from uid: {uid}")]
    UserFromUid {
        uid: u32,
        #[source]
        source: nix::Error,
    },

    #[error("User not found: {user}")]
    UserNotFound { user: String },

    #[cfg(unix)]
    #[error("Failed to get group from name: {group}")]
    GroupFromName {
        group: String,
        #[source]
        source: nix::Error,
    },

    #[cfg(unix)]
    #[error("Failed to get group from gid: {gid}")]
    GroupFromGid {
        gid: u32,
        #[source]
        source: nix::Error,
    },

    #[error("Group not found: {group}")]
    GroupNotFound { group: String },

    #[error("Cannot write directory '{path}' (read-only)")]
    ReadOnlyDir { path: PathBuf },

    #[error("Cannot create file '{path}': {source}")]
    CreateFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot open file '{path}': {source}")]
    OpenFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot determine if path exists '{path}': {source}")]
    PathExists {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot write file '{path}': {source}")]
    WriteFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot read file '{path}': {source}")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot copy file from '{from}' to '{to}': {source}")]
    CopyFile {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot sync '{path}' to the disk: {source}")]
    Sync {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot rename file from '{from}' to '{to}': {source}")]
    RenameFile {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot delete file '{path}': {source}")]
    RemoveFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot create symlink from '{from}' to '{to}': {source}")]
    CreateSymlink {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Cannot read symlink '{path}': {source}")]
    ReadSymlink {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Failed to set file times: {source}")]
    SetFileTimes {
        #[source]
        source: std::io::Error,
    },

    #[error(transparent)]
    NoWindowsCase(#[from] NoWindowsCase),
}

/// What a build for Windows refuses a file's mode with.
#[cfg(windows)]
const A_MODE: NoWindowsCase = NoWindowsCase {
    piece: "a file's mode",
};

/// What a build for Windows refuses a file's owner with.
#[cfg(windows)]
const AN_OWNER: NoWindowsCase = NoWindowsCase {
    piece: "a file's owner",
};

/// What a build for Windows refuses a link with.
#[cfg(windows)]
const A_LINK: NoWindowsCase = NoWindowsCase { piece: "a link" };

/// What a build for Windows refuses a sync with: a directory is opened as
/// a file to sync the names it holds, which Windows refuses.
#[cfg(windows)]
const A_DIRECTORY_S_SYNC: NoWindowsCase = NoWindowsCase {
    piece: "a file or a directory synced to the disk",
};

/// What a build for Windows refuses a write that is renamed into place
/// with: every such write here keeps or sets a mode and an owner.
#[cfg(windows)]
const A_WRITE_INTO_PLACE: NoWindowsCase = NoWindowsCase {
    piece: "a file written beside its path and renamed over it",
};

pub async fn create_dir<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let p = path.as_ref();
    fs::create_dir_all(p)
        .await
        .map_err(|source| FsError::CreateDir {
            path: p.to_path_buf(),
            source,
        })
}

/// Recursively copy a directory tree, with each link in it copied as a
/// link.
///
/// Shells out to `cp` with the flags [`tools::copy_tree_flags`] gives for
/// the system.
///
/// Note(cc): callers must ensure `to` does not exist. `cp` of a tree into
/// a `dst` that already exists creates `dst/<basename of src>` (a nested
/// copy) instead of replacing `dst`'s contents. The current sole caller -
/// `DirectoryOperation::CopyTree` from `@resource/directory state: "sourced"` in
/// guest mode - short-circuits via the directory-resource state probe (which
/// reports `Sourced` weakly when `path` exists), so this footgun is masked in
/// the happy path. A future caller that bypasses that probe will need to
/// rmdir `to` first or this helper should grow a "remove destination first"
/// option.
pub async fn copy_dir<F: AsRef<Path>, T: AsRef<Path>>(from: F, to: T) -> Result<(), FsError> {
    let from_path = from.as_ref();
    let to_path = to.as_ref();
    let from_buf = from_path.to_path_buf();
    let to_buf = to_path.to_path_buf();

    let mut child = Command::new("cp")
        .args(tools::copy_tree_flags()?)
        .arg(from_path)
        .arg(to_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|source| FsError::CopyDirSpawn {
            from: from_buf.clone(),
            to: to_buf.clone(),
            source,
        })?;

    let status = child.wait().await.map_err(|source| FsError::CopyDirWait {
        from: from_buf.clone(),
        to: to_buf.clone(),
        source,
    })?;

    if status.success() {
        Ok(())
    } else {
        Err(FsError::CopyDirStatus {
            from: from_buf,
            to: to_buf,
        })
    }
}

pub async fn read_dir<P: AsRef<Path>>(path: P) -> Result<Vec<PathBuf>, FsError> {
    let p = path.as_ref();
    let mut dir = fs::read_dir(p).await.map_err(|source| FsError::ReadDir {
        path: p.to_path_buf(),
        source,
    })?;
    let mut entries = Vec::new();
    while let Some(entry) = dir
        .next_entry()
        .await
        .map_err(|source| FsError::ReadDirEntry {
            path: p.to_path_buf(),
            source,
        })?
    {
        entries.push(entry.path());
    }
    Ok(entries)
}

/// The paths of the first `most` entries of the directory at `path`, in
/// the order the system gives them, or of all where it holds fewer: a
/// read whose cost the caller bounds, however many the directory holds.
pub async fn read_dir_start<P: AsRef<Path>>(path: P, most: usize) -> Result<Vec<PathBuf>, FsError> {
    let p = path.as_ref();
    let mut dir = fs::read_dir(p).await.map_err(|source| FsError::ReadDir {
        path: p.to_path_buf(),
        source,
    })?;
    let mut entries = Vec::new();
    while entries.len() < most
        && let Some(entry) = dir
            .next_entry()
            .await
            .map_err(|source| FsError::ReadDirEntry {
                path: p.to_path_buf(),
                source,
            })?
    {
        entries.push(entry.path());
    }
    Ok(entries)
}

/// Remove the directory at `path` itself, where it holds nothing:
/// `rmdir(2)`. One that holds anything fails and stays with all it holds,
/// and so does a symlink at the path, which is never followed.
pub async fn remove_empty_dir<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let p = path.as_ref();
    fs::remove_dir(p)
        .await
        .map_err(|source| FsError::RemoveDir {
            path: p.to_path_buf(),
            source,
        })
}

pub async fn remove_dir<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let p = path.as_ref();
    fs::remove_dir_all(p)
        .await
        .map_err(|source| FsError::RemoveDir {
            path: p.to_path_buf(),
            source,
        })
}

/// Remove whatever is at `path`: a regular file, a symlink or a directory
/// tree. A symlink is removed itself and never followed, so its target
/// stays. A path that is already missing is success, like `rm -rf`.
pub async fn remove_path<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let p = path.as_ref();
    let metadata = match fs::symlink_metadata(p).await {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(FsError::Metadata {
                path: p.to_path_buf(),
                source,
            });
        }
    };
    if metadata.is_dir() {
        remove_dir(p).await
    } else {
        remove_file(p).await
    }
}

pub async fn setup_directory_access<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let p = path.as_ref();
    create_dir(p).await?;
    let permission = fs::metadata(p)
        .await
        .map_err(|source| FsError::Metadata {
            path: p.to_path_buf(),
            source,
        })?
        .permissions();
    if permission.readonly() {
        return Err(FsError::ReadOnlyDir {
            path: p.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(unix)]
pub async fn get_mode<P: AsRef<Path>>(path: P) -> Result<u32, FsError> {
    let p = path.as_ref();
    let metadata = fs::metadata(p).await.map_err(|source| FsError::Metadata {
        path: p.to_path_buf(),
        source,
    })?;
    Ok(metadata.permissions().mode())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn get_mode<P: AsRef<Path>>(_path: P) -> Result<u32, FsError> {
    Err(A_MODE.into())
}

#[cfg(unix)]
pub async fn change_mode<P: AsRef<Path>>(path: P, mode: u32) -> Result<(), FsError> {
    let p = path.as_ref();
    let mut permissions = fs::metadata(p)
        .await
        .map_err(|source| FsError::Metadata {
            path: p.to_path_buf(),
            source,
        })?
        .permissions();
    permissions.set_mode(mode);
    fs::set_permissions(p, permissions)
        .await
        .map_err(|source| FsError::ChangeMode {
            path: p.to_path_buf(),
            mode,
            source,
        })?;
    Ok(())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn change_mode<P: AsRef<Path>>(_path: P, _mode: u32) -> Result<(), FsError> {
    Err(A_MODE.into())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn change_owner_by_id<P: AsRef<Path>>(
    _path: P,
    _uid: Option<u32>,
    _gid: Option<u32>,
) -> Result<(), FsError> {
    Err(AN_OWNER.into())
}

#[cfg(unix)]
pub async fn change_owner_by_id<P: AsRef<Path>>(
    path: P,
    uid: Option<u32>,
    gid: Option<u32>,
) -> Result<(), FsError> {
    let p = path.as_ref();

    let std_file = &std::fs::File::open(p).map_err(|source| FsError::OpenFile {
        path: p.to_path_buf(),
        source,
    })?;

    std::os::unix::fs::fchown(std_file, uid, gid).map_err(|source| FsError::ChangeOwner {
        path: p.to_path_buf(),
        uid,
        gid,
        source,
    })
}

#[cfg(unix)]
pub async fn change_owner<P: AsRef<Path>>(
    path: P,
    user: Option<&str>,
    group: Option<&str>,
) -> Result<(), FsError> {
    let uid = match user {
        Some(user) => Some(
            User::from_name(user)
                .map_err(|source| FsError::UserFromName {
                    user: user.into(),
                    source,
                })?
                .ok_or_else(|| FsError::UserNotFound { user: user.into() })?
                .uid
                .as_raw(),
        ),
        None => None,
    };

    let gid = match group {
        Some(group) => Some(
            Group::from_name(group)
                .map_err(|source| FsError::GroupFromName {
                    group: group.into(),
                    source,
                })?
                .ok_or_else(|| FsError::GroupNotFound {
                    group: group.into(),
                })?
                .gid
                .as_raw(),
        ),
        None => None,
    };

    change_owner_by_id(path, uid, gid).await
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn change_owner<P: AsRef<Path>>(
    _path: P,
    _user: Option<&str>,
    _group: Option<&str>,
) -> Result<(), FsError> {
    Err(AN_OWNER.into())
}

/// The user and the group a file that a write makes is to belong to, by
/// name. A part that is `None` is left as the write leaves it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Owner<'a> {
    /// The name of the user the file belongs to.
    pub user: Option<&'a str>,
    /// The name of the group the file belongs to.
    pub group: Option<&'a str>,
}

impl<'a> Owner<'a> {
    /// The parts of this owner that name a user and a group on this
    /// machine. A name that names none, or that cannot be looked up here,
    /// is dropped.
    #[cfg(unix)]
    pub fn known(self) -> Result<Owner<'a>, NoWindowsCase> {
        let is_there = |id: Result<Option<u32>, LookupError>| matches!(id, Ok(Some(_)));
        Ok(Owner {
            user: self.user.filter(|user| is_there(uid_of_user(user))),
            group: self.group.filter(|group| is_there(gid_of_group(group))),
        })
    }

    /// Windows's case: refused, by name. No name is looked up there yet.
    #[cfg(windows)]
    pub fn known(self) -> Result<Owner<'a>, NoWindowsCase> {
        Err(A_LOOKUP)
    }
}

/// What a lookup in the system's user or group database fails with: on
/// Unix, the system's own error. A build for Windows makes no such lookup
/// yet, so there it is the refusal that says so.
#[cfg(unix)]
pub type LookupError = nix::Error;

/// As on Unix, for a build for Windows.
#[cfg(windows)]
pub type LookupError = NoWindowsCase;

/// What a build for Windows refuses a lookup of a user or a group with.
#[cfg(windows)]
const A_LOOKUP: NoWindowsCase = NoWindowsCase {
    piece: "a lookup in the system's user and group databases",
};

/// The uid of the user `name` in the system's user database, or `None`
/// where it holds no such user (getpwnam_r(3)).
#[cfg(unix)]
pub fn uid_of_user(name: &str) -> Result<Option<u32>, LookupError> {
    User::from_name(name).map(|user| user.map(|user| user.uid.as_raw()))
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub fn uid_of_user(_name: &str) -> Result<Option<u32>, LookupError> {
    Err(A_LOOKUP)
}

/// The home of the user `name` in the system's user database, or `None`
/// where it holds no such user (getpwnam_r(3)).
#[cfg(unix)]
pub fn home_of_user(name: &str) -> Result<Option<PathBuf>, LookupError> {
    User::from_name(name).map(|user| user.map(|user| user.dir))
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub fn home_of_user(_name: &str) -> Result<Option<PathBuf>, LookupError> {
    Err(A_LOOKUP)
}

/// The gid of the group `name` in the system's group database, or `None`
/// where it holds no such group (getgrnam_r(3)).
#[cfg(unix)]
pub fn gid_of_group(name: &str) -> Result<Option<u32>, LookupError> {
    Group::from_name(name).map(|group| group.map(|group| group.gid.as_raw()))
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub fn gid_of_group(_name: &str) -> Result<Option<u32>, LookupError> {
    Err(A_LOOKUP)
}

/// What a build for Windows refuses a process's uid with: a process there
/// has none.
#[cfg(windows)]
const A_UID: NoWindowsCase = NoWindowsCase {
    piece: "the uid a process runs as",
};

/// The real uid of this process (getuid(2)).
#[cfg(unix)]
pub fn real_uid() -> Result<u32, NoWindowsCase> {
    Ok(nix::unistd::getuid().as_raw())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub fn real_uid() -> Result<u32, NoWindowsCase> {
    Err(A_UID)
}

/// The effective uid of this process (geteuid(2)): 0 is root.
#[cfg(unix)]
pub fn effective_uid() -> Result<u32, NoWindowsCase> {
    Ok(nix::unistd::geteuid().as_raw())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub fn effective_uid() -> Result<u32, NoWindowsCase> {
    Err(A_UID)
}

/// Give the file at `path` what of `owner` this process may give it: the
/// names that name a user and a group here, where the kernel lets this
/// process give them. A process that is not root gives a file a group it
/// is in, and no other user: where it may not give the user, it gives the
/// group alone. A process in a user namespace gives no id the namespace
/// does not map.
///
/// What it may not give, the file keeps as its writer made it, and no
/// error says so here: a write that is given an owner is followed by the
/// atoms of its file's `user` and `group`, which fail where the owner
/// cannot be given and say why. So the write fails no sooner than they.
#[cfg(unix)]
async fn give_what_may_be_given(path: &Path, owner: Owner<'_>) -> Result<(), FsError> {
    let uid = owner.user.and_then(|user| uid_of_user(user).ok().flatten());
    let gid = owner
        .group
        .and_then(|group| gid_of_group(group).ok().flatten());
    if uid.is_none() && gid.is_none() {
        return Ok(());
    }
    // `EINVAL` is an id that the user namespace the process runs in does
    // not map.
    let refused = |given: &Result<(), FsError>| {
        matches!(given, Err(FsError::ChangeOwner { source, .. })
            if matches!(source.raw_os_error(), Some(nix::libc::EPERM | nix::libc::EINVAL)))
    };
    let given = change_owner_by_id(path, uid, gid).await;
    if !refused(&given) {
        return given;
    }
    // One `chown` gives both or neither, so the group goes again alone.
    if uid.is_none() || gid.is_none() {
        return Ok(());
    }
    let given = change_owner_by_id(path, None, gid).await;
    if refused(&given) { Ok(()) } else { given }
}

#[cfg(unix)]
pub async fn get_owner_user<P: AsRef<Path>>(path: P) -> Result<Option<User>, FsError> {
    let p = path.as_ref();
    let metadata = fs::metadata(p).await.map_err(|source| FsError::Metadata {
        path: p.to_path_buf(),
        source,
    })?;
    let uid = metadata.uid();
    User::from_uid(uid.into()).map_err(|source| FsError::UserFromUid { uid, source })
}

#[cfg(unix)]
pub async fn get_owner_group<P: AsRef<Path>>(path: P) -> Result<Option<Group>, FsError> {
    let p = path.as_ref();
    let metadata = fs::metadata(p).await.map_err(|source| FsError::Metadata {
        path: p.to_path_buf(),
        source,
    })?;
    let gid = metadata.gid();
    Group::from_gid(gid.into()).map_err(|source| FsError::GroupFromGid { gid, source })
}

pub async fn create_file<P: AsRef<Path>>(path: P) -> Result<tokio::fs::File, FsError> {
    let p = path.as_ref();
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(p)
        .await
        .map_err(|source| FsError::CreateFile {
            path: p.to_path_buf(),
            source,
        })
}

pub async fn open_file<P: AsRef<Path>>(path: P) -> Result<tokio::fs::File, FsError> {
    let p = path.as_ref();
    fs::File::open(p).await.map_err(|source| FsError::OpenFile {
        path: p.to_path_buf(),
        source,
    })
}

pub async fn path_exists<P: AsRef<Path>>(path: P) -> Result<bool, FsError> {
    let p = path.as_ref();
    fs::try_exists(p)
        .await
        .map_err(|source| FsError::PathExists {
            path: p.to_path_buf(),
            source,
        })
}

pub async fn write_file<P: AsRef<Path>>(path: P, data: &[u8]) -> Result<(), FsError> {
    let p = path.as_ref();
    let mut file = create_file(p).await?;
    file.write_all(data)
        .await
        .map_err(|source| FsError::WriteFile {
            path: p.to_path_buf(),
            source,
        })?;
    file.flush().await.map_err(|source| FsError::WriteFile {
        path: p.to_path_buf(),
        source,
    })?;
    Ok(())
}

/// Atomically write `data` to `path`.
///
/// Strategy: write to a sibling temp file, copy existing destination metadata onto the
/// temp file (permissions, owner, times - so users don't see a file whose mode changed
/// when it shouldn't have), then rename. Readers never observe a partial write.
pub async fn write_file_atomic<P: AsRef<Path>>(path: P, data: &[u8]) -> Result<(), FsError> {
    write_file_atomic_with_initial_mode(path, data, None, Owner::default()).await
}

/// Atomically write `data` to `path`, applying `initial_mode` to the
/// temp file before any bytes are written.
///
/// `initial_mode = Some(0o600)` is the secrets case: the file should
/// never be world- or group-readable, even briefly. Without this, the
/// temp file picks up the umask (typically `0o644`), and there's a
/// window between rename and the eventual `chmod 0600` op where any
/// local UID could `read(2)` the bytes.
///
/// When `initial_mode` is `Some(_)`, the destination's existing
/// metadata is NOT copied - the caller's explicit mode wins. Otherwise,
/// the destination's metadata (mode/owner/times) is preserved across
/// the write so users don't see surprising mode changes.
///
/// The file is then given what of `owner` this process may give it, over
/// the owner of a file that was at `path`, before it is renamed.
#[cfg(unix)]
pub async fn write_file_atomic_with_initial_mode<P: AsRef<Path>>(
    path: P,
    data: &[u8],
    initial_mode: Option<u32>,
    owner: Owner<'_>,
) -> Result<(), FsError> {
    let dest_path = path.as_ref();
    let temp_path = temporary_path_for(dest_path);

    // Open the temp file before writing bytes so we can pin the mode
    // for `initial_mode = Some(_)` callers (secrets) up-front.
    let mut file = create_file_with_mode(&temp_path, initial_mode).await?;
    file.write_all(data)
        .await
        .map_err(|source| FsError::WriteFile {
            path: temp_path.clone(),
            source,
        })?;
    file.flush().await.map_err(|source| FsError::WriteFile {
        path: temp_path.clone(),
        source,
    })?;
    drop(file);

    // Preserve destination metadata only when the caller hasn't asked
    // for a specific mode. For pinned-mode (secrets), copy_metadata
    // would overwrite our explicit 0o600 with whatever permissions the
    // destination had - defeating the whole point.
    if initial_mode.is_none() && path_exists(dest_path).await? {
        copy_metadata(dest_path, &temp_path).await?;
    }
    give_what_may_be_given(&temp_path, owner).await?;

    // Rename temporary path to destination path.
    rename_file(&temp_path, dest_path).await?;

    Ok(())
}

/// Windows's case: refused, by name, before anything is written.
#[cfg(windows)]
pub async fn write_file_atomic_with_initial_mode<P: AsRef<Path>>(
    _path: P,
    _data: &[u8],
    _initial_mode: Option<u32>,
    _owner: Owner<'_>,
) -> Result<(), FsError> {
    Err(A_WRITE_INTO_PLACE.into())
}

/// The mode a file that is to end at a given mode is made with: its owner
/// alone reads and writes it while its bytes go in.
#[cfg(unix)]
const WHILE_WRITTEN: u32 = 0o600;

/// Atomically write `data` to `path`, which is then at `mode` exactly,
/// whatever the umask and whatever a file that was at `path` had, and
/// belongs to what of `owner` this process may give it.
///
/// The sibling temp file is made for its owner alone, takes the bytes, is
/// given the owner, set to `mode` and only then renamed. So `path` never
/// names a file at another mode than `mode`, or the writer's where it may
/// give it away, and the bytes are never readable by more than `mode`
/// lets read them. The owner goes first: a change of owner may clear the
/// set-ID bits of a mode.
#[cfg(unix)]
pub async fn write_file_atomic_at_mode<P: AsRef<Path>>(
    path: P,
    data: &[u8],
    mode: u32,
    owner: Owner<'_>,
) -> Result<(), FsError> {
    let dest_path = path.as_ref();
    let temp_path = temporary_path_for(dest_path);

    let mut file = create_file_with_mode(&temp_path, Some(WHILE_WRITTEN)).await?;
    file.write_all(data)
        .await
        .map_err(|source| FsError::WriteFile {
            path: temp_path.clone(),
            source,
        })?;
    file.flush().await.map_err(|source| FsError::WriteFile {
        path: temp_path.clone(),
        source,
    })?;
    drop(file);
    give_what_may_be_given(&temp_path, owner).await?;
    change_mode(&temp_path, mode).await?;

    rename_file(&temp_path, dest_path).await
}

/// Windows's case: refused, by name, before anything is written.
#[cfg(windows)]
pub async fn write_file_atomic_at_mode<P: AsRef<Path>>(
    _path: P,
    _data: &[u8],
    _mode: u32,
    _owner: Owner<'_>,
) -> Result<(), FsError> {
    Err(A_WRITE_INTO_PLACE.into())
}

/// Write `data` to `path` so that the name is on the disk only with all of
/// its bytes: a sibling temp file is written and synced, renamed to `path`,
/// and the directory synced. Once this returns, a machine that goes down
/// comes back with the file whole, if the directory itself is still there.
/// One that goes down before it returns comes back with the file whole or
/// with what `path` was before, never with the name and part of the bytes.
///
/// The directory's own name in its parent is not synced here: a directory
/// made just before may be gone, and the file with it.
///
/// [`write_file_atomic`] syncs nothing, so it promises this of a process
/// that is cut and not of a machine that goes down. This costs two waits
/// on the disk, and keeps none of the metadata of a file it replaces.
#[cfg(unix)]
pub async fn write_file_durable<P: AsRef<Path>>(path: P, data: &[u8]) -> Result<(), FsError> {
    let dest_path = path.as_ref();
    let temp_path = temporary_path_for(dest_path);

    let mut file = create_file(&temp_path).await?;
    file.write_all(data)
        .await
        .map_err(|source| FsError::WriteFile {
            path: temp_path.clone(),
            source,
        })?;
    // tokio writes behind `write_all`, and `sync_all` does not report a
    // write that failed: the flush does. Without it a short file is synced
    // and given the name.
    file.flush().await.map_err(|source| FsError::WriteFile {
        path: temp_path.clone(),
        source,
    })?;
    file.sync_all().await.map_err(|source| FsError::Sync {
        path: temp_path.clone(),
        source,
    })?;
    drop(file);

    rename_file(&temp_path, dest_path).await?;
    // A file's sync does not put its name on the disk: the directory's does.
    // A bare file name has the empty path as its parent, which is the
    // current directory.
    let parent = match dest_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    sync_path(parent).await
}

/// Windows's case: refused, by name, before anything is written.
#[cfg(windows)]
pub async fn write_file_durable<P: AsRef<Path>>(_path: P, _data: &[u8]) -> Result<(), FsError> {
    Err(A_DIRECTORY_S_SYNC.into())
}

/// Sync a file or a directory to the disk: a file's bytes and metadata, or
/// the names a directory holds. Returns once the disk says it has them.
#[cfg(unix)]
pub async fn sync_path<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let p = path.as_ref();
    let file = open_file(p).await?;
    file.sync_all().await.map_err(|source| FsError::Sync {
        path: p.to_path_buf(),
        source,
    })
}

/// Sync a directory and all under it to the disk: `dir`, each file and
/// each directory under it. Once this returns, a machine that goes down
/// comes back with every file that was under `dir` whole, if `dir` itself
/// is still there: the name of `dir` in its own parent is not synced here.
///
/// A symlink is not followed, and it and anything else that is neither a
/// file nor a directory is left: the directory's sync holds its name, and
/// it has no bytes of its own to hold.
#[cfg(unix)]
pub async fn sync_dir_all<P: AsRef<Path>>(dir: P) -> Result<(), FsError> {
    let mut dirs = vec![dir.as_ref().to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in read_dir(&dir).await? {
            let metadata =
                fs::symlink_metadata(&entry)
                    .await
                    .map_err(|source| FsError::Metadata {
                        path: entry.clone(),
                        source,
                    })?;
            if metadata.is_dir() {
                dirs.push(entry);
            } else if metadata.is_file() {
                sync_path(&entry).await?;
            }
        }
        sync_path(&dir).await?;
    }
    Ok(())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn sync_path<P: AsRef<Path>>(_path: P) -> Result<(), FsError> {
    Err(A_DIRECTORY_S_SYNC.into())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn sync_dir_all<P: AsRef<Path>>(_dir: P) -> Result<(), FsError> {
    Err(A_DIRECTORY_S_SYNC.into())
}

/// Like [`create_file`] but optionally pins the mode at create time
/// (via `OpenOptions::mode`). When `mode` is `None`, identical to
/// [`create_file`].
#[cfg(unix)]
async fn create_file_with_mode<P: AsRef<Path>>(
    path: P,
    mode: Option<u32>,
) -> Result<tokio::fs::File, FsError> {
    let p = path.as_ref();
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    if let Some(m) = mode {
        opts.mode(m);
    }
    opts.open(p).await.map_err(|source| FsError::CreateFile {
        path: p.to_path_buf(),
        source,
    })
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn copy_metadata<Src: AsRef<Path>, Dest: AsRef<Path>>(
    _src: Src,
    _dest: Dest,
) -> Result<(), FsError> {
    Err(AN_OWNER.into())
}

#[cfg(unix)]
pub async fn copy_metadata<Src: AsRef<Path>, Dest: AsRef<Path>>(
    src: Src,
    dest: Dest,
) -> Result<(), FsError> {
    let src = src.as_ref();
    let dest = dest.as_ref();

    let src_metadata = fs::metadata(src)
        .await
        .map_err(|source| FsError::Metadata {
            path: src.to_path_buf(),
            source,
        })?;

    // Copy permissions.
    fs::set_permissions(dest, src_metadata.permissions())
        .await
        .map_err(|source| FsError::SetPermissions {
            path: dest.to_path_buf(),
            source,
        })?;

    // Copy ownership
    change_owner_by_id(dest, Some(src_metadata.uid()), Some(src_metadata.gid())).await?;

    copy_times(&src_metadata, dest)
}

/// Give `dest` the access and the modification time `src_metadata` holds.
#[cfg(unix)]
fn copy_times(src_metadata: &std::fs::Metadata, dest: &Path) -> Result<(), FsError> {
    let atime = FileTime::from_last_access_time(src_metadata);
    let mtime = FileTime::from_last_modification_time(src_metadata);
    let std_file = &std::fs::File::open(dest).map_err(|source| FsError::OpenFile {
        path: dest.to_path_buf(),
        source,
    })?;
    filetime::set_file_handle_times(std_file, Some(atime), Some(mtime))
        .map_err(|source| FsError::SetFileTimes { source })
}

/// The bits of a mode that say who may read, write and run a file: what a
/// copy takes of its source's mode.
#[cfg(unix)]
const PERMISSION_BITS: u32 = 0o777;

/// Give `dest` the permission bits and the times `src_metadata` holds, and
/// nothing else of it: the owner and the group stay those `dest` was made
/// with.
#[cfg(unix)]
async fn copy_permissions_and_times(
    src_metadata: &std::fs::Metadata,
    dest: &Path,
) -> Result<(), FsError> {
    let permissions = std::fs::Permissions::from_mode(src_metadata.mode() & PERMISSION_BITS);
    fs::set_permissions(dest, permissions)
        .await
        .map_err(|source| FsError::SetPermissions {
            path: dest.to_path_buf(),
            source,
        })?;
    copy_times(src_metadata, dest)
}

pub async fn read_file_to_string<P: AsRef<Path>>(path: P) -> Result<String, FsError> {
    let p = path.as_ref();
    fs::read_to_string(p)
        .await
        .map_err(|source| FsError::ReadFile {
            path: p.to_path_buf(),
            source,
        })
}

pub async fn read_file_to_bytes<P: AsRef<Path>>(path: P) -> Result<Vec<u8>, FsError> {
    let p = path.as_ref();
    fs::read(p).await.map_err(|source| FsError::ReadFile {
        path: p.to_path_buf(),
        source,
    })
}

/// The first `most` bytes of the file at `path`, or the whole of a shorter
/// one.
pub async fn read_file_start<P: AsRef<Path>>(path: P, most: u64) -> Result<Vec<u8>, FsError> {
    let p = path.as_ref();
    let read_file = |source| FsError::ReadFile {
        path: p.to_path_buf(),
        source,
    };
    let file = fs::File::open(p).await.map_err(read_file)?;
    let mut bytes = Vec::new();
    file.take(most)
        .read_to_end(&mut bytes)
        .await
        .map_err(read_file)?;
    Ok(bytes)
}

/// Atomically copy `from` → `to`, with the source's permission bits and times.
///
/// The copy is the caller's own: its owner and its group are those of a file
/// the caller makes, whoever owns the source. A source may be a copy that
/// another user staged, and a caller who is root could give the file to that
/// user. The source's set-user-ID, set-group-ID and sticky bits are not
/// copied, so no source makes a program that runs as the caller.
///
/// Unlike [`write_file_atomic`], nothing of a file already at `to` is kept.
/// The sibling-temp-then-rename dance is identical.
pub async fn copy_file_atomic<F: AsRef<Path>, T: AsRef<Path>>(
    from: F,
    to: T,
) -> Result<(), FsError> {
    copy_file_atomic_as(from, to, None, Owner::default()).await
}

/// Atomically copy `from` → `to`, as [`copy_file_atomic`] does, but for the
/// mode and the owner. With a `mode`, `to` is then at `mode` exactly,
/// whatever the source's mode and the umask, and with none at its source's
/// permission bits. It belongs to what of `owner` this process may give it.
/// The copy takes its source's times still.
///
/// The sibling temp file is made for its owner alone where a `mode` is
/// given, takes the bytes, is given the owner, set to the mode and only
/// then renamed. So `to` never names a file at another mode than `mode`, or
/// the writer's where it may give it away. The owner goes first: a change
/// of owner may clear the set-ID bits of a mode.
#[cfg(unix)]
pub async fn copy_file_atomic_as<F: AsRef<Path>, T: AsRef<Path>>(
    from: F,
    to: T,
    mode: Option<u32>,
    owner: Owner<'_>,
) -> Result<(), FsError> {
    let from_path = from.as_ref();
    let to_path = to.as_ref();
    let temp_path = temporary_path_for(to_path);

    {
        let mut source_file =
            fs::File::open(from_path)
                .await
                .map_err(|source| FsError::OpenFile {
                    path: from_path.to_path_buf(),
                    source,
                })?;
        let mut destination = fs::OpenOptions::new();
        destination.create(true).truncate(true).write(true);
        if mode.is_some() {
            destination.mode(WHILE_WRITTEN);
        }
        let mut destination_file =
            destination
                .open(&temp_path)
                .await
                .map_err(|source| FsError::OpenFile {
                    path: temp_path.to_path_buf(),
                    source,
                })?;

        tokio::io::copy(&mut source_file, &mut destination_file)
            .await
            .map_err(|source| FsError::CopyFile {
                from: from_path.to_path_buf(),
                to: temp_path.to_path_buf(),
                source,
            })?;
        destination_file
            .flush()
            .await
            .map_err(|source| FsError::CopyFile {
                from: from_path.to_path_buf(),
                to: temp_path.to_path_buf(),
                source,
            })?;

        // Read from the open source, so the mode and the times are those of
        // the file the bytes came from.
        let source_metadata = source_file
            .metadata()
            .await
            .map_err(|source| FsError::Metadata {
                path: from_path.to_path_buf(),
                source,
            })?;
        give_what_may_be_given(&temp_path, owner).await?;
        match mode {
            None => copy_permissions_and_times(&source_metadata, &temp_path).await?,
            Some(mode) => {
                // The times first: they are set through a read of the
                // file, which `mode` may not let its owner make.
                copy_times(&source_metadata, &temp_path)?;
                change_mode(&temp_path, mode).await?;
            }
        }
    }

    rename_file(&temp_path, to_path).await?;

    Ok(())
}

/// Windows's case: refused, by name, before anything is written.
#[cfg(windows)]
pub async fn copy_file_atomic_as<F: AsRef<Path>, T: AsRef<Path>>(
    _from: F,
    _to: T,
    _mode: Option<u32>,
    _owner: Owner<'_>,
) -> Result<(), FsError> {
    Err(A_WRITE_INTO_PLACE.into())
}

pub async fn rename_file<F: AsRef<Path>, T: AsRef<Path>>(from: F, to: T) -> Result<(), FsError> {
    let from_p = from.as_ref();
    let to_p = to.as_ref();
    fs::rename(from_p, to_p)
        .await
        .map_err(|source| FsError::RenameFile {
            from: from_p.to_path_buf(),
            to: to_p.to_path_buf(),
            source,
        })
}

pub async fn remove_file<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let p = path.as_ref();
    fs::remove_file(p)
        .await
        .map_err(|source| FsError::RemoveFile {
            path: p.to_path_buf(),
            source,
        })
}

/// Atomically create (or replace) a symlink at `to` pointing to `from`.
///
/// Strategy: create the symlink at a sibling temp path, then `rename(2)` it
/// over the destination. POSIX `rename` is path-level and atomic across
/// regular files and symlinks, so any concurrent reader of `to` sees either
/// the old entry or the new one - never an absent or half-created link.
///
/// Replaces an existing regular file or symlink at `to`. Fails (with
/// `ENOTEMPTY`/`EISDIR`) if `to` is a non-empty directory - convert via an
/// explicit `state: "absent"` first.
///
/// Note(cc): `from` is not stat-checked here. `lusid-resource`'s
/// `validate_host_paths` checks the source up front, but the source can
/// disappear in the gap between validation and apply, in which case this
/// silently produces a dangling symlink. If dangling-link confusion ever
/// surfaces in practice, add an `lstat(from)` here and surface a dedicated
/// `FsError::SymlinkSourceMissing`.
#[cfg(unix)]
pub async fn create_symlink_atomic<F: AsRef<Path>, T: AsRef<Path>>(
    from: F,
    to: T,
) -> Result<(), FsError> {
    let from_path = from.as_ref();
    let to_path = to.as_ref();

    let temp_path = temporary_path_for(to_path);

    fs::symlink(from_path, &temp_path)
        .await
        .map_err(|source| FsError::CreateSymlink {
            from: from_path.to_path_buf(),
            to: temp_path.clone(),
            source,
        })?;

    rename_file(&temp_path, to_path).await?;

    Ok(())
}

/// Atomically probe `path`: returns the symlink target if `path` is a
/// symlink, [`SymlinkTarget::NotASymlink`] if it exists but is something else
/// (regular file, directory, …), or [`SymlinkTarget::Missing`] if it doesn't
/// exist at all.
///
/// Combines `lstat` + `readlink` so a TOCTOU swap between the two only
/// widens the window for a stale answer - never produces a confusing
/// "Cannot read symlink" error for something that lstat'd as a symlink and
/// then got replaced before the readlink. We translate `EINVAL` from
/// `readlink` (path is no longer a symlink) into `NotASymlink` for that
/// reason.
#[cfg(unix)]
pub async fn probe_symlink<P: AsRef<Path>>(path: P) -> Result<SymlinkTarget, FsError> {
    let p = path.as_ref();
    let metadata = match fs::symlink_metadata(p).await {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SymlinkTarget::Missing);
        }
        Err(source) => {
            return Err(FsError::Metadata {
                path: p.to_path_buf(),
                source,
            });
        }
    };
    if !metadata.file_type().is_symlink() {
        return Ok(SymlinkTarget::NotASymlink);
    }
    match fs::read_link(p).await {
        Ok(target) => Ok(SymlinkTarget::Symlink(target)),
        Err(err) if err.raw_os_error() == Some(nix::libc::EINVAL) => Ok(SymlinkTarget::NotASymlink),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(SymlinkTarget::Missing),
        Err(source) => Err(FsError::ReadSymlink {
            path: p.to_path_buf(),
            source,
        }),
    }
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn create_symlink_atomic<F: AsRef<Path>, T: AsRef<Path>>(
    _from: F,
    _to: T,
) -> Result<(), FsError> {
    Err(A_LINK.into())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn probe_symlink<P: AsRef<Path>>(_path: P) -> Result<SymlinkTarget, FsError> {
    Err(A_LINK.into())
}

/// Outcome of [`probe_symlink`]. Lexical - `Symlink(target)` is whatever
/// `readlink(2)` returned, not a canonicalised path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymlinkTarget {
    Symlink(PathBuf),
    NotASymlink,
    Missing,
}

// Sibling temp path: `<path>.<nanos>.tmp`. Nanosecond resolution is effectively
// collision-free for sequential writes to the same target; parallel writers to the
// same target would be racing anyway and the final `rename` is atomic.
#[cfg(unix)]
fn temporary_path_for(path: &Path) -> PathBuf {
    let time = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();

    path.with_extension(format!("{time}.tmp"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn remove_path_removes_a_file_and_a_directory_tree() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("file");
        write_file(&file, b"x").await.unwrap();
        let tree = dir.path().join("tree");
        create_dir(tree.join("nested")).await.unwrap();
        write_file(&tree.join("nested/inner"), b"x").await.unwrap();

        remove_path(&file).await.unwrap();
        remove_path(&tree).await.unwrap();

        assert!(!path_exists(&file).await.unwrap());
        assert!(!path_exists(&tree).await.unwrap());
    }

    /// The start of a file is read no further than asked, and a shorter
    /// file is read whole.
    #[tokio::test]
    async fn read_file_start_reads_no_further_than_asked_and_a_shorter_file_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        fs::write(&path, b"as written, and more since")
            .await
            .unwrap();
        assert_eq!(read_file_start(&path, 10).await.unwrap(), b"as written");
        assert_eq!(read_file_start(&path, 0).await.unwrap(), b"");
        assert_eq!(
            read_file_start(&path, 1024).await.unwrap(),
            b"as written, and more since"
        );
        let missing = read_file_start(dir.path().join("gone"), 10).await;
        assert!(matches!(missing, Err(FsError::ReadFile { .. })));
    }

    #[tokio::test]
    async fn remove_path_accepts_a_missing_path() {
        let dir = tempdir().unwrap();
        remove_path(dir.path().join("missing")).await.unwrap();
    }
}

// Rests on a link, a mode, an owner or a directory's sync, each test here,
// which Unix alone has. A test that needs none of the four goes in
// `tests`, which every system builds.
#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn write_file_durable_writes_the_bytes_over_what_was_there_and_leaves_no_other_file() {
        let dir = tempdir().unwrap();
        let dest = dir.path().join("state.json");
        write_file(&dest, b"old").await.unwrap();

        write_file_durable(&dest, b"new").await.unwrap();

        assert_eq!(read_file_to_string(&dest).await.unwrap(), "new");
        assert_eq!(read_dir(dir.path()).await.unwrap(), vec![dest]);
    }

    /// A symlink to a directory is unlinked, and the directory it points at
    /// keeps its contents.
    #[tokio::test]
    async fn remove_path_removes_a_symlink_and_leaves_its_target() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target");
        create_dir(&target).await.unwrap();
        write_file(&target.join("inner"), b"x").await.unwrap();
        let link = dir.path().join("link");
        fs::symlink(&target, &link).await.unwrap();

        remove_path(&link).await.unwrap();

        assert!(matches!(
            probe_symlink(&link).await.unwrap(),
            SymlinkTarget::Missing
        ));
        assert!(path_exists(&target.join("inner")).await.unwrap());
    }

    /// A dangling symlink is an entry too: it is there to remove, though
    /// following it finds nothing.
    #[tokio::test]
    async fn remove_path_removes_a_dangling_symlink() {
        let dir = tempdir().unwrap();
        let link = dir.path().join("link");
        fs::symlink(dir.path().join("nowhere"), &link)
            .await
            .unwrap();

        remove_path(&link).await.unwrap();

        assert!(matches!(
            probe_symlink(&link).await.unwrap(),
            SymlinkTarget::Missing
        ));
    }

    #[tokio::test]
    async fn create_symlink_atomic_creates_when_destination_is_missing() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.txt");
        write_file(&source, b"hello").await.unwrap();
        let link = dir.path().join("link.txt");

        create_symlink_atomic(&source, &link).await.unwrap();

        assert_eq!(
            probe_symlink(&link).await.unwrap(),
            SymlinkTarget::Symlink(source)
        );
    }

    #[tokio::test]
    async fn create_symlink_atomic_replaces_an_existing_regular_file() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.txt");
        write_file(&source, b"new bytes").await.unwrap();
        let link = dir.path().join("link.txt");
        write_file(&link, b"stale bytes").await.unwrap();

        create_symlink_atomic(&source, &link).await.unwrap();

        assert_eq!(
            probe_symlink(&link).await.unwrap(),
            SymlinkTarget::Symlink(source)
        );
    }

    #[tokio::test]
    async fn create_symlink_atomic_replaces_a_stale_symlink() {
        let dir = tempdir().unwrap();
        let old_target = dir.path().join("old.txt");
        let new_target = dir.path().join("new.txt");
        write_file(&old_target, b"old").await.unwrap();
        write_file(&new_target, b"new").await.unwrap();
        let link = dir.path().join("link.txt");

        create_symlink_atomic(&old_target, &link).await.unwrap();
        assert_eq!(
            probe_symlink(&link).await.unwrap(),
            SymlinkTarget::Symlink(old_target)
        );

        create_symlink_atomic(&new_target, &link).await.unwrap();
        assert_eq!(
            probe_symlink(&link).await.unwrap(),
            SymlinkTarget::Symlink(new_target)
        );
    }

    #[tokio::test]
    async fn create_symlink_atomic_fails_when_destination_is_a_non_empty_dir() {
        // Non-empty directory at `to` makes `rename(2)` fail with
        // ENOTEMPTY/EISDIR. We surface that as `RenameFile` so the user sees
        // the offending paths and can recover via `state: "absent"`.
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.txt");
        write_file(&source, b"x").await.unwrap();
        let link = dir.path().join("link");
        create_dir(&link).await.unwrap();
        write_file(&link.join("inner.txt"), b"keep me")
            .await
            .unwrap();

        let err = create_symlink_atomic(&source, &link).await.unwrap_err();
        assert!(matches!(err, FsError::RenameFile { .. }));
    }

    #[tokio::test]
    async fn create_symlink_atomic_fails_when_destination_is_an_empty_dir() {
        // Linux's `rename(2)` rejects renaming a non-directory over a
        // directory (even an empty one) with EISDIR. Pinning this so a
        // future "auto-rmdir if empty" change is intentional.
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.txt");
        write_file(&source, b"x").await.unwrap();
        let link = dir.path().join("empty-dir");
        create_dir(&link).await.unwrap();

        let err = create_symlink_atomic(&source, &link).await.unwrap_err();
        assert!(matches!(err, FsError::RenameFile { .. }));
    }

    #[tokio::test]
    async fn probe_symlink_classifies_files_links_and_missing() {
        let dir = tempdir().unwrap();
        let regular = dir.path().join("regular.txt");
        write_file(&regular, b"hi").await.unwrap();
        let link = dir.path().join("link.txt");
        create_symlink_atomic(&regular, &link).await.unwrap();
        let missing = dir.path().join("missing.txt");

        assert_eq!(
            probe_symlink(&regular).await.unwrap(),
            SymlinkTarget::NotASymlink
        );
        assert_eq!(
            probe_symlink(&link).await.unwrap(),
            SymlinkTarget::Symlink(regular)
        );
        assert_eq!(
            probe_symlink(&missing).await.unwrap(),
            SymlinkTarget::Missing
        );
    }

    #[tokio::test]
    async fn probe_symlink_handles_dangling_symlink() {
        // `lstat` returns the symlink itself, regardless of whether the
        // target exists. The probe should report `Symlink(target)`, not
        // `Missing`, so callers can decide what dangling means for them.
        let dir = tempdir().unwrap();
        let target = dir.path().join("does-not-exist.txt");
        let link = dir.path().join("dangling.txt");
        create_symlink_atomic(&target, &link).await.unwrap();

        assert_eq!(
            probe_symlink(&link).await.unwrap(),
            SymlinkTarget::Symlink(target)
        );
    }

    /// No test takes a machine down, so what the syncs buy is not held
    /// here: only that every kind of entry is taken or left without an
    /// error, and that a missing directory is an error.
    #[tokio::test]
    async fn sync_dir_all_takes_files_and_nested_directories_and_leaves_a_symlink_and_a_socket() {
        let dir = tempdir().unwrap();
        write_file(&dir.path().join("file"), b"x").await.unwrap();
        create_dir(dir.path().join("nested/deeper")).await.unwrap();
        write_file(&dir.path().join("nested/deeper/inner"), b"x")
            .await
            .unwrap();
        create_symlink_atomic(dir.path().join("nowhere"), dir.path().join("dangling"))
            .await
            .unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(dir.path().join("socket")).unwrap();

        sync_dir_all(dir.path()).await.unwrap();

        let missing = sync_dir_all(dir.path().join("missing")).await;
        assert!(
            matches!(missing, Err(FsError::ReadDir { .. })),
            "{missing:?}"
        );
    }

    /// `initial_mode = Some(_)` must win over the destination's existing
    /// mode. Regression: an earlier version called `copy_metadata`
    /// unconditionally, which silently relaxed `0o600` back to whatever
    /// the destination had (e.g. `0o644`), defeating the whole point
    /// of pinning.
    #[tokio::test]
    async fn write_file_atomic_with_initial_mode_overrides_existing_dest_mode() {
        let dir = tempdir().unwrap();
        let dest = dir.path().join("secret");

        write_file(&dest, b"old").await.unwrap();
        fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o644))
            .await
            .unwrap();

        write_file_atomic_with_initial_mode(&dest, b"new", Some(0o600), Owner::default())
            .await
            .unwrap();

        let mode = fs::metadata(&dest).await.unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    /// `initial_mode = None` preserves the destination's existing mode,
    /// matching `write_file_atomic`'s historical behaviour.
    #[tokio::test]
    async fn write_file_atomic_preserves_existing_dest_mode() {
        let dir = tempdir().unwrap();
        let dest = dir.path().join("config");

        write_file(&dest, b"old").await.unwrap();
        fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o640))
            .await
            .unwrap();

        write_file_atomic(&dest, b"new").await.unwrap();

        let mode = fs::metadata(&dest).await.unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }

    #[tokio::test]
    async fn copy_file_atomic_gives_the_copy_its_source_s_permission_bits_over_a_file_of_another_mode()
     {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source");
        let dest = dir.path().join("dest");
        write_file(&source, b"new").await.unwrap();
        change_mode(&source, 0o640).await.unwrap();
        write_file(&dest, b"old").await.unwrap();
        change_mode(&dest, 0o600).await.unwrap();

        copy_file_atomic(&source, &dest).await.unwrap();

        assert_eq!(read_file_to_string(&dest).await.unwrap(), "new");
        assert_eq!(get_mode(&dest).await.unwrap() & 0o7777, 0o640);
    }

    /// With these bits copied, a caller who is root would turn a source
    /// that any user staged into a program that runs as root.
    // Rests on a user who is not root setting the sticky bit on a file,
    // which Linux lets and macOS keeps for the super user (chmod(2) there).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn copy_file_atomic_never_gives_the_copy_its_source_s_set_id_or_sticky_bits() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source");
        let dest = dir.path().join("dest");
        write_file(&source, b"x").await.unwrap();
        change_mode(&source, 0o7755).await.unwrap();
        assert_eq!(get_mode(&source).await.unwrap() & 0o7777, 0o7755);

        copy_file_atomic(&source, &dest).await.unwrap();

        assert_eq!(get_mode(&dest).await.unwrap() & 0o7777, 0o755);
    }

    /// `0o666` is a mode no umask in use leaves a new file at, so the copy
    /// is held to the mode it was given and not to one the umask cut.
    #[tokio::test]
    async fn copy_file_atomic_as_gives_the_copy_its_mode_whatever_its_source_s_and_the_umask() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source");
        write_file(&source, b"new").await.unwrap();
        change_mode(&source, 0o644).await.unwrap();
        let tight = dir.path().join("tight");
        write_file(&tight, b"old").await.unwrap();
        change_mode(&tight, 0o640).await.unwrap();
        let loose = dir.path().join("loose");

        copy_file_atomic_as(&source, &tight, Some(0o600), Owner::default())
            .await
            .unwrap();
        copy_file_atomic_as(&source, &loose, Some(0o666), Owner::default())
            .await
            .unwrap();

        assert_eq!(read_file_to_string(&tight).await.unwrap(), "new");
        assert_eq!(get_mode(&tight).await.unwrap() & 0o7777, 0o600);
        assert_eq!(get_mode(&loose).await.unwrap() & 0o7777, 0o666);
    }

    /// A mode that lets its owner read nothing is a mode like any other.
    #[tokio::test]
    async fn copy_file_atomic_as_gives_a_mode_its_owner_cannot_read_under() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source");
        let dest = dir.path().join("dest");
        write_file(&source, b"new").await.unwrap();

        copy_file_atomic_as(&source, &dest, Some(0o200), Owner::default())
            .await
            .unwrap();

        assert_eq!(get_mode(&dest).await.unwrap() & 0o7777, 0o200);
    }

    #[tokio::test]
    async fn write_file_atomic_at_mode_leaves_the_file_at_that_mode_whatever_was_there_and_the_umask()
     {
        let dir = tempdir().unwrap();
        let tight = dir.path().join("tight");
        write_file(&tight, b"old").await.unwrap();
        change_mode(&tight, 0o644).await.unwrap();
        let loose = dir.path().join("loose");

        write_file_atomic_at_mode(&tight, b"new", 0o600, Owner::default())
            .await
            .unwrap();
        write_file_atomic_at_mode(&loose, b"new", 0o666, Owner::default())
            .await
            .unwrap();

        assert_eq!(read_file_to_string(&tight).await.unwrap(), "new");
        assert_eq!(get_mode(&tight).await.unwrap() & 0o7777, 0o600);
        assert_eq!(get_mode(&loose).await.unwrap() & 0o7777, 0o666);
    }

    /// Each way a write that is given an owner lands a file: bytes at a
    /// mode, bytes at the mode they are made at, and a copy at a mode or
    /// at its source's. Each writes `bytes` to a file of its own in `dir`
    /// and gives it `owner`.
    async fn write_each_way(dir: &Path, bytes: &[u8], owner: Owner<'_>) -> Vec<PathBuf> {
        let source = dir.join("source");
        write_file(&source, bytes).await.unwrap();
        let paths: Vec<PathBuf> = (0..4)
            .map(|nth| dir.join(format!("written-{nth}")))
            .collect();
        write_file_atomic_at_mode(&paths[0], bytes, 0o640, owner)
            .await
            .unwrap();
        write_file_atomic_with_initial_mode(&paths[1], bytes, None, owner)
            .await
            .unwrap();
        copy_file_atomic_as(&source, &paths[2], Some(0o640), owner)
            .await
            .unwrap();
        copy_file_atomic_as(&source, &paths[3], None, owner)
            .await
            .unwrap();
        paths
    }

    /// The uid and the gid that own the file at `path`.
    fn owner_ids(path: &Path) -> (u32, u32) {
        let metadata = std::fs::metadata(path).unwrap();
        (metadata.uid(), metadata.gid())
    }

    /// The ids of the groups the test's process is in, by POSIX `id -G`:
    /// `nix` gives getgroups(2) on no Apple target.
    fn groups_of_this_process() -> Vec<u32> {
        let out = std::process::Command::new("id")
            .arg("-G")
            .output()
            .expect("run id");
        assert!(out.status.success(), "id -G");
        String::from_utf8(out.stdout)
            .expect("ids are UTF-8")
            .split_whitespace()
            .map(|gid| gid.parse().expect("a group id is a number"))
            .collect()
    }

    /// A process that is not root may give its file a group it is in, with
    /// its own user or with one it may not give. The group is one of the
    /// test's that a file it makes is not given, where it is in more than
    /// one; in one alone, this holds that giving a file its own user and
    /// group is no error.
    #[tokio::test]
    async fn a_write_gives_its_file_its_writer_s_user_and_a_group_it_is_in() {
        let dir = tempdir().unwrap();
        let uid = nix::unistd::geteuid();
        let made = std::fs::metadata(dir.path()).unwrap().gid();
        let gid = groups_of_this_process()
            .into_iter()
            .find(|&gid| gid != made && Group::from_gid(gid.into()).ok().flatten().is_some())
            .unwrap_or(made);
        let user = User::from_uid(uid)
            .unwrap()
            .expect("the test's user has a name");
        let group = Group::from_gid(gid.into())
            .unwrap()
            .expect("the group has a name");
        let root = User::from_uid(0.into()).unwrap().expect("uid 0 has a name");
        // Its own user, and root, whom a process that is not root may not
        // give a file: the group is given all the same.
        let owners = [
            Owner {
                user: Some(&user.name),
                group: Some(&group.name),
            },
            Owner {
                user: Some(&root.name),
                group: Some(&group.name),
            },
        ];

        for (nth, owner) in owners.into_iter().enumerate() {
            let dir = dir.path().join(nth.to_string());
            create_dir(&dir).await.unwrap();
            for path in write_each_way(&dir, b"x", owner).await {
                assert_eq!(owner_ids(&path), (uid.as_raw(), gid), "{}", path.display());
                assert_eq!(read_file_to_string(&path).await.unwrap(), "x");
            }
        }
    }

    /// The atoms of the file's `user` and `group` run after the write, and
    /// fail there and say why: the write lands its bytes as its writer's.
    #[tokio::test]
    async fn a_write_given_an_owner_that_names_nobody_here_or_that_it_may_not_give_lands_as_its_writer_s()
     {
        let dir = tempdir().unwrap();
        let uid = nix::unistd::geteuid().as_raw();
        let root = User::from_uid(0.into()).unwrap().expect("uid 0 has a name");
        let root_group = Group::from_gid(0.into())
            .unwrap()
            .expect("gid 0 has a name");
        let nobody = Owner {
            user: Some("lusid-test-no-such-user"),
            group: Some("lusid-test-no-such-group"),
        };
        // A process that is root may give a file to root: it is its own.
        let not_to_give = Owner {
            user: Some(&root.name),
            group: Some(&root_group.name),
        };

        for (nth, owner) in [nobody, not_to_give].into_iter().enumerate() {
            let dir = dir.path().join(nth.to_string());
            create_dir(&dir).await.unwrap();
            let made = std::fs::metadata(&dir).unwrap().gid();
            for path in write_each_way(&dir, b"x", owner).await {
                assert_eq!(owner_ids(&path), (uid, made), "{}", path.display());
                assert_eq!(read_file_to_string(&path).await.unwrap(), "x");
            }
        }
        assert_eq!(nobody.known(), Ok(Owner::default()));
        assert_eq!(not_to_give.known(), Ok(not_to_give));
    }
}
