//! The tests that run the built `lusid` binary, as one program: each file
//! here is a module of it, and [`harness`] is what they share.
//!
//! A `file`, a `directory`, a `registry` value, a `scheduled-task`, a
//! `user`, a `windows-service` and a `winget` package are for Windows,
//! and no other resource type. Some modules here were written for a Unix
//! machine: their plans name a type that is not for Windows, or take a
//! scratch path into the plan's text as Unix spells one. Such a module is
//! left out of a build for Windows, and so is one that calls its helpers.
//! A few of its tests need no item, and are left out with it.
//!
//! `held` marks each of its tests for what that test rests on: a signal,
//! `command`, an `on_change`, a cancel by name, the plain log's watch for
//! a reader that has gone, or the helpers of a left-out module.
//!
//! `approved_apply`, `check`, `examples`, `final_event`, `json_stream`,
//! `local_apply`, `machines_list`, `preview`, `record`, `requires_key`,
//! `runs`, `runs_read`, `selection`, `skill` and `verbs` are built on
//! every system. A plan of theirs that every system runs on this machine
//! holds a file, a directory or no item, at scratch paths spelled the
//! machine's way ([`harness::in_a_plan`]):
//!
//! - `local_apply` applies a file and a directory through `lusid`.
//! - `preview` previews the two, and a probe that fails. It marks its
//!   tests of a `command`.
//! - `verbs` previews and applies a directory by the verb and the
//!   machine. It marks for Linux its tests of a way to another machine.
//! - `approved_apply` applies a change set a preview gave. Its plan hangs
//!   a handler on Unix alone, and it marks its two tests of a `command`.
//! - `selection` and `requires_key` run a part of a plan, and a plan
//!   whose `requires` names a key. `selection` marks its one test of a
//!   handler.
//! - `runs` lists and shows the runs `lusid` started, and `runs_read`
//!   those a worker made with no `lusid`.
//! - `final_event` and `json_stream` hold a run's last line in the plain
//!   log and its stream under `--json`. Each marks its tests of a
//!   `command`.
//! - `check` reads a plan for the system its entry declares, on any
//!   machine, so a plan it holds names each type and each path as that
//!   system has them. It marks for Linux its tests of a way to another
//!   machine.

mod approved_apply;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod atom_names;
mod check;
// Rests on a build for Linux, which alone holds the dev VM.
#[cfg(target_os = "linux")]
mod dev_apply;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod event_names;
mod examples;
mod final_event;
mod harness;
mod held;
// Rests on a build for Linux, which holds every command and flag.
#[cfg(target_os = "linux")]
mod help;
mod json_stream;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod key_conflict;
mod local_apply;
mod machines_list;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod mcp;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod mcp_apply;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod mcp_cancel;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod mcp_reading;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod mcp_rehearse;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod mcp_runs;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod mcp_sudo;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod plan_names;
mod preview;
mod record;
mod requires_key;
// Rests on a build for Linux, which alone builds a root, and on a user
// namespace, which Linux alone has.
#[cfg(target_os = "linux")]
mod root_apply;
mod runs;
mod runs_read;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod secret_change;
mod selection;
mod skill;
// Rests on a user namespace and on GNU's `chown --recursive`, which Linux
// alone has.
#[cfg(target_os = "linux")]
mod sourced_owner;
// Rests on a build for Linux, which alone reaches a box over SSH.
#[cfg(target_os = "linux")]
mod strict;
mod verbs;
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one. Or on the helpers of a
// module that holds such plans.
#[cfg(unix)]
mod write_lock;
