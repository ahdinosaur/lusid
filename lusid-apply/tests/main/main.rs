//! The tests that run the built `lusid-apply` binary, as one program: each
//! file here is a module of it.
//!
//! A worker built for Windows applies a `file` and a `directory`, at
//! paths written the Windows way, a `registry` value, a `scheduled-task`, a `user`, a
//! `windows-service` and a `winget` package, and no other resource type. Most modules here were
//! written for a Unix machine: their plans name a type that is not for
//! Windows, or take a scratch path into the plan's text as Unix spells
//! one. Such a module is left out of a build for Windows, and so is one
//! that calls its helpers. `read` and `system` mark each such test.
//! Every system builds `files`, `parse` and `users_run`. `files` holds a file and a
//! directory written, found as wanted and taken back, at scratch paths
//! spelled the machine's way ([`harness::in_a_plan`]). `parse` and
//! `users_run` hold what every system's worker does with a plan of no
//! item: a run that only parses, the reading mode, a run held in flight,
//! and a preview and an apply of the user's side.

// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod approved;
// Rests on apt, a resource type for Linux alone, and on this machine's own
// `apt-get` and `dpkg`.
#[cfg(target_os = "linux")]
mod apt;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod certificates;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod command;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod entries;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod every_made;
mod files;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod final_event;
// Rests on `flatpak_remote`, a resource type for Linux alone.
#[cfg(target_os = "linux")]
mod flatpak;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod git;
mod harness;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one, and on a signal that stops
// a run, which Windows has none of. `parse` and `users_run` hold a run
// in flight on every system.
#[cfg(unix)]
mod held;
// Rests on a user namespace and a mount namespace with an overlay over
// `/etc`, which Linux alone has.
#[cfg(target_os = "linux")]
mod list;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod offline;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod others;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod output;
// Rests on pacman and aur, resource types for Linux alone.
#[cfg(target_os = "linux")]
mod pacman;
mod parse;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod pinned;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod plan_names;
// Rests on podman, a resource type for Linux alone.
#[cfg(target_os = "linux")]
mod podman;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod preview;
mod read;
mod road;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod record;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod removal;
// Rests on a session's opening, whose files land in a directory held
// by its owner and mode, which Unix alone has.
#[cfg(unix)]
mod session;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod set;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod side;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod sources;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod staged;
// Rests on `sudo`, with a stand-in that is a shell script, which Unix
// alone has.
#[cfg(unix)]
mod sudo;
mod system;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod unnamed;
mod users_run;
