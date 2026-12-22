// Which `lusid-apply` workers a build of `lusid` looks for, by the system
// and the arch it is built for. Read by `build.rs`, and by the tests of
// `src/embedded.rs`, which hold each system's case and hold the names
// here to `lusid-system`'s: a build script has no tests of its own.

/// `(Arch::Display value used for the source filename, Arch::cfg_suffix()
/// used for cfg names so `target_arch`-style cfgs stay consistent)`.
///
/// Source of truth for the variant set lives in `lusid_system::Arch` (see
/// `Arch::all()` / `Arch::cfg_suffix()`); duplicated here because `build.rs`
/// can't depend on `lusid-system` without a slow build-dep. Keep these two
/// strings per variant aligned with the corresponding `Arch` value.
pub(crate) const ARCHES: &[(&str, &str)] = &[("x86-64", "x86_64"), ("aarch64", "aarch64")];

/// The systems a worker is built for, each as `OsKind`'s `Display` gives
/// it in `lusid-system`: the word in a staged worker's file name and in
/// its cfg.
pub(crate) const SYSTEMS: &[&str] = &["linux", "macos", "windows"];

/// The system this build is for, as one of [`SYSTEMS`], from cargo's
/// `target_os`, as `OsKind::BUILT_FOR` in `lusid-system` has it. `None`
/// for a target that is none of them: no build takes another system's
/// case.
pub(crate) fn built_for(target_os: &str) -> Option<&'static str> {
    SYSTEMS.iter().copied().find(|os| *os == target_os)
}

/// The workers a build for the system `os`, one of [`SYSTEMS`], and the
/// arch `native_arch` looks for where it is handed a directory of them,
/// each as `(system, arch's display, arch's cfg suffix)`. A build for
/// Linux wants the Linux worker of every arch. A build for macOS or for
/// Windows wants its own, and no other: it holds the local mode alone.
pub(crate) fn wanted(os: &'static str, native_arch: &str) -> Vec<(&'static str, &'static str, &'static str)> {
    let every_arch = match os {
        "linux" => true,
        "macos" | "windows" => false,
        other => panic!("{other} is no system lusid is built for"),
    };
    ARCHES
        .iter()
        .filter(|(_, suffix)| every_arch || *suffix == native_arch)
        .map(|(arch_display, suffix)| (os, *arch_display, *suffix))
        .collect()
}

/// What embeds the worker a build for `os`, one of [`SYSTEMS`], found
/// none of, for the warning to say. Nothing embeds a worker for Windows
/// yet, and its case takes neither of the others.
pub(crate) fn how_to_embed(os: &str) -> &'static str {
    match os {
        "linux" => "run `just build-lusid-apply`",
        "macos" => {
            "build `lusid` by `just build-here`, which embeds the worker it builds and \
             stages no file"
        }
        "windows" => panic!("lusid has no Windows case of what embeds a worker yet"),
        other => panic!("{other} is no system lusid is built for"),
    }
}
