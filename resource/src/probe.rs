//! Sudo-aware probe helpers for resource state observation.
//!
//! Every probe takes a `sudo: bool`. When `false`, delegates straight to
//! the equivalent [`lusid_fs`] helper (the same call the file/directory
//! resources used before sudo-aware probes existed). When `true`, shells
//! out under `sudo -A` so the probe succeeds against paths whose parent
//! directories the calling user cannot traverse - the canonical case is
//! `/etc/sudoers.d/`, which on Arch Linux is mode `0750 root:root` and so
//! cannot even be `stat(2)`d by a non-`wheel` operator running
//! `./snug apply`.
//!
//! These helpers cover exactly the primitives the file and directory
//! resources need: existence check, byte read, mode and ownership lookup,
//! the symlink probe and a directory's listing. Each probe is a thin
//! wrapper that picks the right shell-out (`test`, `cat`, `stat`,
//! `readlink`, `find`) - the cost is one
//! `sudo` invocation per probe, which is acceptable given probes only
//! run once per epoch and never on a hot path.
//!
//! Sudo state probes assume the operator can run those tools
//! passwordlessly under `sudo -A`. The existing `sudo: true` apply path
//! makes the same assumption for `install`/`chmod`/`chown`, so this
//! does not raise the bar for operators who already use `sudo: true`.
//!
//! On Windows no probe starts a tool. A probe marked `sudo` is this
//! process's own read there, made with the rights its worker holds:
//! `lusid_fs::tools::starts_a_tool_under_sudo` is what each probe a
//! build for Windows holds asks. The two that read an owner are Unix's
//! alone, and branch on the mark.

use std::path::{Path, PathBuf};

use lusid_cmd::{Command, CommandError, CommandOutcome};
use lusid_fs::{self as fs, FsError, PathKind, SymlinkTarget};
use lusid_system::{NoWindowsCase, OsKind};
#[cfg(unix)]
use nix::unistd::{Group, User};
use thiserror::Error;

/// What one start of a program came to: whether it exited 0, and what it
/// printed. A probe that reads a tool's answer parses one of these with
/// a pure function, which a test hands a recorded reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    /// Whether it exited 0.
    pub ok: bool,
    /// What it printed on its stdout.
    pub stdout: Vec<u8>,
    /// What it printed on its stderr.
    pub stderr: Vec<u8>,
}

impl From<CommandOutcome> for Ran {
    fn from(outcome: CommandOutcome) -> Self {
        Ran {
            ok: outcome.status.success(),
            stdout: outcome.stdout,
            stderr: outcome.stderr,
        }
    }
}

