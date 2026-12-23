//! The tests that run the built `lusid-apply` binary, as one program: each
//! file here is a module of it.
//!
//! A worker built for Windows applies a `file` and a `directory`, at
//! paths written the Windows way, a `registry` value, a `scheduled-task`,
//! a `user`, a `windows-service` and a `winget` package, and no other
//! resource type. A test that rests on Unix or on Linux alone is left
//! out of a build for Windows, under what it rests on: a plan that names
//! another type, or takes a scratch path into its text as Unix spells
//! one, is such a thing. `read` and `system` mark each test with such a
//! plan. A module whose every test rests on one thing is marked once, and
//! says so on its `mod` line, as `command`, `git`, `output`, `pinned`,
//! `session`, `sudo`, `certificates` and `side` do. `held` is the
//! exception: it is left out whole, and some of its tests rest on nothing
//! that Windows lacks.
//!
//! Every system builds `approved`, `entries`, `every_made`, `files`,
//! `final_event`, `others`, `parse`, `plan_names`, `preview`, `record`,
//! `removal`, `road`, `set`, `staged`, `unnamed` and `users_run`, with
//! the harness and its own two tests. Their plans are of a `file` and a
//! `directory`, at scratch paths spelled the machine's way
//! ([`harness::in_a_plan`]), or hold no item.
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
//! - `approved` holds an apply to a change set, and the asks of an apply
//!   with none. It marks its tests of a `command`, of a file's mode, of
//!   `sudo` and of a handler. A plan of two epochs there hangs a handler
//!   on Unix alone.
//! - `final_event` holds how a run's stdout ends. It marks its tests of a
//!   `command` and of a handler.
//! - `plan_names` holds the name of a plan file and of a source, their
//!   place in the project. It marks its tests of a link and of a secret.
//! - `road` holds an answer and a cancel by a run's road.
//! - `set` holds the file a run keeps its managed set in and what a run
//!   says of one it cannot take, `entries` what an apply records in it,
//!   and `unnamed` what a run says of a key its plan stopped naming, and
//!   what it forgets. Each marks its tests that rest on Unix or on Linux
//!   alone: a mode, a link, a `command`, a systemd unit, a user
//!   namespace. `offline`, whose every test rests on a type or a
//!   handler that is not for Windows, is left out.
//! - `removal` holds the removal of a thing lusid made that its plan
//!   stopped naming, `others` what a run does with a key another set
//!   holds, and `every_made` the refusal of a plan that names nothing
//!   lusid made. `removal` marks its tests of a link, of a secret's file
//!   and of `sudo`, and each marks for Linux its tests of a worker that is
//!   not root.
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

mod approved;
// Rests on apt, a resource type for Linux alone, and on this machine's own
// `apt-get` and `dpkg`.
#[cfg(target_os = "linux")]
mod apt;
// Rests on a TLS stack that reads its CA certificates from files, as
// reqwest's does on Linux alone: a Mac's reads the keychain, and Windows's
// the system's own store.
#[cfg(target_os = "linux")]
mod certificates;
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
mod command;
mod entries;
mod every_made;
mod files;
mod final_event;
// Rests on `flatpak_remote`, a resource type for Linux alone.
#[cfg(target_os = "linux")]
mod flatpak;
// Rests on `git`, a resource type for Linux and macOS alone.
#[cfg(unix)]
mod git;
mod harness;
// Rests on a plan written for a Unix machine, which names a type that is
// not for Windows or takes a scratch path into its text as Unix spells
// one, or on a signal that stops a run, which Windows has none of. Some
// tests here rest on neither, and are left out with the rest. `parse`,
// `removal`, `road` and `users_run` hold a run in flight on every system.
#[cfg(unix)]
mod held;
// Rests on a user namespace and a mount namespace with an overlay over
// `/etc`, which Linux alone has.
#[cfg(target_os = "linux")]
mod list;
// Rests on a type or a handler that is not for Windows: every plan here
// holds one.
#[cfg(unix)]
mod offline;
mod others;
// Rests on what a `command` prints, a resource type for Linux and macOS
// alone.
#[cfg(unix)]
mod output;
// Rests on pacman and aur, resource types for Linux alone.
#[cfg(target_os = "linux")]
mod pacman;
mod parse;
// Rests on a scratch machine's sources and packages of apt's, which the
// worker reads through stand-ins that are shell scripts.
#[cfg(unix)]
mod pinned;
mod plan_names;
// Rests on podman, a resource type for Linux alone.
#[cfg(target_os = "linux")]
mod podman;
mod preview;
mod read;
mod record;
mod removal;
mod road;
// Rests on a session's opening, whose files land in a directory held
// by its owner and mode, which Unix alone has.
#[cfg(unix)]
mod session;
mod set;
// Rests on a `ScratchVarLib`, in every test: a user namespace and a mount
// namespace, with a scratch directory at `/var/lib`, which Linux alone has.
#[cfg(target_os = "linux")]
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
mod unnamed;
mod users_run;
