//! Embed `lusid-apply` binaries into the `lusid` binary at build time, one
//! for each system and architecture this build starts a worker on.
//!
//! Which those are is read off the build's target ([`wanted`]):
//!
//! - A build for Linux embeds the Linux worker of each supported arch: it
//!   starts one on this machine, and puts one on a machine it reaches over
//!   SSH, in a dev VM or in a root, each a Linux machine of either arch.
//! - A build for macOS embeds the macOS worker of its own arch and no
//!   other: it holds the local mode alone. So does a build for Windows,
//!   of the Windows worker.
//! - A target that is none of the three fails the build by name.
//!
//! Looks for `lusid-apply-<os>-<arch_display>` files, as
//! `lusid-apply-linux-x86-64`, in this directory order:
//!
//! 1. `$LUSID_APPLY_BINARIES_DIR` if set (used by the release workflow).
//!    **Strict mode**: a missing worker fails the build, so a release never
//!    silently ships a binary with one unembedded.
//! 2. `<repo-root>/embed/` (the layout `just build-lusid-apply` stages).
//!    **Lenient mode**: a missing worker emits `cargo:warning=…` and
//!    proceeds, so a fresh checkout compiles before the worker is built.
//!    Runtime then errors with `EmbeddedError::NotEmbedded`, naming the
//!    system and the arch.
//!
//! Or, with `$LUSID_APPLY_NATIVE_BINARY` set (used by `just test` and
//! `just build-here`), embeds that one file as the worker for the system
//! and the arch `lusid` itself is built for, and no other. That is all an
//! apply on this machine needs, so the suite runs on a machine that cannot
//! cross-compile, and it is all a Mac's build holds. A missing file fails
//! the build, and so does setting it together with
//! `$LUSID_APPLY_BINARIES_DIR`. A relative path is read from this crate's
//! directory, where cargo runs this script.
//!
//! For each binary found, copies it into `OUT_DIR` and exports:
//!
//! - `cargo:rustc-env=LUSID_APPLY_OUT_<OS>_<ARCH>=<absolute-path>` - pointed
//!   at by `include_bytes!` in `src/embedded.rs`.
//! - `cargo:rustc-cfg=embedded_apply_<os>_<arch>` - gates the
//!   `include_bytes!` call so a lenient-mode build with no binaries staged
//!   still compiles.
//! - `cargo:rustc-cfg=embedded_apply_native` when the worker came from
//!   `$LUSID_APPLY_NATIVE_BINARY` - read by the tests that run the binary,
//!   which take no worker staged in a directory: one staged earlier may be
//!   older than the code under test.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process;

