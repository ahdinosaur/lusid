//! The tests that run the built `lusid` binary, as one program: each file
//! here is a module of it, and [`harness`] is what they share.

// Rests on the harness, which every module here names: its scratch
// project hands `lusid` its directories by the variables Linux and a Mac
// read, with no Windows case yet, and most tests here start a worker,
// which no build for Windows does yet. Two tests of `skill` and two of
// `examples` run no `lusid` over a scratch project, and are left out with
// their modules until the harness has its Windows case.
#![cfg(unix)]

mod approved_apply;
mod atom_names;
mod check;
// Rests on a build for Linux, which alone holds the dev VM.
#[cfg(target_os = "linux")]
mod dev_apply;
mod event_names;
mod examples;
mod final_event;
mod harness;
mod held;
// Rests on a build for Linux, which holds every command and flag.
#[cfg(target_os = "linux")]
mod help;
mod json_stream;
mod key_conflict;
mod local_apply;
mod machines_list;
mod mcp;
mod mcp_apply;
mod mcp_cancel;
mod mcp_reading;
mod mcp_rehearse;
mod mcp_runs;
mod mcp_sudo;
mod plan_names;
mod preview;
mod record;
mod requires_key;
// Rests on a build for Linux, which alone builds a root, and on a user
// namespace, which Linux alone has.
#[cfg(target_os = "linux")]
mod root_apply;
mod runs;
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
mod write_lock;
