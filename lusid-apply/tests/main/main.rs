//! The tests that run the built `lusid-apply` binary, as one program: each
//! file here is a module of it.
//!
//! A worker built for Windows runs a plan that holds no item: no
//! resource type is for Windows yet, so an item is a mistake there. So a
//! module whose every test runs a plan that holds one is left out of a
//! build for Windows, and `read` and `system` mark each such test.
//! `parse` and `users_run` hold what every system's worker does with a
//! plan of no item: a run that only parses, the reading mode, a run held
//! in flight, and a preview and an apply of the user's side.

// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod approved;
// Rests on apt, a resource type for Linux alone, and on this machine's own
// `apt-get` and `dpkg`.
#[cfg(target_os = "linux")]
mod apt;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod certificates;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod command;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod entries;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod every_made;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod final_event;
// Rests on `flatpak_remote`, a resource type for Linux alone.
#[cfg(target_os = "linux")]
mod flatpak;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod git;
mod harness;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one, and on a signal that stops
// a run, which Windows has none of. `parse` and `users_run` hold a run
// in flight on every system.
#[cfg(unix)]
mod held;
// Rests on a user namespace and a mount namespace with an overlay over
// `/etc`, which Linux alone has.
#[cfg(target_os = "linux")]
mod list;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod offline;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod others;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod output;
// Rests on pacman and aur, resource types for Linux alone.
#[cfg(target_os = "linux")]
mod pacman;
mod parse;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod pinned;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod plan_names;
// Rests on podman, a resource type for Linux alone.
#[cfg(target_os = "linux")]
mod podman;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod preview;
mod read;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod record;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod removal;
// Rests on a session's opening, whose files land in a directory held
// by its owner and mode, which Unix alone has.
#[cfg(unix)]
mod session;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod set;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod side;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod sources;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod staged;
// Rests on `sudo`, with a stand-in that is a shell script, which Unix
// alone has.
#[cfg(unix)]
mod sudo;
mod system;
// Rests on a plan that holds an item, which is a mistake for a Windows
// machine until a resource type is for one.
#[cfg(unix)]
mod unnamed;
mod users_run;
