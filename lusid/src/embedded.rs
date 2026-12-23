//! Embedded `lusid-apply` binaries, keyed by the system and the
//! architecture each was built for.
//!
//! At build time, [`build.rs`](../../build.rs) copies the prebuilt
//! `lusid-apply` binaries it finds into `OUT_DIR`, one per system and
//! architecture this build embeds a worker for (its header says which, and
//! where it looks), and emits `cargo:rustc-cfg=embedded_apply_<os>_<arch>`
//! for each it found. This module guards the `include_bytes!` calls behind
//! those cfgs so a dev build with no env vars set compiles without needing
//! placeholder files.
//!
//! Two entry points:
//!
//! - [`embedded_lusid_apply`] returns the static bytes for a system and an
//!   architecture. Used by runs in a dev VM, over SSH and into a root,
//!   which put the bytes on their machine as
//!   [`Volume::FileBytes`](crate::reach::Volume::FileBytes) wrapped in
//!   `Cow::Borrowed` - no copy of the ~10–30 MB blob per apply.
//! - [`resolve_or_extract_here`] writes the worker for the system and the
//!   architecture `lusid` itself was built for into lusid's cache
//!   directory and returns where it lies. Used by runs on this machine,
//!   which spawn `lusid-apply` as a subprocess.
//!
//! Whoever can write the unpacked worker runs as the person who starts
//! `lusid`. On Linux and on macOS the cache is the user's own by its
//! place, and the worker is written beside its path and renamed over it,
//! which takes nothing from a worker that runs from there. Windows
//! refuses a rename over a running program, and holds a directory to
//! its user by no mode, so its case differs: `unpack_held`, which a
//! build for Windows alone holds, and the plain functions it decides by,
//! which every system builds and tests.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use displaydoc::Display;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::fs;
#[cfg(unix)]
use tokio::io::AsyncWriteExt;
use tracing::{debug, instrument};

use lusid_apply::NotAlone;
#[cfg(windows)]
use lusid_apply::{HeldAlone, NotHeld, Shares};

use lusid_ctx::{Paths, PathsError};
use lusid_system::{Arch, OsKind};

