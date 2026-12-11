//! The tests that run the built `lusid-apply` binary, as one program: each
//! file here is a module of it.

mod approved;
// Rests on apt, a resource type for Linux alone, and on this machine's own
// `apt-get` and `dpkg`.
#[cfg(target_os = "linux")]
mod apt;
mod certificates;
mod command;
mod entries;
mod every_made;
mod final_event;
// Rests on `flatpak_remote`, a resource type for Linux alone.
#[cfg(target_os = "linux")]
mod flatpak;
mod git;
mod harness;
mod held;
// Rests on a user namespace and a mount namespace with an overlay over
// `/etc`, which Linux alone has.
#[cfg(target_os = "linux")]
mod list;
mod offline;
mod others;
mod output;
// Rests on pacman and aur, resource types for Linux alone.
#[cfg(target_os = "linux")]
mod pacman;
mod pinned;
mod plan_names;
// Rests on podman, a resource type for Linux alone.
#[cfg(target_os = "linux")]
mod podman;
mod preview;
mod read;
mod record;
mod removal;
mod session;
mod set;
mod side;
mod sources;
mod staged;
mod sudo;
mod system;
mod unnamed;
