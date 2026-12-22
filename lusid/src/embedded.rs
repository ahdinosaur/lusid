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
//!   directory and returns the path. Used by runs on this machine, which
//!   spawn `lusid-apply` as a subprocess.

use std::path::{Path, PathBuf};

use displaydoc::Display;
use thiserror::Error;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tracing::{debug, instrument};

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

/// Materialize on disk the embedded `lusid-apply` for the system and the
/// architecture `lusid` itself was built for, and return its path: the
/// worker of a run on this machine. Always overwrites - a ~10 MB rewrite
/// per run on this machine is negligible, and avoids subtle freshness bugs
/// (a length-only check would false-match a stale file of the same size,
/// and a content hash adds complexity for no real win).
#[instrument(level = "debug")]
pub async fn resolve_or_extract_here() -> Result<PathBuf, EmbeddedError> {
    let (os, arch) = (OsKind::BUILT_FOR, Arch::get());
    let bytes = embedded_lusid_apply(os, arch)?;
    let cache = Paths::create_cache_dir().map_err(EmbeddedError::CacheDir)?;
    let target = cache_path(&cache, arch);

    let dir = target.parent().expect("cache_path has a parent");
    fs::create_dir_all(dir)
        .await
        .map_err(|source| EmbeddedError::CreateCacheDir {
            path: dir.to_path_buf(),
            source,
        })?;

    let tmp = dir.join(format!(
        ".{}.tmp.{}",
        target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));

    write_executable(&tmp, bytes).await?;

    fs::rename(&tmp, &target)
        .await
        .map_err(|source| EmbeddedError::Rename {
            tmp: tmp.clone(),
            target: target.clone(),
            source,
        })?;

    debug!(os = %os, arch = %arch, path = %target.display(), "extracted embedded lusid-apply");
    Ok(target)
}

async fn write_executable(path: &std::path::Path, bytes: &[u8]) -> Result<(), EmbeddedError> {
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

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::Permissions::from_mode(0o755);
        fs::set_permissions(path, permissions)
            .await
            .map_err(|source| EmbeddedError::Chmod {
                path: path.to_path_buf(),
                source,
            })?;
    }
    Ok(())
}

/// `<cache>/lusid-apply/<crate-version>/<arch>/lusid-apply`, where `cache`
/// is lusid's cache directory on this system, as `Paths::create_cache_dir`
/// in `lusid-ctx` gives it: `${XDG_CACHE_HOME:-$HOME/.cache}/lusid` on
/// Linux, and `~/Library/Caches/lusid` on macOS. It is read alone, so a
/// run on this machine needs no variable that only lusid's data or state
/// directory is read from.
///
/// Version-keyed so a `lusid` upgrade triggers re-extraction without
/// fighting any leftover cache from an older version. Named for no
/// system: a cache directory is one system's.
fn cache_path(cache: &Path, arch: Arch) -> PathBuf {
    cache
        .join("lusid-apply")
        .join(env!("CARGO_PKG_VERSION"))
        .join(arch.cfg_suffix())
        .join("lusid-apply")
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

        // Each system's warning names what embeds its worker.
        assert!(build::how_to_embed("linux").contains("just build-lusid-apply"));
        assert!(build::how_to_embed("macos").contains("just build-here"));
    }

    /// Nothing embeds a worker for Windows yet, so the warning's case
    /// refuses by name and takes neither Linux's words nor the Mac's.
    #[test]
    #[should_panic(expected = "lusid has no Windows case of what embeds a worker yet")]
    fn the_warning_of_a_build_for_windows_takes_no_other_system_s_words() {
        build::how_to_embed("windows");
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
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(
            cache_path(&linux, Arch::X86_64),
            PathBuf::from(format!(
                "/scratch/cache/lusid/lusid-apply/{version}/x86_64/lusid-apply"
            ))
        );
        assert_eq!(
            cache_path(&mac, Arch::Aarch64),
            PathBuf::from(format!(
                "/Users/ada/Library/Caches/lusid/lusid-apply/{version}/aarch64/lusid-apply"
            ))
        );
    }
}