// Which workers a build looks for, by its system and arch: in a file of
// its own, so that the crate's tests read it too (`src/embedded.rs`).
include!("build/wanted.rs");

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/wanted.rs");
    println!("cargo:rerun-if-env-changed=LUSID_APPLY_BINARIES_DIR");
    println!("cargo:rerun-if-env-changed=LUSID_APPLY_NATIVE_BINARY");

    // Declare the cfgs we conditionally emit so `cargo` doesn't warn about
    // unknown cfg names in `src/embedded.rs`.
    for os in SYSTEMS {
        for (_, cfg_suffix) in ARCHES {
            println!("cargo:rustc-check-cfg=cfg(embedded_apply_{os}_{cfg_suffix})");
        }
    }
    println!("cargo:rustc-check-cfg=cfg(embedded_apply_native)");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    // Strict mode is gated on the env var being set, not on the dir being
    // present. CI explicitly opts in by exporting `LUSID_APPLY_BINARIES_DIR`;
    // local dev fall-back to `<repo-root>/embed/` stays lenient even if a
    // contributor happens to have created that dir.
    let strict = env::var_os("LUSID_APPLY_BINARIES_DIR").is_some();
    let target_os = env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS not set");
    let Some(os) = built_for(&target_os) else {
        fail(&format!(
            "lusid is built for {}, and this build's target is {target_os}",
            SYSTEMS.join(", ")
        ));
    };
    let native_arch = env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH not set");

    if let Some(native_binary) = env::var_os("LUSID_APPLY_NATIVE_BINARY") {
        if strict {
            fail(
                "LUSID_APPLY_NATIVE_BINARY and LUSID_APPLY_BINARIES_DIR are both set: \
                 unset one, since each names where every embedded lusid-apply comes from",
            );
        }
        let source = PathBuf::from(native_binary);
        println!("cargo:rerun-if-changed={}", source.display());
        let Some((arch_display, cfg_suffix)) =
            ARCHES.iter().find(|(_, suffix)| *suffix == native_arch)
        else {
            fail(&format!(
                "LUSID_APPLY_NATIVE_BINARY is set, but lusid-apply runs on no {native_arch} machine"
            ));
        };
        if !source.is_file() {
            fail(&format!(
                "lusid-apply for {os} on {arch_display} not embedded: {} is missing \
                 (LUSID_APPLY_NATIVE_BINARY names it)",
                source.display()
            ));
        }
        embed(&source, os, cfg_suffix, &out_dir);
        println!("cargo:rustc-cfg=embedded_apply_native");
        return;
    }

    let binaries_dir = env::var_os("LUSID_APPLY_BINARIES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            // Default to `<repo-root>/embed/`, which is where the justfile
            // (and contributors following the README) stage binaries.
            // `CARGO_MANIFEST_DIR` here is the `lusid` crate dir; its parent
            // is the workspace / repo root.
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .expect("CARGO_MANIFEST_DIR has no parent")
                .join("embed")
        });

    // Watch the staging dir itself so a previously-empty `embed/` getting
    // populated by `just build-lusid-apply` triggers a rerun. Without this,
    // the per-file `rerun-if-changed` below is only emitted when a binary is
    // *already* present, so additions to an empty dir would otherwise need a
    // `cargo clean` or `touch build.rs` to be picked up. Cargo accepts a
    // nonexistent path here and reruns when it appears.
    println!("cargo:rerun-if-changed={}", binaries_dir.display());

    for (os, arch_display, cfg_suffix) in wanted(os, &native_arch) {
        let source = binaries_dir.join(format!("lusid-apply-{os}-{arch_display}"));
        if !source.is_file() {
            if strict {
                fail(&format!(
                    "lusid-apply for {os} on {arch_display} not embedded: {} is missing \
                     (LUSID_APPLY_BINARIES_DIR is set, so this is a strict-mode build)",
                    source.display()
                ));
            }
            println!(
                "cargo:warning=lusid-apply for {os} on {arch_display} not embedded: \
                 {} is missing - {}",
                source.display(),
                how_to_embed(os)
            );
            continue;
        }
        embed(&source, os, cfg_suffix, &out_dir);
        println!("cargo:rerun-if-changed={}", source.display());
    }
}

/// Fail the build with `message` as the reason cargo prints.
fn fail(message: &str) -> ! {
    eprintln!("error: {message}");
    process::exit(1);
}

/// Copy the worker at `source` into `OUT_DIR` and tell `src/embedded.rs`
/// that the system `os` and the arch `cfg_suffix` names have one, and
/// where.
fn embed(source: &Path, os: &str, cfg_suffix: &str, out_dir: &Path) {
    let dest = out_dir.join(format!("lusid-apply-{os}-{cfg_suffix}.bin"));
    if let Err(err) = atomic_copy(source, &dest) {
        fail(&format!(
            "failed to copy {} to {}: {err}",
            source.display(),
            dest.display()
        ));
    }
    println!(
        "cargo:rustc-env=LUSID_APPLY_OUT_{}_{}={}",
        os.to_uppercase(),
        cfg_suffix.to_uppercase(),
        dest.display()
    );
    println!("cargo:rustc-cfg=embedded_apply_{os}_{cfg_suffix}");
}

/// Copy `src` to `dst` via a `.tmp` sibling + atomic rename, to keep
/// incremental rebuilds from seeing partial writes.
fn atomic_copy(src: &Path, dst: &Path) -> io::Result<()> {
    let parent = dst.parent().expect("dst has no parent");
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".{}.tmp.{}",
        dst.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        process::id()
    ));
    fs::copy(src, &tmp)?;
    fs::rename(&tmp, dst)
}
