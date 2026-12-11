//! The tests that run the built `lusid` binary, as one program: each file
//! here is a module of it, and [`harness`] is what they share.

mod approved_apply;
mod atom_names;
mod check;
mod dev_apply;
mod event_names;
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
mod root_apply;
mod runs;
mod secret_change;
mod selection;
mod skill;
mod sourced_owner;
mod strict;
mod verbs;
mod write_lock;
