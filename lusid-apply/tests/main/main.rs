//! The tests that run the built `lusid-apply` binary, as one program: each
//! file here is a module of it.
//!
//! A worker built for Windows applies a `file` and a `directory`, at
//! paths written the Windows way, a `registry` value, a `scheduled-task`,
//! a `user`, a `windows-service` and a `winget` package, and no other
//! resource type. Many modules here were written for a Unix machine:
//! their plans name a type that is not for Windows, or take a scratch
//! path into the plan's text as Unix spells one. Such a module is left
//! out of a build for Windows, and so is one that calls its helpers.
//! `read` and `system` mark each such test.
//!
//! Every system builds `files`, `parse`, `preview`, `record`, `road`,
//! `staged` and `users_run`, with the harness and its own two tests.
//! Their plans are of a `file` and a `directory`, at scratch paths
//! spelled the machine's way ([`harness::in_a_plan`]), or hold no item.
//! A module's `on_windows` holds what only a worker built for Windows
//! does, over plans of the types that are for Windows alone:
//!
//! - `files` holds a file and a directory written, found as wanted and
//!   taken back.
//! - `parse` and `users_run` hold what a worker does with a plan of no
//!   item: a run that only parses, the reading mode, a run held in
//!   flight, and a preview and an apply of the user's side.
//! - `preview` holds a preview's change set, and a preview and an apply
//!   over a probe that fails. `record` holds the record a run keeps.
//!   Each marks its tests that rest on Unix: a handler, a `command`,
//!   a file's mode.
//! - `road` holds an answer and a cancel by a run's road.
//! - `staged` holds the command lines about a staged directory that a
//!   worker refuses before it looks for one. A worker built for Windows
//!   refuses a staged directory by name, so each test there whose
//!   worker takes one or holds one is marked, with its tests of a link,
//!   and `sources`, whose every test starts from one, is left out.
//!
//! On Windows a worker applies the side its rights give, and the
//! harness starts each run there as a standard user:
//! [`harness::RunsAs`] has the rule, and [`harness::sets_of_a_run`] says
//! where such a run keeps its set.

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
mod preview;
mod read;
mod record;
mod road;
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
// Rests on a run's staged directory, which a worker built for Windows
// refuses by name: every test here starts its run from one.
#[cfg(unix)]
mod sources;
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
