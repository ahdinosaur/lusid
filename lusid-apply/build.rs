//! The worker's link, where it differs by the target's system.

/// The stack the worker's first thread is given on Windows, in bytes:
/// 8 MiB, which Linux and macOS give a program's first thread by
/// default.
const WINDOWS_STACK: u32 = 8 * 1024 * 1024;

/// Where Windows looks for the DLLs the worker imports by its link:
/// `LOAD_LIBRARY_SEARCH_SYSTEM32`, the system's own directory alone.
/// Unless a program's file says otherwise, Windows looks first in the
/// directory the program was started from. `lusid` starts the worker
/// from a directory in the user's cache, and holds the worker's file to
/// its bytes, which says nothing of a DLL beside it. Microsoft's page
/// for the linker's `/DEPENDENTLOADFLAG` has it: with `0x800` "the
/// module search path is limited to the %windows%\system32 directory",
/// on Windows 10 RS1 and later. It holds for the imports of the link
/// alone. A DLL loaded by name is not held by it: Rust's own runtime
/// loads `dbghelp.dll` so where it prints a backtrace. What keeps a
/// planted one out of the worker's directory is that `lusid` holds the
/// directory to its account.
const WINDOWS_IMPORTS_FROM: u32 = 0x800;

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
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:{WINDOWS_IMPORTS_FROM:#x}");
    }
}
