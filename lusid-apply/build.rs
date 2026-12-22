//! The worker's link, where it differs by the target's system.

/// The stack the worker's first thread is given on Windows, in bytes:
/// 8 MiB, which Linux and macOS give a program's first thread by
/// default.
const WINDOWS_STACK: u32 = 8 * 1024 * 1024;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Windows gives a program's first thread the stack its file names,
    // 1 MiB unless the link says otherwise, and the worker runs a plan
    // on that thread. A debug build's parse of a plan with no item
    // overflowed it (read on Windows 11 26H2 on 2026-12-23). The flag is
    // the MSVC linker's, which is the one a build for Windows is made
    // with.
    let target = |name: &str| std::env::var(name).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "windows" && target("CARGO_CFG_TARGET_ENV") == "msvc" {
        println!("cargo:rustc-link-arg-bins=/STACK:{WINDOWS_STACK}");
    }
}