#[derive(Error, Debug)]
pub enum ProbeError {
    #[error(transparent)]
    Fs(#[from] FsError),

    #[error(transparent)]
    Command(#[from] CommandError),

    /// Stdout from a sudo'd probe didn't parse as expected. The path and
    /// detail are kept so the operator can investigate; this should never
    /// fire against a sane `stat`/`readlink`/our `sh` probe and indicates
    /// a real environmental bug if it ever does.
    #[error("unexpected output from sudo probe for '{path}': {detail}")]
    UnexpectedOutput { path: PathBuf, detail: String },

    /// `stat` returned a uid that `getpwuid` couldn't translate to a
    /// `User` entry. Effectively never happens, pinned here so probe
    /// callers don't have to deal with `nix::Error` separately from
    /// the other variants.
    #[error("Failed to resolve uid {uid}: {source}")]
    ResolveUid {
        uid: u32,
        #[source]
        source: fs::LookupError,
    },

    /// Mirror of [`Self::ResolveUid`] for gid → `Group`.
    #[error("Failed to resolve gid {gid}: {source}")]
    ResolveGid {
        gid: u32,
        #[source]
        source: fs::LookupError,
    },

    /// A probe that follows links read a link whose target is not there.
    /// A caller that wants the link itself reads it with [`probe_symlink`]
    /// first; the operator removes the link or gives it a target.
    #[error("'{path}' is a link that leads nowhere")]
    LeadsNowhere { path: PathBuf },

    /// A directory holds an entry whose name is not UTF-8. Plans name
    /// entries as strings, so such a name can be neither kept nor named
    /// for removal; the operator removes or renames it by hand.
    #[error("entry {name:?} of '{path}' has a name that is not UTF-8")]
    NonUtf8EntryName { path: PathBuf, name: String },

    /// The worker was built for Windows, where lusid reads no mode and
    /// no owner of a path yet.
    #[error("lusid has no Windows case of the mode and the owner of '{path}' yet")]
    NoStatOnWindows { path: PathBuf },

    #[error(transparent)]
    NoWindowsCase(#[from] NoWindowsCase),
}

impl ProbeError {
    /// Whether the probe's command was never started because its program
    /// is not on this machine. A probe starts one only under `sudo`, and
    /// that program is `sudo`.
    pub fn program_not_found(&self) -> bool {
        matches!(self, ProbeError::Command(error) if error.program_not_found())
    }
}

/// Holds a type's `cannot_probe_yet` over the two ways a probe's command
/// ends badly: `says` is true of a command whose program is on no machine,
/// and false of one that ran and exited non-zero.
#[cfg(test)]
pub(crate) async fn cannot_probe_yet_without_its_program(says: impl Fn(CommandError) -> bool) {
    let missing = Command::new("lusid-test-no-such-program")
        .run()
        .await
        .expect_err("the program is on no machine");
    assert!(says(missing), "a program that is not there");
    // A program every machine of this build's system holds, which exits 1.
    let mut fails = if cfg!(windows) {
        let mut cmd = Command::new("cmd");
        cmd.args(["/c", "exit 1"]);
        cmd
    } else {
        Command::new("false")
    };
    let failed = fails.run().await.expect_err("the program exits 1");
    assert!(!says(failed), "a program that ran and failed");
}

/// Does `path` exist?
///
/// Sudo path uses `sudo -A sh -c 'if test -e "$0"; then printf Y; else
/// printf N; fi' <path>`. The explicit `Y`/`N` verdict on stdout lets
/// us distinguish "file does not exist" from "sudo itself failed":
/// `test -e` exits 1 in both cases, but a sudo-policy failure aborts
/// the shell before either marker is emitted, surfacing as
/// [`CommandError::Failure`] with the `sudo:` stderr attached (or
/// [`CommandError::Spawn`] if `sudo`/`sh` themselves are missing).
pub async fn path_exists(path: &Path, sudo: bool) -> Result<bool, ProbeError> {
    if !fs::tools::starts_a_tool_under_sudo(sudo) {
        return Ok(fs::path_exists(path).await?);
    }
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg("if test -e \"$0\"; then printf Y; else printf N; fi")
        .arg(path);
    let out = cmd.sudo().run().await?;
    parse_yes_no(path, &out)
}

/// Read the file at `path` into a `Vec<u8>`.
///
/// Sudo path uses `sudo -A cat -- <path>`. Stdout is captured verbatim,
/// so the read is binary-safe and matches [`fs::read_file_to_bytes`].
pub async fn read_file_to_bytes(path: &Path, sudo: bool) -> Result<Vec<u8>, ProbeError> {
    if !fs::tools::starts_a_tool_under_sudo(sudo) {
        return Ok(fs::read_file_to_bytes(path).await?);
    }
    let mut cmd = Command::new("cat");
    cmd.arg("--").arg(path);
    Ok(cmd.sudo().run().await?)
}

/// Read the first `most` bytes of the file at `path`, or the whole of a
/// shorter one: a read whose cost the caller bounds, whatever the file
/// has grown to.
///
/// Sudo path uses `sudo -A head -c <most> -- <path>`, binary-safe as
/// [`read_file_to_bytes`] is.
pub async fn read_file_start(path: &Path, most: u64, sudo: bool) -> Result<Vec<u8>, ProbeError> {
    if !fs::tools::starts_a_tool_under_sudo(sudo) {
        return Ok(fs::read_file_start(path, most).await?);
    }
    let mut cmd = Command::new("head");
    cmd.arg("-c").arg(most.to_string()).arg("--").arg(path);
    Ok(cmd.sudo().run().await?)
}

/// Stat `path` and return its raw `st_mode`: file-type bits and perms.
///
/// Sudo path runs the `stat` [`stat_command`] builds for the system. It
/// follows symlinks to match [`fs::get_mode`] (which uses `stat(2)`, not
/// `lstat(2)`). Callers typically mask with `& 0o7777` to compare against
/// a declared mode.
pub async fn get_mode(path: &Path, sudo: bool) -> Result<u32, ProbeError> {
    if !fs::tools::starts_a_tool_under_sudo(sudo) {
        return Ok(fs::get_mode(path).await?);
    }
    stat_under_sudo(StatField::Mode, path).await
}

/// What is at `path`, with a link followed: a regular file, a directory
/// or something else. A build for every system answers, where
/// [`get_mode`] has no Windows case: a path has no `st_mode` there.
///
/// Sudo path reads the kind from the file type bits of the mode
/// [`get_mode`] reads under `sudo`.
pub async fn kind_of(path: &Path, sudo: bool) -> Result<PathKind, ProbeError> {
    if !fs::tools::starts_a_tool_under_sudo(sudo) {
        return Ok(fs::kind_of(path).await?);
    }
    Ok(kind_of_mode(stat_under_sudo(StatField::Mode, path).await?))
}

/// The kind a raw `st_mode` says, by its file type bits: the same on
/// Linux and macOS.
fn kind_of_mode(mode: u32) -> PathKind {
    const TYPE: u32 = 0o170000;
    const REGULAR: u32 = 0o100000;
    const DIRECTORY: u32 = 0o040000;
    match mode & TYPE {
        REGULAR => PathKind::File,
        DIRECTORY => PathKind::Directory,
        _ => PathKind::Other,
    }
}

/// Look up the name of the owning user of `path`, following symlinks.
///
/// Sudo path reads the numeric uid from `stat`, then resolves it with
/// [`User::from_uid`] - matching [`fs::get_owner_user`]'s shape. Returns
/// `Ok(None)` when the uid has no matching entry in the passwd database
/// (orphaned ownership).
#[cfg(unix)]
pub async fn get_owner_user(path: &Path, sudo: bool) -> Result<Option<String>, ProbeError> {
    let user = if sudo {
        let uid = stat_under_sudo(StatField::Uid, path).await?;
        User::from_uid(uid.into()).map_err(|source| ProbeError::ResolveUid { uid, source })?
    } else {
        fs::get_owner_user(path).await?
    };
    Ok(user.map(|user| user.name))
}

/// Mirror of [`get_owner_user`] for gid → `Group`.
#[cfg(unix)]
pub async fn get_owner_group(path: &Path, sudo: bool) -> Result<Option<String>, ProbeError> {
    let group = if sudo {
        let gid = stat_under_sudo(StatField::Gid, path).await?;
        Group::from_gid(gid.into()).map_err(|source| ProbeError::ResolveGid { gid, source })?
    } else {
        fs::get_owner_group(path).await?
    };
    Ok(group.map(|group| group.name))
}

/// What a build for Windows refuses the owner of a path with.
#[cfg(windows)]
const AN_OWNER: NoWindowsCase = NoWindowsCase {
    piece: "the user and the group that own a path",
};

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn get_owner_user(_path: &Path, _sudo: bool) -> Result<Option<String>, ProbeError> {
    Err(AN_OWNER.into())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub async fn get_owner_group(_path: &Path, _sudo: bool) -> Result<Option<String>, ProbeError> {
    Err(AN_OWNER.into())
}

/// One thing `stat` reads of a path.
// A build for Windows reads no owner, so nothing there asks for a uid or
// a gid.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatField {
    /// The raw `st_mode`.
    Mode,
    /// The owner's numeric id.
    Uid,
    /// The group's numeric id.
    Gid,
}

/// `field` of `path` as `sudo -A stat` reads it on the system this build
/// is for, with any link followed.
async fn stat_under_sudo(field: StatField, path: &Path) -> Result<u32, ProbeError> {
    let os = OsKind::BUILT_FOR;
    let out = stat_command(os, field, path)?.sudo().run().await?;
    parse_stat(os, field, path, &out)
}

/// What a Mac's `stat` prints of a path: the raw `st_mode` in hex, then
/// the numeric uid and gid. stat(1) there: `-f` takes the format, `p` is
/// `st_mode` and `X` prints it in hex, `u` and `g` are the two ids.
const MACOS_STAT_FORMAT: &str = "%Xp %u %g";

/// The `stat` that reads `field` of `path`, before it is wrapped in
/// `sudo -A`. `-L` follows a link on both systems.
///
/// Linux: GNU's `-c` takes one format for the one field.
///
/// macOS: stat(1) there has no `-c`. Its `-L` reads a link that leads
/// nowhere as the link itself, where GNU's fails, so every reading
/// there carries the mode, by which [`parse_macos_stat`] refuses such a
/// link.
///
/// Windows: lusid runs no `stat` there. The case takes neither of the
/// others, and refuses by name.
fn stat_command(os: OsKind, field: StatField, path: &Path) -> Result<Command, ProbeError> {
    let mut cmd = Command::new("stat");
    cmd.arg("-L");
    match os {
        OsKind::Linux => cmd.arg("-c").arg(match field {
            StatField::Mode => "%f",
            StatField::Uid => "%u",
            StatField::Gid => "%g",
        }),
        OsKind::Macos => cmd.arg("-f").arg(MACOS_STAT_FORMAT),
        OsKind::Windows => {
            return Err(ProbeError::NoStatOnWindows {
                path: path.to_owned(),
            });
        }
    };
    cmd.arg("--").arg(path);
    Ok(cmd)
}

/// `field` out of what [`stat_command`] printed for `os`.
fn parse_stat(os: OsKind, field: StatField, path: &Path, out: &[u8]) -> Result<u32, ProbeError> {
    match os {
        OsKind::Linux => match field {
            StatField::Mode => parse_hex_mode(path, out),
            StatField::Uid => parse_id(path, out, "uid"),
            StatField::Gid => parse_id(path, out, "gid"),
        },
        OsKind::Macos => {
            let reading = parse_macos_stat(path, out)?;
            Ok(match field {
                StatField::Mode => reading.mode,
                StatField::Uid => reading.uid,
                StatField::Gid => reading.gid,
            })
        }
        OsKind::Windows => Err(ProbeError::NoStatOnWindows {
            path: path.to_owned(),
        }),
    }
}

/// A Mac's `stat` reading of a path, under [`MACOS_STAT_FORMAT`].
#[derive(Debug, PartialEq, Eq)]
struct MacosStat {
    mode: u32,
    uid: u32,
    gid: u32,
}

/// Read what a Mac's `stat -L` printed under [`MACOS_STAT_FORMAT`]. A
/// reading whose kind is a link is of a link that leads nowhere, which
/// `-L` there reads as itself: it is refused as
/// [`ProbeError::LeadsNowhere`], since a reading that follows links has
/// nothing to read there.
fn parse_macos_stat(path: &Path, out: &[u8]) -> Result<MacosStat, ProbeError> {
    const TYPE: u32 = 0o170000;
    const LINK: u32 = 0o120000;
    let unexpected = || ProbeError::UnexpectedOutput {
        path: path.to_path_buf(),
        detail: format!(
            "expected a mode, a uid and a gid from stat, got {:?}",
            String::from_utf8_lossy(out)
        ),
    };
    let text = std::str::from_utf8(out).map_err(|_| unexpected())?;
    let mut fields = text.split_whitespace();
    let (Some(mode), Some(uid), Some(gid), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(unexpected());
    };
    let reading = MacosStat {
        mode: parse_hex_mode(path, mode.as_bytes())?,
        uid: parse_id(path, uid.as_bytes(), "uid")?,
        gid: parse_id(path, gid.as_bytes(), "gid")?,
    };
    if reading.mode & TYPE == LINK {
        return Err(ProbeError::LeadsNowhere {
            path: path.to_path_buf(),
        });
    }
    Ok(reading)
}

/// Classify `path` as a symlink (with target), a non-symlink that
/// exists, or missing - returning the same `SymlinkTarget` variant set
/// that [`fs::probe_symlink`] does.
///
/// Sudo path uses one shell-out: a `sh -c` script that classifies via
/// `[ -L ]`/`[ -e ]` (lstat semantics) and `readlink` (no follow) for
/// the target. We deliberately do not canonicalise the target string;
/// see the [`fs::probe_symlink`] docstring for why drift between a
/// declared and existing-but-different symlink target needs to surface.
///
/// One behavioural difference from the user-mode path: if the symlink
/// is swapped to a regular file between the `[ -L ]` check and
/// `readlink`, the sudo path surfaces a [`CommandError::Failure`]
/// rather than the user-mode path's `EINVAL → NotASymlink`
/// re-classification. The TOCTOU window is microscopic and surfacing
/// the race as an apply-time error is acceptable - the operator can
/// re-run and the second probe sees the regular file.
pub async fn probe_symlink(path: &Path, sudo: bool) -> Result<SymlinkTarget, ProbeError> {
    if !fs::tools::starts_a_tool_under_sudo(sudo) {
        return Ok(fs::probe_symlink(path).await?);
    }
    let mut stat_cmd = Command::new("sh");
    // Distinguish "missing" from "exists, not a symlink" from "is a
    // symlink with target T" in one shot. Without the explicit M/L/F
    // marker the caller can't tell `stat` failing because the path
    // doesn't exist (exit non-zero, empty stdout) from a stat success
    // with empty type (impossible, but the parser would have to guess).
    stat_cmd
        .arg("-c")
        .arg(
            "if [ ! -e \"$0\" ] && [ ! -L \"$0\" ]; then \
                printf M; \
            elif [ -L \"$0\" ]; then \
                printf L; \
                readlink -- \"$0\"; \
            else \
                printf F; \
            fi",
        )
        .arg(path);
    let out = stat_cmd.sudo().run().await?;
    parse_symlink_probe(path, &out)
}

/// List the names of the entries of the directory at `path`, sorted. A
/// symlink to a directory is followed, a name starting with `.` is an
/// entry like any other, and a `path` that is not a directory is an error.
///
/// Sudo path uses `sudo -A find <path>/ -mindepth 1 -maxdepth 1 -print0`.
/// NUL-separated output keeps a name with a newline in it whole. The
/// trailing slash makes the kernel resolve `path` as a directory, so a
/// symlink to one is followed and a regular file fails with `ENOTDIR`,
/// both as `readdir(3)` does on the user-mode path.
pub async fn list_dir(path: &Path, sudo: bool) -> Result<Vec<String>, ProbeError> {
    let mut names = if fs::tools::starts_a_tool_under_sudo(sudo) {
        let out = list_dir_command(path).sudo().run().await?;
        parse_find_entries(path, &out)?
    } else {
        fs::read_dir(path)
            .await?
            .iter()
            .map(|entry| {
                let name = entry.file_name();
                debug_assert!(name.is_some(), "a directory entry has a name");
                entry_name(path, name.unwrap_or_default().as_encoded_bytes())
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    names.sort();
    Ok(names)
}

/// The names of the first `most` entries of the directory at `path`, or
/// of all where it holds fewer, sorted: a listing that gives a caller no
/// more than it bounds, however many entries the directory holds. Which
/// entries come first is the system's to say. A name that is not UTF-8
/// is given with each such byte replaced by U+FFFD, so it is still an
/// entry. It is not the entry's name, so a caller counts such a name as
/// an entry and removes nothing by it. A `path` that is not a directory
/// is an error.
///
/// Sudo path uses `sudo -A sh -c '{ find <path>/ ... -print0; printf
/// S%d $?; } | head -c <bytes>'`, where `<bytes>` is room for `most`
/// names of the longest a directory holds. `head` ends the listing
/// there, which bounds what is handed back and held. It does not bound
/// what `find` reads: GNU find was watched to read a directory of
/// 300,000 entries whole before it printed one. The status after the
/// last name says whether `find` failed, which the pipe would hide.
pub async fn list_dir_start(
    path: &Path,
    most: usize,
    sudo: bool,
) -> Result<Vec<String>, ProbeError> {
    let mut names: Vec<String> = if fs::tools::starts_a_tool_under_sudo(sudo) {
        let out = list_dir_start_command(path, most).sudo().run().await?;
        parse_find_start(path, &out, most)?
    } else {
        let entries = fs::read_dir_start(path, most).await?;
        let name = |entry: &PathBuf| {
            let name = entry.file_name().unwrap_or_default();
            String::from_utf8_lossy(name.as_encoded_bytes()).into_owned()
        };
        entries.iter().map(name).collect()
    };
    names.sort();
    Ok(names)
}

/// The listing behind [`list_dir_start`]'s sudo path, before it is
/// wrapped in `sudo -A`. Split out so a test can run it as the calling
/// user.
fn list_dir_start_command(path: &Path, most: usize) -> Command {
    /// The most bytes of one entry's name, on Linux and macOS.
    const NAME_MAX: usize = 255;
    let dir = path.join("");
    // One record is `<path>/<name>` and a NUL.
    let record = dir.as_os_str().len() + NAME_MAX + 1;
    let bytes = most.saturating_mul(record);
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(
            "{ find \"$0\" -mindepth 1 -maxdepth 1 -print0; printf 'S%d' \"$?\"; } \
             | head -c \"$1\"",
        )
        .arg(dir)
        .arg(bytes.to_string());
    cmd
}

/// Split what [`list_dir_start_command`] printed into at most `most`
/// entry names. What follows the last NUL is the listing's status, or
/// what `head` cut: a cut comes only after `most` whole names, so
/// nothing is missed, and a status other than 0 is an error.
fn parse_find_start(path: &Path, out: &[u8], most: usize) -> Result<Vec<String>, ProbeError> {
    let mut records: Vec<&[u8]> = out.split(|byte| *byte == 0).collect();
    let tail = records.pop().unwrap_or_default();
    if let Some(status) = tail.strip_prefix(b"S")
        && !status.is_empty()
        && status != b"0"
    {
        return Err(ProbeError::UnexpectedOutput {
            path: path.to_path_buf(),
            detail: format!(
                "the directory's listing failed with status {}",
                String::from_utf8_lossy(status)
            ),
        });
    }
    let name = |record: &[u8]| {
        let name = record.rsplit(|byte| *byte == b'/').next().unwrap_or(record);
        String::from_utf8_lossy(name).into_owned()
    };
    Ok(records.into_iter().take(most).map(name).collect())
}

/// The listing behind [`list_dir`]'s sudo path, before it is wrapped in
/// `sudo -A`. Split out so a test can run it as the calling user.
fn list_dir_command(path: &Path) -> Command {
    let mut cmd = Command::new("find");
    // Joining the empty component appends the trailing slash.
    cmd.arg(path.join(""))
        .args(["-mindepth", "1", "-maxdepth", "1", "-print0"]);
    cmd
}

/// Split `find -print0` output into entry names. `find` prints each entry
/// as `<path>/<name>`, and a name holds no `/`, so the name is whatever
/// follows the last one.
fn parse_find_entries(path: &Path, out: &[u8]) -> Result<Vec<String>, ProbeError> {
    out.split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let name = record.rsplit(|byte| *byte == b'/').next().unwrap_or(record);
            if name.is_empty() {
                return Err(ProbeError::UnexpectedOutput {
                    path: path.to_path_buf(),
                    detail: format!(
                        "expected <path>/<name> from directory listing, got {:?}",
                        String::from_utf8_lossy(record)
                    ),
                });
            }
            entry_name(path, name)
        })
        .collect()
}

fn entry_name(path: &Path, name: &[u8]) -> Result<String, ProbeError> {
    match std::str::from_utf8(name) {
        Ok(name) => Ok(name.to_string()),
        Err(_) => Err(ProbeError::NonUtf8EntryName {
            path: path.to_path_buf(),
            name: String::from_utf8_lossy(name).into_owned(),
        }),
    }
}

fn parse_yes_no(path: &Path, out: &[u8]) -> Result<bool, ProbeError> {
    match out {
        b"Y" => Ok(true),
        b"N" => Ok(false),
        _ => Err(ProbeError::UnexpectedOutput {
            path: path.to_path_buf(),
            detail: format!(
                "expected Y/N from existence probe, got {:?}",
                String::from_utf8_lossy(out)
            ),
        }),
    }
}

fn parse_hex_mode(path: &Path, out: &[u8]) -> Result<u32, ProbeError> {
    let s = std::str::from_utf8(out)
        .map_err(|e| ProbeError::UnexpectedOutput {
            path: path.to_path_buf(),
            detail: format!("non-utf8 mode: {e}"),
        })?
        .trim();
    u32::from_str_radix(s, 16).map_err(|e| ProbeError::UnexpectedOutput {
        path: path.to_path_buf(),
        detail: format!("not a hex st_mode {s:?}: {e}"),
    })
}

fn parse_id(path: &Path, out: &[u8], label: &str) -> Result<u32, ProbeError> {
    let s = std::str::from_utf8(out)
        .map_err(|e| ProbeError::UnexpectedOutput {
            path: path.to_path_buf(),
            detail: format!("non-utf8 {label}: {e}"),
        })?
        .trim();
    s.parse::<u32>().map_err(|e| ProbeError::UnexpectedOutput {
        path: path.to_path_buf(),
        detail: format!("not a numeric {label} {s:?}: {e}"),
    })
}

fn parse_symlink_probe(path: &Path, out: &[u8]) -> Result<SymlinkTarget, ProbeError> {
    match out.split_first() {
        Some((b'M', [])) => Ok(SymlinkTarget::Missing),
        Some((b'F', [])) => Ok(SymlinkTarget::NotASymlink),
        Some((b'L', rest)) => {
            // `readlink` always trails its output with a newline; strip it
            // so the target round-trips byte-equal to what the planner
            // stored.
            let target = strip_trailing_newline(rest);
            let target_str =
                std::str::from_utf8(target).map_err(|e| ProbeError::UnexpectedOutput {
                    path: path.to_path_buf(),
                    detail: format!("non-utf8 symlink target: {e}"),
                })?;
            Ok(SymlinkTarget::Symlink(PathBuf::from(target_str)))
        }
        _ => Err(ProbeError::UnexpectedOutput {
            path: path.to_path_buf(),
            detail: format!(
                "expected M/F/L marker from symlink probe, got {:?}",
                String::from_utf8_lossy(out)
            ),
        }),
    }
}

fn strip_trailing_newline(bytes: &[u8]) -> &[u8] {
    if bytes.last() == Some(&b'\n') {
        &bytes[..bytes.len() - 1]
    } else {
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn the_kind_of_a_mode_is_read_from_its_file_type_bits() {
        assert_eq!(kind_of_mode(0o100644), PathKind::File);
        assert_eq!(kind_of_mode(0o104755), PathKind::File);
        assert_eq!(kind_of_mode(0o040755), PathKind::Directory);
        assert_eq!(kind_of_mode(0o041777), PathKind::Directory);
        // A pipe, a socket and a link that `stat -L` could not follow.
        for other in [0o010644, 0o140755, 0o120777] {
            assert_eq!(kind_of_mode(other), PathKind::Other, "{other:o}");
        }
    }

    fn p() -> &'static Path {
        Path::new("/probe/target")
    }

    #[test]
    fn parse_yes_no_accepts_y_n() {
        assert!(parse_yes_no(p(), b"Y").unwrap());
        assert!(!parse_yes_no(p(), b"N").unwrap());
    }

    #[test]
    fn parse_yes_no_rejects_anything_else() {
        // Defensive: trailing newline is rejected so we'd notice if the
        // shell ever started appending one to `printf`.
        assert!(matches!(
            parse_yes_no(p(), b"Y\n"),
            Err(ProbeError::UnexpectedOutput { .. })
        ));
        assert!(matches!(
            parse_yes_no(p(), b""),
            Err(ProbeError::UnexpectedOutput { .. })
        ));
    }

    #[test]
    fn parse_hex_mode_strips_trailing_newline() {
        // `stat` always trails its output with `\n`; the parser must
        // ignore that to match `fs::get_mode`.
        let mode = parse_hex_mode(p(), b"81a4\n").unwrap();
        assert_eq!(mode & 0o7777, 0o644);
    }

    #[test]
    fn parse_hex_mode_handles_full_st_mode() {
        // Symlink raw mode: file-type bits 0xa000 + perms 0o777.
        let mode = parse_hex_mode(p(), b"a1ff").unwrap();
        assert_eq!(mode, 0xa1ff);
    }

    #[test]
    fn parse_hex_mode_rejects_non_hex() {
        assert!(matches!(
            parse_hex_mode(p(), b"gxyz"),
            Err(ProbeError::UnexpectedOutput { .. })
        ));
    }

    #[test]
    fn parse_id_strips_trailing_newline() {
        assert_eq!(parse_id(p(), b"1000\n", "uid").unwrap(), 1000);
        assert_eq!(parse_id(p(), b"0", "gid").unwrap(), 0);
    }

    #[test]
    fn stat_reads_a_field_with_each_system_s_own_arguments() {
        let stat = |os, field| stat_command(os, field, p()).unwrap().to_string();
        assert_eq!(
            stat(OsKind::Linux, StatField::Mode),
            "stat -L -c '%f' -- /probe/target"
        );
        assert_eq!(
            stat(OsKind::Linux, StatField::Uid),
            "stat -L -c '%u' -- /probe/target"
        );
        assert_eq!(
            stat(OsKind::Linux, StatField::Gid),
            "stat -L -c '%g' -- /probe/target"
        );
        for field in [StatField::Mode, StatField::Uid, StatField::Gid] {
            assert_eq!(
                stat(OsKind::Macos, field),
                "stat -L -f '%Xp %u %g' -- /probe/target"
            );
        }

        // Windows has no case yet, and is refused by name.
        for field in [StatField::Mode, StatField::Uid, StatField::Gid] {
            let refused = stat_command(OsKind::Windows, field, p()).unwrap_err();
            assert!(
                matches!(&refused, ProbeError::NoStatOnWindows { path } if path == p()),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn stat_for_macos_takes_no_flag_gnu_alone_has() {
        for field in [StatField::Mode, StatField::Uid, StatField::Gid] {
            let line = stat_command(OsKind::Macos, field, p()).unwrap().to_string();
            for word in line.split_whitespace() {
                assert_ne!(word, "-c", "{line}");
                assert!(!word.starts_with("--") || word == "--", "{line}");
            }
        }
    }

    /// The file's reading and the link's were recorded on a Mac, of macOS
    /// 26.6.2, as `stat -L -f '%Xp %u %g'` printed them there byte for
    /// byte. The directory's is in their form, root's.
    #[test]
    fn a_macos_stat_reading_parses_for_a_file_and_a_directory_and_is_refused_for_a_link_and_a_path_that_is_not_there()
     {
        let file = parse_macos_stat(p(), b"81a4 501 20\n").unwrap();
        assert_eq!(
            file,
            MacosStat {
                mode: 0o100644,
                uid: 501,
                gid: 20
            }
        );
        let directory = parse_macos_stat(p(), b"41ed 0 0\n").unwrap();
        assert_eq!(
            directory,
            MacosStat {
                mode: 0o040755,
                uid: 0,
                gid: 0
            }
        );
        // `-L` there reads a link that leads nowhere as the link.
        assert!(matches!(
            parse_macos_stat(p(), b"a1ed 501 20\n"),
            Err(ProbeError::LeadsNowhere { .. })
        ));
        // `stat` prints nothing of a path that is not there, and fails.
        assert!(matches!(
            parse_macos_stat(p(), b""),
            Err(ProbeError::UnexpectedOutput { .. })
        ));
        for torn in [
            &b"81a4 501\n"[..],
            b"81a4 501 20 0\n",
            b"-rw-r--r-- 501 20\n",
        ] {
            assert!(
                matches!(
                    parse_macos_stat(p(), torn),
                    Err(ProbeError::UnexpectedOutput { .. })
                ),
                "{torn:?}"
            );
        }
    }

    #[test]
    fn each_field_is_read_out_of_each_system_s_reading() {
        let read = |os, field, out: &[u8]| parse_stat(os, field, p(), out).unwrap();
        assert_eq!(read(OsKind::Linux, StatField::Mode, b"81a4\n"), 0o100644);
        assert_eq!(read(OsKind::Linux, StatField::Uid, b"501\n"), 501);
        assert_eq!(read(OsKind::Linux, StatField::Gid, b"20\n"), 20);
        let reading = b"81a4 501 20\n";
        assert_eq!(read(OsKind::Macos, StatField::Mode, reading), 0o100644);
        assert_eq!(read(OsKind::Macos, StatField::Uid, reading), 501);
        assert_eq!(read(OsKind::Macos, StatField::Gid, reading), 20);
    }

    /// `field` of `path` as this machine's own `stat` reads it, with no
    /// `sudo`: the case of the system this build is for.
    // Rests on `stat`, which Unix alone has.
    #[cfg(unix)]
    async fn stat_here(field: StatField, path: &Path) -> Result<u32, ProbeError> {
        let os = OsKind::BUILT_FOR;
        let out = stat_command(os, field, path)?.run().await?;
        parse_stat(os, field, path, &out)
    }

    // Rests on `stat`, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn stat_for_this_system_reads_what_the_path_without_sudo_reads() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        tokio::fs::write(&file, b"x").await.unwrap();
        assert_eq!(
            stat_here(StatField::Mode, &file).await.unwrap(),
            fs::get_mode(&file).await.unwrap()
        );
        let uid = fs::get_owner_user(&file).await.unwrap().unwrap().uid;
        assert_eq!(
            stat_here(StatField::Uid, &file).await.unwrap(),
            uid.as_raw()
        );
        let gid = fs::get_owner_group(&file).await.unwrap().unwrap().gid;
        assert_eq!(
            stat_here(StatField::Gid, &file).await.unwrap(),
            gid.as_raw()
        );
    }

    /// GNU's `stat -L` fails on such a link. A Mac's reads the link
    /// itself, and the reading is refused by its kind.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn stat_for_this_system_reads_nothing_of_a_link_that_leads_nowhere() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("to-nowhere");
        tokio::fs::symlink("nowhere", &link).await.unwrap();

        for field in [StatField::Mode, StatField::Uid, StatField::Gid] {
            let refused = stat_here(field, &link).await.unwrap_err();
            let as_this_system_does = match OsKind::BUILT_FOR {
                OsKind::Linux => matches!(refused, ProbeError::Command(_)),
                OsKind::Macos => matches!(refused, ProbeError::LeadsNowhere { .. }),
                OsKind::Windows => panic!("lusid runs no `stat` on Windows: {refused:?}"),
            };
            assert!(as_this_system_does, "{refused:?}");
        }
    }

    #[test]
    fn parse_id_rejects_non_numeric() {
        assert!(matches!(
            parse_id(p(), b"root", "uid"),
            Err(ProbeError::UnexpectedOutput { .. })
        ));
    }

    #[test]
    fn parse_symlink_probe_missing() {
        assert!(matches!(
            parse_symlink_probe(p(), b"M").unwrap(),
            SymlinkTarget::Missing
        ));
    }

    #[test]
    fn parse_symlink_probe_not_a_symlink() {
        assert!(matches!(
            parse_symlink_probe(p(), b"F").unwrap(),
            SymlinkTarget::NotASymlink
        ));
    }

    #[test]
    fn parse_symlink_probe_symlink_strips_trailing_newline() {
        // `readlink` always trails the target with `\n`; the parser
        // strips it so the recovered target round-trips byte-equal to
        // the path the planner stored.
        let target = parse_symlink_probe(p(), b"L/etc/foo\n").unwrap();
        assert!(matches!(target, SymlinkTarget::Symlink(t) if t == *"/etc/foo"));
    }

    #[test]
    fn parse_symlink_probe_symlink_without_trailing_newline_works_too() {
        // Defence in depth: even if a future busybox readlink stops
        // appending the newline, we still hand back the right target.
        let target = parse_symlink_probe(p(), b"L/etc/foo").unwrap();
        assert!(matches!(target, SymlinkTarget::Symlink(t) if t == *"/etc/foo"));
    }

    #[test]
    fn parse_symlink_probe_rejects_unknown_marker() {
        assert!(matches!(
            parse_symlink_probe(p(), b"Xanything"),
            Err(ProbeError::UnexpectedOutput { .. })
        ));
        assert!(matches!(
            parse_symlink_probe(p(), b""),
            Err(ProbeError::UnexpectedOutput { .. })
        ));
    }

    #[test]
    fn parse_find_entries_takes_the_name_after_the_last_slash() {
        // A name with a newline in it stays one entry, and a trailing
        // slash on the listed path changes nothing.
        let names =
            parse_find_entries(p(), b"/probe/target/ada\0/probe/target//two\nlines\0").unwrap();
        assert_eq!(names, vec!["ada".to_string(), "two\nlines".to_string()]);
    }

    #[test]
    fn parse_find_entries_of_an_empty_directory_is_empty() {
        assert!(parse_find_entries(p(), b"").unwrap().is_empty());
    }

    #[test]
    fn parse_find_entries_rejects_a_record_with_no_name() {
        assert!(matches!(
            parse_find_entries(p(), b"/probe/target/\0"),
            Err(ProbeError::UnexpectedOutput { .. })
        ));
    }

    #[test]
    fn parse_find_entries_names_a_non_utf8_entry() {
        match parse_find_entries(p(), b"/probe/target/caf\xe9\0") {
            Err(ProbeError::NonUtf8EntryName { name, .. }) => assert_eq!(name, "caf\u{fffd}"),
            other => panic!("expected NonUtf8EntryName, got {other:?}"),
        }
    }

    // --- Behavioural tests for the non-sudo path (sudo=false) ----------
    //
    // These cover the most common cases - the sudo=true path is exercised
    // by the per-resource integration through `lusid-apply` and isn't
    // reproducible in a unit test without escalating to sudo.

    #[tokio::test]
    async fn path_exists_without_sudo_matches_fs() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("present");
        let missing = dir.path().join("missing");
        tokio::fs::write(&present, b"x").await.unwrap();

        assert!(path_exists(&present, false).await.unwrap());
        assert!(!path_exists(&missing, false).await.unwrap());
    }

    #[tokio::test]
    async fn read_file_to_bytes_without_sudo_matches_fs() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f");
        tokio::fs::write(&f, b"hello").await.unwrap();
        assert_eq!(read_file_to_bytes(&f, false).await.unwrap(), b"hello");
    }

    // Rests on a file's mode, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn get_mode_without_sudo_matches_fs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f");
        tokio::fs::write(&f, b"x").await.unwrap();
        tokio::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o640))
            .await
            .unwrap();
        let mode = get_mode(&f, false).await.unwrap() & 0o7777;
        assert_eq!(mode, 0o640);
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn probe_symlink_without_sudo_matches_fs() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let link = dir.path().join("link");
        let missing = dir.path().join("missing");
        tokio::fs::write(&target, b"x").await.unwrap();
        tokio::fs::symlink(&target, &link).await.unwrap();

        match probe_symlink(&link, false).await.unwrap() {
            SymlinkTarget::Symlink(t) => assert_eq!(t, target),
            other => panic!("expected Symlink, got {other:?}"),
        }
        assert!(matches!(
            probe_symlink(&target, false).await.unwrap(),
            SymlinkTarget::NotASymlink
        ));
        assert!(matches!(
            probe_symlink(&missing, false).await.unwrap(),
            SymlinkTarget::Missing
        ));
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    async fn listed_fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("zeta"), b"x")
            .await
            .unwrap();
        tokio::fs::write(dir.path().join(".hidden"), b"x")
            .await
            .unwrap();
        tokio::fs::create_dir(dir.path().join("nested"))
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("nested/inner"), b"x")
            .await
            .unwrap();
        tokio::fs::symlink("/nowhere", dir.path().join("dangling"))
            .await
            .unwrap();
        dir
    }

    // Rests on a symlink, as the fixture it lists does.
    #[cfg(unix)]
    const LISTED: [&str; 4] = [".hidden", "dangling", "nested", "zeta"];

    /// The sudo path's own listing, run here as the calling user: the same
    /// `find` and the same parser, without the `sudo -A` in front.
    async fn list_dir_by_command(path: &Path) -> Result<Vec<String>, ProbeError> {
        let out = list_dir_command(path).run().await?;
        let mut names = parse_find_entries(path, &out)?;
        names.sort();
        Ok(names)
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn list_dir_names_every_entry_sorted_on_both_paths() {
        let dir = listed_fixture().await;
        assert_eq!(list_dir(dir.path(), false).await.unwrap(), LISTED);
        assert_eq!(list_dir_by_command(dir.path()).await.unwrap(), LISTED);
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn list_dir_follows_a_symlink_to_the_directory_on_both_paths() {
        let dir = listed_fixture().await;
        let outer = tempfile::tempdir().unwrap();
        let link = outer.path().join("link");
        tokio::fs::symlink(dir.path(), &link).await.unwrap();

        assert_eq!(list_dir(&link, false).await.unwrap(), LISTED);
        assert_eq!(list_dir_by_command(&link).await.unwrap(), LISTED);
    }

    /// A regular file at the path is an error on both paths, never an
    /// empty listing that would read as a directory with nothing in it.
    #[tokio::test]
    async fn list_dir_refuses_a_path_that_is_not_a_directory_on_both_paths() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        tokio::fs::write(&file, b"x").await.unwrap();

        assert!(matches!(
            list_dir(&file, false).await,
            Err(ProbeError::Fs(_))
        ));
        assert!(matches!(
            list_dir_by_command(&file).await,
            Err(ProbeError::Command(CommandError::Failure { .. }))
        ));
    }

    /// The sudo path's own bounded listing, run here as the calling
    /// user, as [`list_dir_by_command`] runs the whole one.
    // Rests on `sh`, `find` and `head`, as the tests that use it do.
    #[cfg(unix)]
    async fn list_dir_start_by_command(
        path: &Path,
        most: usize,
    ) -> Result<Vec<String>, ProbeError> {
        let out = list_dir_start_command(path, most).run().await?;
        let mut names = parse_find_start(path, &out, most)?;
        names.sort();
        Ok(names)
    }

    /// A bounded listing gives no more names than it was asked for, each
    /// an entry of the directory, every entry where the directory holds
    /// fewer, and none of an empty one.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn list_dir_start_names_no_more_entries_than_asked_on_both_paths() {
        let dir = listed_fixture().await;
        let empty = tempfile::tempdir().unwrap();
        for most in [1, 2, 4, 5] {
            let listings = [
                list_dir_start(dir.path(), most, false).await.unwrap(),
                list_dir_start_by_command(dir.path(), most).await.unwrap(),
            ];
            for names in listings {
                assert_eq!(names.len(), most.min(LISTED.len()), "{most}: {names:?}");
                assert!(names.iter().all(|name| LISTED.contains(&name.as_str())));
                assert!(names.is_sorted(), "{names:?}");
            }
        }
        assert!(
            list_dir_start(empty.path(), 1, false)
                .await
                .unwrap()
                .is_empty()
        );
        let by_command = list_dir_start_by_command(empty.path(), 1).await.unwrap();
        assert!(by_command.is_empty());
    }

    /// A listing that failed is an error on both paths, never an empty
    /// listing that would read as a directory with nothing in it: the
    /// pipe to `head` hides the exit of `find`, so its status is read.
    // Rests on `sh`, `find` and `head`, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn list_dir_start_refuses_a_path_that_is_not_a_directory_on_both_paths() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        tokio::fs::write(&file, b"x").await.unwrap();

        assert!(matches!(
            list_dir_start(&file, 1, false).await,
            Err(ProbeError::Fs(_))
        ));
        assert!(matches!(
            list_dir_start_by_command(&file, 1).await,
            Err(ProbeError::UnexpectedOutput { .. })
        ));
    }

    /// What `head` cut is no name: only a record that ends in a NUL is
    /// one, and a status that was cut short of its digits is no failure.
    #[test]
    fn parse_find_start_reads_whole_records_and_the_status_after_them() {
        let names = |out: &[u8], most| parse_find_start(p(), out, most).unwrap();
        assert_eq!(names(b"/d/a\0/d/b\0S0", 3), ["a", "b"]);
        assert_eq!(names(b"/d/a\0/d/b\0S0", 1), ["a"]);
        assert_eq!(names(b"/d/a\0/d/b", 3), ["a"]);
        assert_eq!(names(b"/d/a\0S", 3), ["a"]);
        assert!(names(b"S0", 3).is_empty());
        assert_eq!(names(b"/d/caf\xe9\0S0", 3), ["caf\u{fffd}"]);
        assert!(matches!(
            parse_find_start(p(), b"/d/a\0S1", 3),
            Err(ProbeError::UnexpectedOutput { .. })
        ));
    }

    // Rests on a file system that takes a name that is not UTF-8, as
    // Linux's do: macOS's APFS refuses one.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn list_dir_refuses_a_non_utf8_entry_by_name() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join(OsStr::from_bytes(b"caf\xe9")), b"x")
            .await
            .unwrap();

        assert!(matches!(
            list_dir(dir.path(), false).await,
            Err(ProbeError::NonUtf8EntryName { .. })
        ));
    }
}
