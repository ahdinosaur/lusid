//! The tests that run the built `lusid-apply` binary, as one program: each
//! file here is a module of it. This comment is the one list of which
//! module a build for Windows holds, and which tests each marks.
//!
//! A worker built for Windows applies a `file` and a `directory`, at
//! paths written the Windows way, a `registry` value, a `scheduled-task`,
//! a `user`, a `windows-service`, a `winget` package and a
//! `winget-upgrade`, and no other resource type. A test that rests on
//! Unix or on Linux alone is left out of a build for Windows, under what
//! it rests on: a plan that names another type, or takes a scratch path
//! into its text as Unix spells one, is such a thing.
//!
//! A module whose every test rests on one thing is marked once, and says
//! what that is on its `mod` line below. `held` is the exception: it is
//! left out whole, for the plans of most of its tests and for a signal,
//! and some of its tests rest on neither.
//!
//! Every other module is built on every system, with the harness and its
//! own three tests, which hold the rights on a run's command line, where
//! a run's set lies and how many lines a wait that gives up says. `read` and `system` mark each test whose plan was
//! written for a Unix machine, and `system` marks for Linux those that
//! rest on this machine being one. The plans of the others are of a
//! `file` and a `directory`, at scratch paths spelled the machine's way
//! ([`harness::in_a_plan`]), or hold no item:
//!
//! - `files` holds a file and a directory written, found as wanted by a
//!   second apply and taken back once the plan stops naming them, an ask
//!   answered on the worker's stdin, and an item marked `sudo: true` left
//!   to the machine's side.
//! - `parse` and `users_run` hold what a worker does with a plan of no
//!   item: `parse` a run that only parses, the reading mode and a run held
//!   in flight, and `users_run` a preview and an apply of the user's side,
//!   the machine's sets such a run reads, and a second apply refused while
//!   one is held.
//! - `preview` holds a preview's change set, and a preview and an apply
//!   over a probe that fails on every system: a `sourced` file wanted
//!   where a directory stands, whose bytes no system reads. Each of the
//!   two has a second test, marked for `command`, whose probe names a
//!   program that is on no machine. Such a probe is no failure while what
//!   its atom requires is still to be applied, so the atom of that test
//!   requires nothing. `preview` marks its one test of a handler, and its
//!   test of a change set read back hangs one on Unix alone.
//! - `approved` holds an apply to a change set, with what refuses one and
//!   where a run stops as not as approved, and the asks of an apply with
//!   none. It marks its tests of a `command`, of a file's mode, of `sudo`
//!   and of a handler. Each test of an unknown that turns out to be a
//!   change is of a `command`. A plan of two epochs there hangs a handler
//!   on Unix alone.
//! - `final_event` holds how a run's stdout ends, at an ask told no and at
//!   an operation that failed among them. It marks its tests of a
//!   `command` and of a handler.
//! - `plan_names` holds the name of a plan file and of a source, their
//!   place in the project. It marks its tests of a link and of a file
//!   sourced from the secrets directory.
//! - `record` holds the record a run keeps, and marks its test of a
//!   file's mode.
//! - `road` holds what goes by a run's road: a front end that follows a
//!   held run and answers its ask, one that leaves with no answer, and a
//!   cancel that names a run held before its operation.
//! - `set` holds the file a run keeps its managed set in and what a run
//!   says of one it cannot take, `entries` what an apply records in it,
//!   and `unnamed` what a run says of a key its plan stopped naming, and
//!   what it forgets. `set` marks its tests of a mode and of a link, and
//!   `unnamed` its test of a `command`.
//! - `removal` holds the removal of a file or a directory lusid made that
//!   its plan stopped naming, `others` what a run does with a key another
//!   set holds, and `every_made` the refusal of a plan that names nothing
//!   lusid made. `removal` marks its tests of a link, of a secret's file
//!   and of `sudo`.
//! - `set`, `entries`, `unnamed`, `removal`, `others` and `every_made` each
//!   mark for Linux their tests of a worker that is not root, which rest on
//!   a user namespace, and `entries` its test of a systemd unit.
//! - `notices` holds what a worker started with `--notices` prints, and
//!   that it is refused beside another flag.
//! - `staged` holds the command lines about a staged directory that a
//!   worker refuses before it looks for one. A worker built for Windows
//!   refuses a staged directory by name, so each test there whose
//!   worker takes one, or holds one for a start, is marked, with its tests
//!   of a link.
//!
//! What only a worker built for Windows does:
//!
//! - in `on_windows` of `files`, a file and a directory by the side a run
//!   takes, the machine's sets by who can write them, a path and a param
//!   Windows refuses, a name in another case, and a junction;
//! - in `on_windows` of `users_run`, the rights a worker reads and the side
//!   they give, over plans of the types for Windows alone and of a `user`,
//!   a sets' directory held by its access list, what a run is refused,
//!   the console a worker leaves, and this machine's own winget read for
//!   its version list;
//! - in one test of `parse`, an entry that says its machine is listed,
//!   refused, and a run held to the entry's kinds.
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
mod notices;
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
