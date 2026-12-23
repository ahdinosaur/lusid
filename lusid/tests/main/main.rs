//! The tests that run the built `lusid` binary, as one program: each file
//! here is a module of it, and [`harness`] is what they share.
//!
//! A build for Windows starts the worker that reads the records and no
//! run yet, so a module is left out there where its tests start a run
//! through `lusid`, or check a plan that holds an item, which no
//! resource type is for on Windows. A few tests of such a module start
//! no run, and are left out with it until a run starts there.
//! `runs_read`, `skill` and `examples` are built on every system.

// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod approved_apply;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod atom_names;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod check;
// Rests on a build for Linux, which alone holds the dev VM.
#[cfg(target_os = "linux")]
mod dev_apply;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod event_names;
mod examples;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod final_event;
mod harness;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod held;
// Rests on a build for Linux, which holds every command and flag.
#[cfg(target_os = "linux")]
mod help;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod json_stream;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod key_conflict;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod local_apply;
// Rests on a plan that holds an item, which no resource type is for on
// Windows yet.
#[cfg(unix)]
mod machines_list;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod mcp;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod mcp_apply;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod mcp_cancel;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod mcp_reading;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod mcp_rehearse;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod mcp_runs;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod mcp_sudo;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod plan_names;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod preview;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod record;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod requires_key;
// Rests on a build for Linux, which alone builds a root, and on a user
// namespace, which Linux alone has.
#[cfg(target_os = "linux")]
mod root_apply;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod runs;
mod runs_read;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod secret_change;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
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
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod verbs;
// Rests on a run `lusid` starts, which a build for Windows does not yet.
#[cfg(unix)]
mod write_lock;
