//! The tests that run the built `lusid` binary, as one program: each file
//! here is a module of it, and [`harness`] is what they share.
//!
//! No resource type is for Windows yet, so a module is left out there
//! where its tests run or check a plan that holds an item. A few tests of
//! such a module need no item, and are left out with it. `held` marks
//! each of its tests that rests on one, or on a signal. `runs_read`,
//! `skill` and `examples` are built on every system.

// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod approved_apply;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod atom_names;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod check;
// Rests on a build for Linux, which alone holds the dev VM.
#[cfg(target_os = "linux")]
mod dev_apply;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod event_names;
mod examples;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod final_event;
mod harness;
mod held;
// Rests on a build for Linux, which holds every command and flag.
#[cfg(target_os = "linux")]
mod help;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod json_stream;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod key_conflict;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod local_apply;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod machines_list;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod mcp;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod mcp_apply;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod mcp_cancel;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod mcp_reading;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod mcp_rehearse;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod mcp_runs;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod mcp_sudo;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod plan_names;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod preview;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod record;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod requires_key;
// Rests on a build for Linux, which alone builds a root, and on a user
// namespace, which Linux alone has.
#[cfg(target_os = "linux")]
mod root_apply;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod runs;
mod runs_read;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod secret_change;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod selection;
mod skill;
// Rests on a user namespace and on GNU's `chown --recursive`, which Linux
// alone has.
#[cfg(target_os = "linux")]
mod sourced_owner;
// Rests on a build for Linux, which alone reaches a box over SSH.
#[cfg(target_os = "linux")]
mod strict;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod verbs;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod write_lock;