/// A worker this build embeds: the system and the architecture it was
/// built for, and its bytes.
type Embedded = (OsKind, Arch, &'static [u8]);

/// Every worker this build embeds. `build.rs` says which a build looks
/// for: a build for Linux those of Linux, and a build for macOS or for
/// Windows the one of its own architecture.
static EMBEDDED: &[Embedded] = &[
    #[cfg(embedded_apply_linux_x86_64)]
    (
        OsKind::Linux,
        Arch::X86_64,
        include_bytes!(env!("LUSID_APPLY_OUT_LINUX_X86_64")),
    ),
    #[cfg(embedded_apply_linux_aarch64)]
    (
        OsKind::Linux,
        Arch::Aarch64,
        include_bytes!(env!("LUSID_APPLY_OUT_LINUX_AARCH64")),
    ),
    #[cfg(embedded_apply_macos_x86_64)]
    (
        OsKind::Macos,
        Arch::X86_64,
        include_bytes!(env!("LUSID_APPLY_OUT_MACOS_X86_64")),
    ),
    #[cfg(embedded_apply_macos_aarch64)]
    (
        OsKind::Macos,
        Arch::Aarch64,
        include_bytes!(env!("LUSID_APPLY_OUT_MACOS_AARCH64")),
    ),
    #[cfg(embedded_apply_windows_x86_64)]
    (
        OsKind::Windows,
        Arch::X86_64,
        include_bytes!(env!("LUSID_APPLY_OUT_WINDOWS_X86_64")),
    ),
    #[cfg(embedded_apply_windows_aarch64)]
    (
        OsKind::Windows,
        Arch::Aarch64,
        include_bytes!(env!("LUSID_APPLY_OUT_WINDOWS_AARCH64")),
    ),
];

#[derive(Error, Debug, Display)]
pub enum EmbeddedError {
    /// no lusid-apply was embedded for {os} on {arch}; stage the worker built for that system and architecture, then rebuild lusid (see lusid/build.rs, and the `justfile` for the recipe of each system)
    NotEmbedded { os: OsKind, arch: Arch },

    /// failed to determine lusid's cache directory, where the worker of a run on this machine is written: {0}
    CacheDir(#[source] PathsError),

    /// failed to create cache directory at {path}
    CreateCacheDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// failed to write extracted lusid-apply to {path}
    WriteExtracted {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// failed to rename {tmp} to {target}
    Rename {
        tmp: PathBuf,
        target: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// failed to set executable permissions on {path}
    Chmod {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// the cache directory lusid unpacks its worker into, {path}, cannot be opened or read: {source}
    ReadCache {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// the account lusid runs as cannot be read, which {path} in the cache lusid unpacks its worker into is held to: {source}
    Account {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// the cache directory lusid unpacks its worker into, {path}, is not a directory that only the account lusid runs as can write: {why}. Whoever can write there writes the worker lusid starts, so no worker is started from it. Remove the directory, and lusid makes it again
    CacheNotAlone {
        path: PathBuf,
        #[source]
        why: NotAlone,
    },

    /// the file {path} in the cache directory lusid unpacks its worker into is not a file that only the account lusid runs as can write: {why}. Another account holds a right to it or may have written it, so lusid starts no worker from there. Remove the directory it is in, and lusid unpacks its worker again
    CachedNotAlone {
        path: PathBuf,
        #[source]
        why: NotAlone,
    },

    /// the file {path} in lusid's cache cannot be opened, locked or read: {source}
    ReadCached {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// the cached worker {path} does not hold the worker this lusid embeds, and cannot be removed to write it again: {source}
    RemoveCached {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// the cached worker {path} does not hold the worker this lusid embeds, just after lusid wrote it there
    NotTheWorker { path: PathBuf },
}

/// Return the embedded `lusid-apply` bytes for the system `os` and the
/// architecture `arch`, or `NotEmbedded` if the current build did not
/// include a binary for the two.
pub fn embedded_lusid_apply(os: OsKind, arch: Arch) -> Result<&'static [u8], EmbeddedError> {
    picked(EMBEDDED, os, arch)
}

/// The worker among `embedded` that was built for `os` and `arch`: both
/// are held, so a worker for another system of the same architecture is
/// never started in its place. Where there is none the error names both.
fn picked(embedded: &[Embedded], os: OsKind, arch: Arch) -> Result<&'static [u8], EmbeddedError> {
    embedded
        .iter()
        .find(|(for_os, for_arch, _)| (*for_os, *for_arch) == (os, arch))
        .map(|(_, _, bytes)| *bytes)
        .ok_or(EmbeddedError::NotEmbedded { os, arch })
}

/// The worker of a run on this machine, unpacked into lusid's cache.
#[derive(Debug)]
pub struct Unpacked {
    /// The file a worker is started from.
    pub path: PathBuf,

    /// What holds the worker where it was checked, on Windows, until this
    /// is dropped: the directory it lies in, and its own file.
    #[cfg(windows)]
    _held: (HeldAlone, std::fs::File),
}

/// Materialize on disk the embedded `lusid-apply` for the system and the
/// architecture `lusid` itself was built for, and return where it lies:
/// the worker of a run on this machine.
///
/// On Linux and on macOS it always overwrites - a ~10 MB rewrite per run
/// on this machine is negligible, and avoids subtle freshness bugs (a
/// length-only check would false-match a stale file of the same size).
/// On Windows it writes only where the file does not hold the worker
/// already, since a worker that runs cannot be written over
/// (`unpack_held`).
#[instrument(level = "debug")]
pub async fn resolve_or_extract_here() -> Result<Unpacked, EmbeddedError> {
    let (os, arch) = (OsKind::BUILT_FOR, Arch::get());
    let bytes = embedded_lusid_apply(os, arch)?;
    let cache = Paths::create_cache_dir().map_err(EmbeddedError::CacheDir)?;
    let dir = worker_dir(os, &cache, arch);
    fs::create_dir_all(&dir)
        .await
        .map_err(|source| EmbeddedError::CreateCacheDir {
            path: dir.clone(),
            source,
        })?;

    let unpacked = unpack(dir, worker_name(os, bytes), bytes).await?;
    debug!(os = %os, arch = %arch, path = %unpacked.path.display(), "extracted embedded lusid-apply");
    Ok(unpacked)
}

/// Linux's and macOS's case: `bytes` are written to a file beside `name`
/// in `dir` and renamed over it. A worker that runs from that path keeps
/// the file it was started from.
#[cfg(unix)]
async fn unpack(
    dir: PathBuf,
    name: String,
    bytes: &'static [u8],
) -> Result<Unpacked, EmbeddedError> {
    let target = dir.join(&name);
    let tmp = dir.join(format!(".{name}.tmp.{}", std::process::id()));

    write_executable(&tmp, bytes).await?;

    fs::rename(&tmp, &target)
        .await
        .map_err(|source| EmbeddedError::Rename {
            tmp: tmp.clone(),
            target: target.clone(),
            source,
        })?;
    Ok(Unpacked { path: target })
}

/// Windows's case: [`unpack_held`], on a thread that may block. It waits
/// on a lock and reads the worker's file whole.
#[cfg(windows)]
async fn unpack(
    dir: PathBuf,
    name: String,
    bytes: &'static [u8],
) -> Result<Unpacked, EmbeddedError> {
    match tokio::task::spawn_blocking(move || unpack_held(&dir, &name, bytes)).await {
        Ok(unpacked) => unpacked,
        Err(panicked) => std::panic::resume_unwind(panicked.into_panic()),
    }
}

#[cfg(unix)]
async fn write_executable(path: &std::path::Path, bytes: &[u8]) -> Result<(), EmbeddedError> {
    use std::os::unix::fs::PermissionsExt;

    let mut file =
        fs::File::create(path)
            .await
            .map_err(|source| EmbeddedError::WriteExtracted {
                path: path.to_path_buf(),
                source,
            })?;
    file.write_all(bytes)
        .await
        .map_err(|source| EmbeddedError::WriteExtracted {
            path: path.to_path_buf(),
            source,
        })?;
    file.flush()
        .await
        .map_err(|source| EmbeddedError::WriteExtracted {
            path: path.to_path_buf(),
            source,
        })?;
    drop(file);

    let permissions = std::fs::Permissions::from_mode(0o755);
    fs::set_permissions(path, permissions)
        .await
        .map_err(|source| EmbeddedError::Chmod {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(())
}

/// The file in the worker's directory that one unpacking at a time holds
/// a lock on, on Windows. It is made there and left.
#[cfg(any(windows, test))]
const UNPACK_LOCK: &str = "unpack.lock";

/// Windows's case of the unpacking. Read on Windows 11 26H2 on
/// 2026-12-23, by Rust's own calls: a rename over a running program's
/// file was refused with the system's error 5, as a removal of it was,
/// and a write to it with 32. A file held open to read, sharing reads
/// alone, was opened to read by a second handle and started as a
/// program, and was not written, removed or renamed by anyone.
///
/// - `dir` is opened itself and held as this account's alone, by its
///   owner and its access list ([`HeldAlone`]). Everything is then
///   opened under the path the system gives for that handle.
/// - One unpacking at a time holds the lock on [`UNPACK_LOCK`] there, so
///   no start reads a worker another start is writing.
/// - The worker's file is named for its bytes ([`worker_name`]), so two
///   builds of `lusid` under one version never want one name. It is
///   opened itself, never through a link, held to this account alone as
///   the directory is, and compared whole with `bytes`. Its handle
///   shares reads alone and is kept in what this returns: from the
///   comparison until that is dropped nothing writes, removes or renames
///   the file. Once it runs the system refuses a write, a removal and a
///   rename over it, whoever holds it: a rename of it aside is refused
///   by the kept handle alone.
/// - Where it is not there or holds other bytes, it is removed and
///   written in place, and opened and compared once more. A file that
///   is another account's to write is refused by name, never replaced.
/// - A start that wrote the worker removes each worker of another build
///   it can ([`is_another_build_s`]). One that runs, or that a start
///   holds, refuses the removal and is left.
#[cfg(windows)]
fn unpack_held(dir: &Path, name: &str, bytes: &[u8]) -> Result<Unpacked, EmbeddedError> {
    use std::io::ErrorKind;

    let held = HeldAlone::open(dir).map_err(|refused| {
        let path = dir.to_owned();
        match refused {
            NotHeld::Unread(source) => EmbeddedError::ReadCache { path, source },
            NotHeld::Account(source) => EmbeddedError::Account { path, source },
            NotHeld::NotAlone(why) => EmbeddedError::CacheNotAlone { path, why },
        }
    })?;
    let path = held.lies_at().join(name);
    let lock = locked(&held)?;

    let mut wrote = false;
    let worker = loop {
        let read = &mut std::fs::OpenOptions::new();
        match own_file(&held, name, read.read(true), Shares::Reads) {
            Ok(mut worker) => {
                let same = same_bytes(&mut worker, bytes);
                if same.map_err(|source| read_cached(&path, source))? {
                    break worker;
                }
            }
            Err(EmbeddedError::ReadCached { source, .. })
                if source.kind() == ErrorKind::NotFound => {}
            Err(refused) => return Err(refused),
        }
        if wrote {
            return Err(EmbeddedError::NotTheWorker { path });
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(source) if source.kind() == ErrorKind::NotFound => {}
            Err(source) => return Err(EmbeddedError::RemoveCached { path, source }),
        }
        write_new(&path, bytes)?;
        wrote = true;
    };
    if wrote {
        remove_other_builds(held.lies_at(), name);
    }
    drop(lock);
    Ok(Unpacked {
        path,
        _held: (held, worker),
    })
}

/// The lock of one unpacking, taken on [`UNPACK_LOCK`] in `held` and
/// given back as what this returns is dropped. It waits for an
/// unpacking that holds it, which lasts as long as one write of the
/// worker. The lock goes with its holder's process, however that ends.
#[cfg(windows)]
fn locked(held: &HeldAlone) -> Result<std::fs::File, EmbeddedError> {
    let path = held.lies_at().join(UNPACK_LOCK);
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    let lock = own_file(held, UNPACK_LOCK, &mut options, Shares::ReadsAndWrites)?;
    match lock.try_lock() {
        Ok(()) => return Ok(lock),
        Err(std::fs::TryLockError::WouldBlock) => {
            // Said where it shows, since a holder that is suspended
            // would else read as a `lusid` that hangs.
            tracing::warn!(lock = %path.display(), "another lusid is unpacking its worker: this one waits for its lock");
        }
        Err(std::fs::TryLockError::Error(source)) => return Err(read_cached(&path, source)),
    }
    lock.lock().map_err(|source| read_cached(&path, source))?;
    Ok(lock)
}

/// Open the file `name` in `held` with `options`, sharing what `shares`
/// says, and hold that what was opened is this account's alone, the
/// file itself and no link ([`HeldAlone::open_file`]).
#[cfg(windows)]
fn own_file(
    held: &HeldAlone,
    name: &str,
    options: &mut std::fs::OpenOptions,
    shares: Shares,
) -> Result<std::fs::File, EmbeddedError> {
    let path = held.lies_at().join(name);
    let opened = held.open_file(name, options, shares);
    opened.map_err(|refused| match refused {
        NotHeld::Unread(source) => EmbeddedError::ReadCached { path, source },
        NotHeld::Account(source) => EmbeddedError::Account { path, source },
        NotHeld::NotAlone(why) => EmbeddedError::CachedNotAlone { path, why },
    })
}

#[cfg(windows)]
fn read_cached(path: &Path, source: std::io::Error) -> EmbeddedError {
    EmbeddedError::ReadCached {
        path: path.to_owned(),
        source,
    }
}

/// Write `bytes` as a new file at `path`, which takes the list of the
/// held directory it is made in. Refused where a file stands there.
#[cfg(windows)]
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), EmbeddedError> {
    use std::io::Write as _;

    let unwritten = |source| EmbeddedError::WriteExtracted {
        path: path.to_owned(),
        source,
    };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(unwritten)?;
    file.write_all(bytes).map_err(unwritten)?;
    file.sync_all().map_err(unwritten)
}

/// Remove each worker of another build from `dir`, where the system
/// lets it go. One that runs, or that another `lusid` holds as it
/// starts it, refuses and is left for a later start. It cannot fail a
/// start, so it logs what goes wrong, and an entry that cannot be read
/// is passed over as one that is no worker.
#[cfg(windows)]
fn remove_other_builds(dir: &Path, own: &str) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            debug!(%error, dir = %dir.display(), "the cache was not read for the workers of other builds");
            return;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|name| is_another_build_s(name, own))
        {
            continue;
        }
        if let Err(error) = std::fs::remove_file(entry.path()) {
            debug!(%error, path = %entry.path().display(), "the worker of another build was left in the cache");
        }
    }
}

/// Whether `reader` holds exactly `bytes`. It reads no further than one
/// byte past them, so what it costs is bounded by the embedded worker,
/// whatever stands in the cache.
#[cfg(any(windows, test))]
fn same_bytes(reader: &mut impl std::io::Read, bytes: &[u8]) -> std::io::Result<bool> {
    let mut chunk = vec![0; 64 * 1024];
    let mut left = bytes;
    loop {
        let read = match reader.read(&mut chunk) {
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if read == 0 {
            return Ok(left.is_empty());
        }
        match left.split_at_checked(read) {
            Some((head, rest)) if head == &chunk[..read] => left = rest,
            _ => return Ok(false),
        }
    }
}

/// The directory in lusid's cache directory `cache` that a `lusid` built
/// for `os` unpacks the worker for `arch` into:
/// `<cache>/lusid-apply/<crate-version>/<arch>`. `cache` is as
/// `Paths::create_cache_dir` in `lusid-ctx` gives it:
/// `${XDG_CACHE_HOME:-$HOME/.cache}/lusid` on Linux,
/// `~/Library/Caches/lusid` on macOS and `%LOCALAPPDATA%\lusid\cache` on
/// Windows. It is read alone, so a run on this machine needs no variable
/// that only lusid's data or state directory is read from.
///
/// Version-keyed so a `lusid` upgrade triggers re-extraction without
/// fighting any leftover cache from an older version. Named for no
/// system: a cache directory is one system's.
///
/// A Windows machine's is joined as text with `\`, so it reads one way
/// on every system this is built on.
fn worker_dir(os: OsKind, cache: &Path, arch: Arch) -> PathBuf {
    let parts = ["lusid-apply", env!("CARGO_PKG_VERSION"), arch.cfg_suffix()];
    match os {
        OsKind::Linux | OsKind::Macos => parts
            .iter()
            .fold(cache.to_owned(), |dir, part| dir.join(part)),
        OsKind::Windows => format!("{}\\{}", cache.display(), parts.join("\\")).into(),
    }
}

/// The name of the worker's file in its directory, for a `lusid` built
/// for `os` that embeds `bytes`.
///
/// - On Linux and on macOS, `lusid-apply`: one file, which each start
///   renames a new one over.
/// - On Windows, `lusid-apply-<digest>.exe`, where the digest is the
///   first sixteen hex digits of the SHA-256 of `bytes`. A worker that
///   runs is not renamed over there, so a file is only ever written
///   where it does not hold its bytes yet, and two builds of `lusid`
///   that embed other workers under one version, as a developer's do,
///   each have a name of their own. The digest tells builds apart and
///   proves nothing: the file is compared whole before it is started.
fn worker_name(os: OsKind, bytes: &[u8]) -> String {
    match os {
        OsKind::Linux | OsKind::Macos => "lusid-apply".to_owned(),
        OsKind::Windows => {
            let mut name = "lusid-apply-".to_owned();
            for byte in &Sha256::digest(bytes)[..8] {
                // A write to a `String` does not fail.
                let _ = write!(name, "{byte:02x}");
            }
            name + ".exe"
        }
    }
}

/// Whether the file `name` in a Windows machine's directory is the worker
/// of another build than the one named `own`: named as [`worker_name`]
/// names one, with sixteen hex digits, and not `own`. Any other file
/// there is none, as the lock's and a staged change set.
#[cfg(any(windows, test))]
fn is_another_build_s(name: &str, own: &str) -> bool {
    let digest = name
        .strip_prefix("lusid-apply-")
        .and_then(|rest| rest.strip_suffix(".exe"));
    name != own
        && digest.is_some_and(|digest| {
            digest.len() == 16 && digest.bytes().all(|digit| digit.is_ascii_hexdigit())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `build.rs` reads to say which workers a build looks for.
    mod build {
        include!("../build/wanted.rs");
    }

    #[test]
    fn a_build_for_linux_looks_for_the_linux_worker_of_each_arch_and_a_build_for_macos_or_windows_for_its_own_alone()
     {
        // The script's names are `lusid-system`'s, which the workers
        // here are keyed by.
        let systems: Vec<String> = OsKind::all().iter().map(ToString::to_string).collect();
        assert_eq!(build::SYSTEMS, systems);
        let arches: Vec<(String, &str)> = Arch::all()
            .iter()
            .map(|arch| (arch.to_string(), arch.cfg_suffix()))
            .collect();
        let named: Vec<(String, &str)> = build::ARCHES
            .iter()
            .map(|(display, suffix)| ((*display).to_owned(), *suffix))
            .collect();
        assert_eq!(named, arches);

        // A build is for the system its target names, and a target that
        // is none of them is for none: it takes no other system's case.
        for os in OsKind::all() {
            let named = os.to_string();
            assert_eq!(build::built_for(&named), Some(named.as_str()));
        }
        assert_eq!(build::built_for("freebsd"), None);

        for native in ["x86_64", "aarch64"] {
            assert_eq!(
                build::wanted("linux", native),
                [
                    ("linux", "x86-64", "x86_64"),
                    ("linux", "aarch64", "aarch64")
                ],
                "a build for Linux on {native}"
            );
        }
        assert_eq!(
            build::wanted("macos", "aarch64"),
            [("macos", "aarch64", "aarch64")]
        );
        assert_eq!(
            build::wanted("macos", "x86_64"),
            [("macos", "x86-64", "x86_64")]
        );
        assert_eq!(
            build::wanted("windows", "x86_64"),
            [("windows", "x86-64", "x86_64")]
        );
        assert_eq!(
            build::wanted("windows", "aarch64"),
            [("windows", "aarch64", "aarch64")]
        );

        // Each system's warning names what embeds its worker: the recipe
        // that stages a worker of each arch for Linux, and the one that
        // embeds the worker it builds for a build of the local mode alone.
        assert!(build::how_to_embed("linux").contains("just build-lusid-apply"));
        for os in ["macos", "windows"] {
            assert!(build::how_to_embed(os).contains("just build-here"), "{os}");
            assert!(
                !build::how_to_embed(os).contains("build-lusid-apply"),
                "{os}"
            );
        }
    }

    #[test]
    fn a_build_picks_the_worker_of_its_system_and_architecture_and_names_both_where_none_is_embedded()
     {
        let every: Vec<Embedded> = OsKind::all()
            .iter()
            .flat_map(|os| Arch::all().iter().map(move |arch| (*os, *arch)))
            .map(|(os, arch)| {
                let named: &'static str = format!("{os} {arch}").leak();
                (os, arch, named.as_bytes())
            })
            .collect();
        assert_eq!(every.len(), 6, "three systems of two architectures");
        for (os, arch, bytes) in &every {
            assert_eq!(picked(&every, *os, *arch).unwrap(), *bytes, "{os} {arch}");
        }

        // What a build for Linux embeds holds no worker for a Mac, and a
        // Mac's build holds the one of its own architecture alone: a
        // worker of the same architecture and another system is not
        // taken in its place.
        let linux: Vec<Embedded> = every
            .iter()
            .filter(|(os, _, _)| *os == OsKind::Linux)
            .copied()
            .collect();
        let mac = vec![every[3]];
        assert_eq!((mac[0].0, mac[0].1), (OsKind::Macos, Arch::Aarch64));
        let windows = vec![every[4]];
        assert_eq!(
            (windows[0].0, windows[0].1),
            (OsKind::Windows, Arch::X86_64)
        );
        for (embedded, os, arch) in [
            (&linux, OsKind::Macos, Arch::X86_64),
            (&linux, OsKind::Macos, Arch::Aarch64),
            (&linux, OsKind::Windows, Arch::X86_64),
            (&mac, OsKind::Linux, Arch::Aarch64),
            (&mac, OsKind::Macos, Arch::X86_64),
            (&mac, OsKind::Windows, Arch::Aarch64),
            (&windows, OsKind::Linux, Arch::X86_64),
            (&windows, OsKind::Macos, Arch::X86_64),
            (&windows, OsKind::Windows, Arch::Aarch64),
            (&Vec::new(), OsKind::Linux, Arch::X86_64),
        ] {
            let refused = picked(embedded, os, arch).unwrap_err();
            assert!(
                matches!(refused, EmbeddedError::NotEmbedded { os: named_os, arch: named_arch }
                    if (named_os, named_arch) == (os, arch)),
                "{refused:?}"
            );
            let said = refused.to_string();
            let both = format!("no lusid-apply was embedded for {os} on {arch};");
            assert!(said.starts_with(&both), "{said}");
        }
    }

    #[test]
    fn the_worker_of_a_run_on_this_machine_is_written_under_lusid_s_cache_directory() {
        let linux = Paths::linux_cache_dir(|name| match name {
            "XDG_CACHE_HOME" => Ok("/scratch/cache".to_owned()),
            _ => Err(std::env::VarError::NotPresent),
        })
        .unwrap();
        let mac = Paths::macos_cache_dir(|_| Ok("/Users/ada".to_owned())).unwrap();
        let windows = Paths::windows_cache_dir(|name| match name {
            "LOCALAPPDATA" => Ok(r"C:\Users\ada\AppData\Local".to_owned()),
            _ => Err(std::env::VarError::NotPresent),
        })
        .unwrap();
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(
            worker_dir(OsKind::Linux, &linux, Arch::X86_64),
            PathBuf::from(format!("/scratch/cache/lusid/lusid-apply/{version}/x86_64"))
        );
        assert_eq!(
            worker_dir(OsKind::Macos, &mac, Arch::Aarch64),
            PathBuf::from(format!(
                "/Users/ada/Library/Caches/lusid/lusid-apply/{version}/aarch64"
            ))
        );
        assert_eq!(
            worker_dir(OsKind::Windows, &windows, Arch::X86_64),
            PathBuf::from(format!(
                r"C:\Users\ada\AppData\Local\lusid\cache\lusid-apply\{version}\x86_64"
            ))
        );
    }

    #[test]
    fn a_windows_worker_s_file_is_named_for_its_bytes_and_a_linux_or_a_mac_s_has_one_name() {
        for os in [OsKind::Linux, OsKind::Macos] {
            assert_eq!(worker_name(os, b"one build"), "lusid-apply", "{os}");
            assert_eq!(worker_name(os, b"another build"), "lusid-apply", "{os}");
        }
        // The SHA-256 of `abc` begins `ba7816bf8f01cfea`: NIST's own
        // example of the algorithm, and what `sha256sum` prints of it.
        assert_eq!(
            worker_name(OsKind::Windows, b"abc"),
            "lusid-apply-ba7816bf8f01cfea.exe"
        );
        let (one, another) = (
            worker_name(OsKind::Windows, b"one build"),
            worker_name(OsKind::Windows, b"another build"),
        );
        assert_ne!(one, another);

        // A start that wrote its worker removes the workers of other
        // builds, and nothing else of the directory.
        assert!(is_another_build_s(&another, &one));
        assert!(!is_another_build_s(&one, &one));
        for kept in [
            UNPACK_LOCK,
            "lusid-apply",
            "lusid-apply.exe",
            "lusid-apply-ba7816bf8f01cfea",
            "lusid-apply-ba7816bf8f01cfe.exe",
            "lusid-apply-ba7816bf8f01cfeag.exe",
            "lusid-apply-ba7816bf8f01cfe!.exe",
            "4242-1-0.change-set.json",
        ] {
            assert!(!is_another_build_s(kept, &one), "{kept}");
        }
    }

    #[test]
    fn a_cached_file_is_the_worker_only_where_it_holds_the_embedded_bytes_and_no_more() {
        // Longer than one read, so the comparison goes on across reads.
        let worker: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
        let same = |cached: &[u8]| same_bytes(&mut &cached[..], &worker).unwrap();

        assert!(same(&worker));
        assert!(!same(&worker[..worker.len() - 1]), "cut short");
        assert!(!same(&[&worker[..], &[0]].concat()), "a byte more");
        assert!(!same(b""), "empty");
        let mut other = worker.clone();
        other[150_000] ^= 1;
        assert!(!same(&other), "one bit of it changed");
        assert!(same_bytes(&mut &b""[..], b"").unwrap());

        // A file that holds more is read no further than it differs.
        struct Endless(usize);
        impl std::io::Read for Endless {
            fn read(&mut self, chunk: &mut [u8]) -> std::io::Result<usize> {
                self.0 += chunk.len();
                chunk.fill(7);
                Ok(chunk.len())
            }
        }
        let mut endless = Endless(0);
        assert!(!same_bytes(&mut endless, &[7; 100_000]).unwrap());
        assert!(endless.0 <= 100_000 + 2 * 64 * 1024, "{}", endless.0);
    }
}
