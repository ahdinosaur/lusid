//! The tests that run the built `lusid` binary, as one program: each file
//! here is a module of it, and [`harness`] is what they share. This
//! comment is the one list of which module a build for Windows holds, and
//! which tests each marks.
//!
//! A `file`, a `directory`, a `registry` value, a `scheduled-task`, a
//! `user`, a `windows-service`, a `winget` package and a
//! `winget-upgrade` are for Windows, and no other resource type. A
//! module whose every test rests on what Windows has none of is left out
//! of a build for Windows, and says what that is on its `mod` line
//! below: `secret_change` rests on a secret, and each other one on Linux
//! alone.
//!
//! Every other module is built on every system, and marks each test that
//! rests on Unix or on Linux alone, under what it rests on. A plan that
//! every system runs on this machine holds a file, a directory or no item,
//! at scratch paths spelled the machine's way ([`harness::in_a_plan`]):
//!
//! - `held` holds a run in flight. At its head, a run of a plan with no
//!   item goes to its end after its `lusid` is ended or its reader has
//!   gone, writes the lines of its record under `--json`, and is held to a
//!   change set, which `lusid` stages as a file for the worker. A run of
//!   one directory's plan finishes after its `lusid` is killed, has front
//!   ends attached to it, is canceled by its name, and is held beside a
//!   client's calls of `lusid mcp`. The two tests of how a `stat` line
//!   reads are built on every system too, and so is the one of what a
//!   wait that gives up says of a held run's record, at the head with
//!   three more of such a wait that are marked. It marks its tests of a
//!   signal, a `command`, an `on_change`, `/proc`, `ps`, a gate that is a
//!   FIFO and the plain log's watch for a reader that has gone.
//! - `local_apply` applies a file and a directory through `lusid`: made by
//!   a first apply, left by a second and taken back by a third. It marks
//!   its test of a `command` and its one of a lock.
//! - `preview` previews the two, and a probe that fails on every system, as
//!   the worker's own `preview` does. It marks its tests of a `command`.
//! - `verbs` previews and applies a directory by the verb and the
//!   machine, and applies one held to a change set. It marks for Linux its
//!   tests of a way to another machine.
//! - `approved_apply` applies a change set a preview gave. Its plan hangs
//!   a handler on Unix alone, and it marks its two tests of a `command`.
//! - `selection` and `requires_key` run a part of a plan, and a plan
//!   whose `requires` names a key. `selection` marks its one test of a
//!   handler.
//! - `runs` lists and shows the runs `lusid` started, and `runs_read`
//!   those a worker made with no `lusid`
//!   ([`harness::ScratchProject::parse_by_hand`]), with a follower beside
//!   a second `lusid`.
//! - `final_event` and `json_stream` hold a run's last line in the plain
//!   log and its stream under `--json`. Each marks its tests of a
//!   `command`.
//! - `mcp`, `mcp_apply` and `mcp_runs` start `lusid mcp` and call its
//!   tools from a client: those that read a plan and preview it, the apply
//!   tool and its ask, and the three that read a machine's records. Each
//!   marks its tests of a `command`, `mcp` and `mcp_runs` those of a
//!   secret, and `mcp_apply` its one of a handler. `mcp` marks for Linux
//!   its test of the dev VM, and `mcp_apply` its one of an answer that
//!   comes once a machine is reached over SSH. The plan of two epochs in
//!   `mcp` hangs a handler on Unix alone.
//! - `mcp_cancel` cancels a held run through the server, and marks for
//!   Linux its test of the dev VM. `mcp_reading` holds the server that
//!   serves the reading tools alone, and `mcp_rehearse` what the rehearsal
//!   tool refuses before any VM: it marks for Linux its tests of what a
//!   build that holds the dev VM says. `mcp_sudo` holds that no tool takes
//!   a password, and marks its one test of `sudo`.
//! - `atom_names` and `event_names` hold the key and the path an atom goes
//!   by. Their plan has a `command` and a file's mode on Unix alone, and a
//!   directory in the command's place on Windows. `key_conflict` holds two
//!   items over one file.
//! - `plan_names` holds how a plan file and a source are named, with `/`
//!   on every system. It marks its test of a link, and two for Linux.
//! - `write_lock` holds what a preview refuses where an entry names no
//!   lock. It marks its tests over an entry with a `lock`, which a Windows
//!   entry takes none of, and those over a root.
//! - `machines_list` lists a project's machines, and marks its one test of
//!   a link. `record` holds that a run leaves its record in the scratch
//!   project.
//! - `examples` holds the example projects for a Mac and for Windows, and
//!   marks its tests of the macos example's `sh` script. `skill` holds the
//!   skill's page to the `lusid` it ships beside.
//! - `notices` holds what `lusid notices` prints where no project is,
//!   and that it lists what its worker's notices do.
//! - `check` reads a plan for the system its entry declares, on any
//!   machine, so a plan it holds names each type and each path as that
//!   system has them, and proves on Windows what it proves on Linux. It
//!   marks for Linux its tests of a way to another machine.
//!
//! What only a build for Windows does is in a module's `on_windows`:
//!
//! - in `held`, a Ctrl-C at a console, which stops the run, and a second,
//!   which leaves it, a worker started outside a job, and a handle `lusid`
//!   was started with;
//! - in `runs_read`, what `lusid` does with the worker in its cache;
//! - in `examples`, the windows example's PowerShell script.
//!
//! On Windows a scratch project removes its directory again until it goes:
//! the worker `lusid` unpacked there cannot be removed while a process
//! still runs from it, and one may at a test's end.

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
mod notices;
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
// Rests on a secret, which a plan for Windows holds none of: `secret` is a
// resource type for Linux and macOS alone.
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
mod write_lock;
