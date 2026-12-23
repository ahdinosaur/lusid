//! The `lusid` CLI. See the crate README for the subcommand surface.
//!
//! Architecture: the CLI doesn't run the apply pipeline in-process. It
//! spawns [`lusid-apply`](lusid_apply) (locally, in a dev VM, or over SSH
//! to a remote machine) and hands its stdout JSON to a reader in the
//! [`tui`] module, which the [`Renderer`] names: it draws the terminal UI's
//! live pipeline view, prints the plain log, or passes the stream on. The
//! terminal UI holds the worker's stderr in a pane of its own.
//!
//! On a terminal `lusid apply` runs two workers, one after the other: a
//! preview, which the terminal UI shows whole and asks about once, and on a
//! yes the apply held to that preview's change set
//! ([`tui::preview_then_apply`]). Where that apply stops short of its
//! change set, the terminal UI says why and offers the two again. A flag
//! that approves the apply, or no terminal, starts the apply alone
//! ([`approval`]).
//!
//! Stdout is the terminal UI's, or under `--json` the worker's stream and
//! nothing else. Every other line of an apply, a parse or a preview goes to
//! stderr: the plain digest, the worker's stderr, and this crate's own log,
//! which holds its lines while a screen of the terminal UI is up ([`log`]).
//!
//! `lusid check` is the one command that reads a plan in this process
//! ([`check`]). It is no run: it reaches no machine and starts no worker,
//! and its result is what it prints on stdout.
//!
//! `lusid mcp` serves a project to an agent over the Model Context
//! Protocol, see [`mcp`]. A tool of it that runs a worker reads the
//! worker's events itself, through [`Renderer::Events`].
//!
//! Every path reaches its machine through one interface, [`reach::Way`],
//! and starts its worker in one function, [`reach::run_worker`].
//! `preview`, `apply`, `runs` and `ssh` name a machine, as do the MCP
//! tools that reach one, and [`way_in_to`] says which way in its entry in
//! `lusid.toml` gives.
//!
//! `lusid runs` starts a worker that runs no plan: it reads the records
//! its machine keeps of its runs ([`cmd_runs`]). The listing is printed on
//! stdout, and one run's record is shown as its live run was.
//!
//! A build for macOS or for Windows holds the local mode alone
//! ([`holds`]). What its target leaves out is each item that names
//! `lusid-ssh` or `lusid-vm`, and the way into a root (`root`), which
//! rests on Linux. The rest of the other ways is this crate's own code
//! over a [`reach::Session`], and is compiled on every system, so that
//! the gate on Linux holds every line such a build compiles. Such a build
//! has no session to hand it, so it is not reached there, and the lints
//! that would name it as unused are off for that build alone: the build
//! for Linux still reports them.

#![cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, unused_imports, unused_variables)
)]

mod change_set;
mod check;
mod config;
mod embedded;
mod holds;
mod leave;
mod lock;
pub mod log;
mod mcp;
mod reach;
#[cfg(target_os = "linux")]
mod root;
mod stage;
mod strict;
#[cfg(test)]
mod test_stream;
mod tui;
mod worker;

use std::{
    borrow::Cow,
    env,
    io::Write,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use clap::{Args, FromArgMatches as _, Parser, Subcommand};
use comfy_table::Table;
use lusid_apply::{LockError, Read, Side};
use lusid_apply_stdio::{AppUpdate, ChangeSet, ListedRun, RunEnding, RunName, Runs, StreamReader};
use lusid_cmd::CommandError;
use lusid_ctx::{Context, ContextError};
use lusid_machine::{Machine, Remote};
use lusid_plan::SelectionName;
use lusid_secrets::cli::{CliEnv as SecretsCliEnv, CliError as SecretsCliError, SecretsCommand};
use lusid_secrets::{
    RecipientsError, ReencryptForTargetError, ReencryptedSecret, reencrypt_for_declared_machine,
    reencrypt_for_target,
};
#[cfg(target_os = "linux")]
use lusid_ssh::{
    HostKeyVerification, Ssh, SshConnectOptions, SshConnectRetry, SshError, SshKeypair,
    SshKeypairError, load_private_key,
};
use lusid_system::{Hostname, NoWindowsCase, OsKind};
#[cfg(target_os = "linux")]
use lusid_vm::{FormerId, Vm, VmError, VmOptions};
#[cfg(unix)]
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use secrecy::zeroize::Zeroizing;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::UnboundedSender;

use crate::change_set::ChangeSetFileError;
pub use crate::config::DEFAULT_LOG;
use crate::config::{Config, ConfigError, ListedMachine, ListedRemote, MachineConfig, OtherWay};
use crate::embedded::EmbeddedError;
use crate::holds::Starts;
use crate::leave::{EXIT_LEFT_RUN, LeftRun, NameTap, Watched, Watching};
use crate::mcp::McpError;
use crate::reach::{
    Approval, CHANGE_SET_FILE, DevWorker, Job, Mode, ROOT, Session, Volume, Way, WayIn, Worker,
    WorkerCommand, dev_share, dev_vm_id, dev_worker, run_worker, staged_secrets, start_here,
    start_reader_here, way_in,
};
use crate::tui::{
    Canceling, PassedOn, PassedTo, Screen, TuiError, collect, is_tty_stdout, keep, listed_ending,
    pass_record_through, pass_through, plain, plain_of_record, preview_then_apply, tui,
};
use crate::worker::{WorkerEnd, WorkerFailure};

/// Parsed CLI. The `lusid-apply` worker is baked into this binary at build
/// time for each supported target arch (see [`crate::embedded`] /
/// [`build.rs`](../../build.rs)) - there is no runtime override.
#[derive(Parser, Debug)]
#[command(name = "lusid", version, about = "Lusid CLI")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Cmd,

    #[arg(long = "config", env = "LUSID_CONFIG", global = true)]
    pub config_path: Option<PathBuf>,

    #[arg(long = "log", env = "LUSID_LOG", global = true)]
    pub log: Option<String>,

    /// Override `<root>/secrets` as the secrets directory (location of
    /// `lusid-secrets.toml` and `*.age` ciphertexts).
    #[arg(long = "secrets-dir", env = "LUSID_SECRETS_DIR", global = true)]
    pub secrets_dir: Option<PathBuf>,

    /// Path to an SSH private key for decrypting project secrets. Defaults
    /// to `~/.ssh/id_ed25519` when that file exists. Required by `preview`
    /// and `apply` where the machine has secrets, and by `secrets cat`,
    /// `secrets edit`, and `secrets rekey`; ignored by `check`, `secrets
    /// ls` and `secrets check`.
    #[arg(long = "identity", env = "LUSID_IDENTITY", global = true)]
    pub identity: Option<PathBuf>,

    /// Skip the ratatui TUI even when stdout is a terminal. Emits a line-
    /// buffered digest to stderr instead. Always implied when stdout is not
    /// a terminal (CI, pipes, redirects). A command under `--json` does
    /// neither.
    #[arg(long = "no-tui", env = "LUSID_NO_TUI", global = true)]
    pub no_tui: bool,
}

impl Cli {
    /// The command line this process was given, read as this build reads
    /// it ([`holds::command_line`]). A line that asks for help, or that
    /// does not read, is answered and the process exits, as clap has it.
    pub fn read() -> Self {
        let mut command = holds::command_line(OsKind::BUILT_FOR);
        let matches = command.clone().get_matches();
        Self::from_arg_matches(&matches).unwrap_or_else(|error| error.format(&mut command).exit())
    }
}

/// How a command that runs a worker writes what the worker reports. Each
/// `apply`, `parse` and `preview` takes it. `check` and `machines list`
/// each have a `--json` of their own, and no other command takes one, so
/// `--json` is refused where it would do nothing.
#[derive(Args, Debug, Clone, Copy)]
pub struct OutputArgs {
    /// Write the worker's event stream on stdout, one JSON object per line,
    /// and nothing else there. Draws no TUI and prints no digest. Logs go
    /// to stderr. An apply needs --yes or --change-set with it.
    #[arg(long = "json")]
    pub json: bool,
}

/// What approves an `apply`. With none of these the terminal UI previews
/// the plan, shows the whole preview and asks once, so an apply with no
/// terminal needs `--yes` or `--change-set`.
#[derive(Args, Debug, Clone)]
pub struct ApprovalArgs {
    /// Preview nothing and ask nothing: approve every epoch, unseen. An
    /// apply with no terminal to ask in (CI, pipes, --no-tui, --json)
    /// needs this or --change-set.
    #[arg(long = "yes", short = 'y')]
    pub yes: bool,

    /// Preview nothing, and ask in the terminal UI before each epoch that
    /// has something to do.
    ///
    /// A yes approves the changes of that epoch, as its prompt shows
    /// them. Needs a terminal. Refused beside --yes, which answers each
    /// ask itself, and beside --change-set.
    #[arg(long = "step", conflicts_with_all = ["yes", "change_set"])]
    pub step: bool,

    /// Apply exactly the change set a preview gave.
    ///
    /// FILE holds what `preview --json` wrote on stdout for the same
    /// machine. The change set in it is the approval, so the apply needs
    /// no terminal and no --yes. Each epoch is probed again, and the run
    /// stops before the first operation of an epoch that is not as the
    /// change set holds it, as when the machine or the plan has changed
    /// since the preview. A change the preview could not know is asked
    /// about in the terminal UI. With none, the run ends there as one
    /// that needs approval, and exits 4. Refused beside --yes, which would approve what the change
    /// set does not hold, and beside --select: the apply covers what the
    /// change set does, the selection of its preview included.
    #[arg(long = "change-set", value_name = "FILE", conflicts_with_all = ["yes", "select"])]
    pub change_set: Option<PathBuf>,
}

/// Whether a `preview` writes its machine's lock, and what lets it.
#[derive(Args, Debug, Clone, Copy)]
pub struct WriteLockArgs {
    /// Write the machine's lock, in place of a preview of its changes.
    ///
    /// The lock is the file the machine's entry names as `lock`. It is
    /// written from what the machine holds: every source of apt's, and
    /// every package the machine would have once each installed package
    /// is brought to what those sources hold and what the plan names is
    /// added, each with its version, its architecture and the SHA-256 of
    /// its file. The run fetches apt's lists on the machine, and changes
    /// nothing a plan manages. It probes no atom and shows no change
    /// set, and is held to no lock, so the file need not be there yet.
    ///
    /// With --root and with --dev it asks nothing. By any other way in
    /// it waits for a yes: --yes, or a `y` at the terminal's ask, before
    /// anything is started. Refused beside --select: a lock holds the
    /// packages of the whole plan.
    #[arg(long = "write-lock", conflicts_with = "select")]
    pub write_lock: bool,

    /// The yes that --write-lock waits for on a real machine: ask
    /// nothing. Needs --write-lock: a preview asks about nothing else.
    #[arg(long = "yes", short = 'y', requires = "write_lock")]
    pub yes: bool,
}

/// The part of the plan an `apply` or a `preview` covers. Each takes it.
/// With no `--select` a run covers the whole plan.
#[derive(Args, Debug, Clone)]
pub struct SelectArgs {
    /// Cover only what NAME selects and what that requires. May be given
    /// more than once.
    ///
    /// NAME is an atom's key, as `apt:curl`, or a path, as `web/nginx`. A
    /// key names its atom. A path names the atoms of the item at it, or
    /// every atom under the plan call at it. The run covers each atom a
    /// name names and every atom those require, and probes and changes no
    /// other: what depends on a selected atom is left out. A name that
    /// names no atom of the plan fails the run before anything is probed.
    #[arg(long = "select", value_name = "NAME")]
    pub select: Vec<SelectionName>,
}

/// The machine a `preview`, an `apply`, a `runs` or an `ssh` is of, and
/// whether it is reached in its dev VM.
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct MachineArgs {
    /// The machine, by its id in `lusid.toml`: its `[machines.<id>]`.
    ///
    /// How it is reached is read from its entry. An entry with a `remote`
    /// is reached over SSH, from any machine. An entry with none is this
    /// machine, and is refused where its `hostname` is not this machine's.
    #[arg(value_name = "MACHINE")]
    pub machine_id: String,

    /// Rehearse in the machine's dev VM, in place of the machine.
    ///
    /// The VM is a QEMU VM on this machine that matches the entry. It is
    /// made where there is none, booted where it is not running, and left
    /// running. The machine itself is not reached.
    #[arg(long = "dev")]
    pub dev: bool,
}

/// The root a `preview` or an `apply` runs inside, in place of the machine.
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct RootArgs {
    /// Run inside the root at DIR, in place of the machine.
    ///
    /// DIR holds a root file system that no machine is booted from, such
    /// as the mounted root of an image. The worker runs inside it as
    /// root, in mount, process and host-name spaces of its own, and is
    /// told it is offline: nothing is started there. The machine's entry
    /// gives the plan and what the plan reads as `system`, and neither
    /// its `remote` nor its `hostname` is read. Needs root's privileges,
    /// which lusid does not raise. Refused beside --dev.
    #[arg(long = "root", value_name = "DIR", conflicts_with = "dev")]
    pub root: Option<PathBuf>,
}

/// How a `preview` or an `apply` reaches what it runs on: by a way in to
/// the machine, or inside a root that stands for it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reached {
    By(WayIn),

    InRoot(PathBuf),
}

impl Reached {
    /// What `machine` and `root` name. A root names a way, as the dev
    /// VM's flag does, so with one the entry is looked up and neither its
    /// `remote` nor its `hostname` is read: an entry of any Linux machine
    /// is built alike. An entry that declares macOS is refused: lusid
    /// builds no root of a Mac. So is a root in a build that holds no
    /// way into one: `os` is the system this `lusid` was built for.
    fn read(
        os: OsKind,
        config: &Config,
        machine: &MachineArgs,
        root: RootArgs,
    ) -> Result<Self, ConfigError> {
        match root.root {
            Some(root) => {
                holds::refuses(os, &machine.machine_id, OtherWay::Root)?;
                let entry = config.get_machine(&machine.machine_id)?;
                reach::refuses_for_its_os(&machine.machine_id, &entry.machine, OtherWay::Root)?;
                let id = &machine.machine_id;
                reach::refuses_a_side(id, entry.side, OtherWay::Root)?;
                Ok(Reached::InRoot(root))
            }
            None => machine.way_in(config, Starts::ARun).map(Reached::By),
        }
    }

    /// Run the worker for the machine `machine_id` names, by the way in
    /// or inside the root ([`cmd_run`], [`root::run_root`]).
    async fn run<Out>(
        &self,
        config: Config,
        machine_id: String,
        secrets_dir: PathBuf,
        identity_path: Option<PathBuf>,
        mode: Mode,
        renderer: Renderer<'_, Out>,
    ) -> Result<(), AppError>
    where
        Out: PassedTo,
    {
        match self {
            Reached::By(way) => {
                // A person gave this command, so their Ctrl-C stops the
                // run it starts, by the one function that cancels.
                let way = *way;
                let (project, id, secrets) =
                    (config.clone(), machine_id.clone(), secrets_dir.clone());
                leave::a_person_stops_a_run_by(move |run| {
                    Box::pin(cancel_run(
                        way,
                        project.clone(),
                        id.clone(),
                        secrets.clone(),
                        run,
                    ))
                });
                cmd_run(
                    way,
                    config,
                    machine_id,
                    secrets_dir,
                    identity_path,
                    mode,
                    renderer,
                )
                .await
            }
            // A root holds no key of the machine's to decrypt for, so the
            // identity is not read.
            #[cfg(target_os = "linux")]
            Reached::InRoot(root) => {
                root::run_root(root, config, machine_id, secrets_dir, mode, renderer).await
            }
            // Only a build for Linux reads a root: `Reached::read` refused it.
            #[cfg(not(target_os = "linux"))]
            Reached::InRoot(_) => Err(not_in_this_build(machine_id, OtherWay::Root)),
        }
    }
}

impl MachineArgs {
    /// The way in to the machine these name, for a worker started for
    /// `starts` ([`way_in_to`]).
    fn way_in(&self, config: &Config, starts: Starts) -> Result<WayIn, ConfigError> {
        way_in_to(config, &self.machine_id, self.dev, starts)
    }
}

/// The way in to the machine `machine_id` names, or to its dev VM where
/// `dev` is set, by its entry in `config`, for a worker started for
/// `starts` ([`way_in`]). Reaches no
/// machine: it reads `config` and this machine's hostname. Every command
/// and every MCP tool that names a machine picks its way there by this,
/// so a way this build does not hold is refused here, as [`way_in`] has
/// it of the system this `lusid` was built for.
fn way_in_to(
    config: &Config,
    machine_id: &str,
    dev: bool,
    starts: Starts,
) -> Result<WayIn, ConfigError> {
    let entry = config.get_machine(machine_id)?;
    let this_hostname = Hostname::get().map_err(ConfigError::GetHostname)?;
    way_in(
        OsKind::BUILT_FOR,
        machine_id,
        &entry.machine,
        dev,
        &this_hostname,
        starts,
    )
}

impl ApprovalArgs {
    /// How the apply these flags were given to gets its approval, where
    /// the terminal UI is there to ask in or not, and `selection` is the
    /// names `--select` gave. A change set's file is read here, so a file
    /// that holds none is refused before any machine is reached.
    async fn settle(
        self,
        use_tui: bool,
        selection: Vec<SelectionName>,
    ) -> Result<ApplyFlow, AppError> {
        let change_set = match self.change_set {
            Some(path) => match change_set::read(&path).await {
                Ok(change_set) => Some((change_set, path)),
                Err(reason) => return Err(AppError::ChangeSetFile { path, reason }),
            },
            None => None,
        };
        approval(change_set, self.yes, self.step, use_tui, selection)
    }
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Say whether the project's plans are sound, with no machine reached.
    ///
    /// Each machine's plan is read on this machine as far as a parse
    /// goes: the plan loads, its params and its host paths validate, its
    /// items expand to atoms, atoms of one key agree, and the epochs
    /// order. Nothing is probed. What a plan reads as `system` is what the
    /// machine's entry in `lusid.toml` declares: its `hostname`, its
    /// `arch`, its `os`, and its `user` where it declares one. A line is
    /// printed on stdout for each machine. Exits 1 where a plan has a
    /// mistake, which its line places by the plan file, the line and the
    /// column.
    Check {
        /// The machine whose plan to check, by its id in `lusid.toml`.
        /// With none, the plan of every machine is checked, in the order
        /// of their ids.
        #[arg(value_name = "MACHINE")]
        machine_id: Option<String>,

        /// Print the result as one JSON object on stdout, and nothing
        /// else there.
        #[arg(long = "json")]
        json: bool,
    },
    /// Show what a machine's whole plan would change on it, without
    /// applying it.
    ///
    /// The machine is reached as its entry in `lusid.toml` says. With
    /// --dev the run goes to its dev VM, in place of the machine. Reaching
    /// either stages lusid's own files there.
    /// Every atom is probed, nothing is asked and no operation is run, so
    /// nothing a plan manages is changed. A probe is a read, except the
    /// probe of a `@resource/command` item, which runs the plan's own
    /// `is_installed`. On a terminal the terminal UI shows the whole
    /// preview. With none, or under --no-tui, the plain log is printed on
    /// stderr. Its last lines are the change set, which is its digest,
    /// each atom that would change and each handler that would fire, and
    /// then how the run ended.
    Preview {
        #[command(flatten)]
        machine: MachineArgs,
        #[command(flatten)]
        root: RootArgs,
        #[command(flatten)]
        select: SelectArgs,
        #[command(flatten)]
        output: OutputArgs,
        #[command(flatten)]
        lock: WriteLockArgs,
    },
    /// Apply a machine's plan to it.
    ///
    /// The machine is reached as its entry in `lusid.toml` says. With
    /// --dev the run goes to its dev VM, in place of the machine.
    ///
    /// On a terminal, with none of --yes, --change-set and --step, the
    /// plan is previewed first. The terminal UI shows the whole preview
    /// and asks once, and a yes applies exactly the change set it showed.
    /// A no applies nothing, and exits 130. A preview that finds nothing
    /// to change asks nothing. Where the apply stops short of the change
    /// set, the terminal UI says why, and offers a fresh preview, shown
    /// as what differs from the one that was approved. With no terminal
    /// an apply needs --yes or --change-set.
    Apply {
        #[command(flatten)]
        machine: MachineArgs,
        #[command(flatten)]
        root: RootArgs,
        #[command(flatten)]
        approval: ApprovalArgs,
        #[command(flatten)]
        select: SelectArgs,
        #[command(flatten)]
        output: OutputArgs,
    },
    /// List the runs a machine keeps a record of, or follow one of them
    /// to its end.
    ///
    /// The machine is reached as its entry in `lusid.toml` says. With
    /// --dev the records are those of its dev VM. Reaching either stages
    /// lusid's worker there and nothing else, and the worker reads its own
    /// records and runs no plan: it is no run, and keeps no record.
    ///
    /// With no RUN, every run a record is kept of is listed on stdout,
    /// newest first: its name, what it was, when it began and how it
    /// ended. A run whose record holds no final event has not ended: the
    /// listing says whether it is in flight, or did not end. Exits 0 once
    /// the listing is printed.
    ///
    /// With a RUN, that run is shown from its record as its live run was:
    /// the terminal UI on a terminal, else the plain log on stderr, or
    /// under --json the record's lines on stdout. A run in flight is
    /// followed: what its record holds is shown, then each event as the
    /// run writes it, to the final event. The terminal UI answers an ask
    /// that stands, and `x` there tells the run to stop, once it has asked.
    /// Any number of these may follow one run, and none changes it. Exits
    /// as the run ended, with the code its worker exited with, which an
    /// `apply` or a `preview` that stays to the end gives too, and 1 for a
    /// run that is over with no final event.
    ///
    /// With a RUN and --cancel, the run is told to stop first, and then
    /// followed to its end as without the flag.
    Runs {
        #[command(flatten)]
        machine: MachineArgs,

        /// The run to follow, by its name, as the listing gives it:
        /// `20261206-023643-123-apply`. No other text is a name.
        #[arg(value_name = "RUN")]
        run: Option<RunName>,

        /// With no RUN, print the listing as one JSON document on stdout.
        /// With a RUN, write the lines of its record on stdout, as the run
        /// wrote them, and nothing else there.
        #[arg(long = "json")]
        json: bool,

        /// Start at the line whose sequence number is SEQ, for a reader
        /// that has the lines before it: every line from that one on is
        /// written, none missing and none twice.
        ///
        /// The stream's first line, the version, is written ahead of it,
        /// so a reader checks the version before it reads on. Takes a RUN
        /// and --json: the plain log is made of the stream from its start.
        #[arg(long = "from", value_name = "SEQ", requires = "run", requires = "json")]
        from: Option<u64>,

        /// Tell the run to stop, then follow it to its end.
        ///
        /// The run cuts nothing in the middle: the probes or the operation
        /// that is out run to their end, nothing more is started, and the
        /// run ends as aborted, which exits 130. What it changed before
        /// stays changed. Nobody is asked: whoever can run this can apply
        /// to the machine. A run that is over is refused by its name, and
        /// nothing changes. Takes a RUN.
        #[arg(long = "cancel", requires = "run")]
        cancel: bool,
    },
    /// Open a shell on a machine.
    ///
    /// The machine is reached over SSH as its entry in `lusid.toml` says,
    /// so it needs a `remote`. With --dev the shell is in its dev VM, in
    /// place of the machine. A machine whose entry has no `remote` is this
    /// one, which this opens no shell on.
    Ssh {
        #[command(flatten)]
        machine: MachineArgs,
    },
    #[doc = " Manage machine definitions"]
    Machines {
        #[command(subcommand)]
        command: MachinesCmd,
    },
    #[doc = " Manage age-encrypted project secrets"]
    Secrets {
        #[command(subcommand)]
        command: SecretsCommand,
    },
    /// Serve the project to an agent over the Model Context Protocol, on
    /// stdin and stdout. Its reading tools change nothing a plan manages,
    /// and its writing tools may.
    Mcp {
        /// Serve the reading tools alone: list no writing tool, and answer
        /// a call of one as a call of a tool the server does not have. For
        /// a session that is to read and nothing else, such as one with
        /// nobody at it.
        #[arg(long)]
        reading: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum MachinesCmd {
    #[doc = " List machines from lusid.toml"]
    List {
        /// Print the machines as one JSON array on stdout, and nothing else
        /// there.
        #[arg(long = "json")]
        json: bool,
    },
}

#[derive(Error, Debug)]
pub enum AppError {
    #[error(transparent)]
    Config(#[from] ConfigError),

    /// A locked machine's lock file is not there, or is no lock. Raised
    /// before any way in is taken, so no worker was started.
    #[error(transparent)]
    Lock(#[from] LockError),

    /// `preview --write-lock` of a machine whose entry names no lock, so
    /// there is no file to write. Raised before anything is started.
    #[error(
        "the entry of the machine {machine} names no lock, so there is no file to write one to: \
         give the entry a `lock`, the file's place in the project, as `lock = \"locks/{machine}.lock\"`"
    )]
    NoLockNamed { machine: String },

    /// `preview --write-lock` by a way in to a real machine, with no
    /// `--yes` and no terminal to ask in. Nothing was started, so
    /// nothing was fetched.
    #[error(
        "writing the lock of the machine {machine} waits for a yes: it fetches apt's lists on \
         the machine and picks a version for every package. Pass --yes / -y, or run from a \
         terminal to be asked. In a root (--root) and in the dev VM (--dev) it asks nothing. \
         Nothing was started, and nothing was fetched"
    )]
    NoYesToWriteLock { machine: String },

    /// The person at the terminal said no to writing a lock. Nothing was
    /// started.
    #[error("no yes to writing the lock, so nothing was started and no lock was written")]
    LockNotApproved,

    /// The answer to the ask about writing a lock could not be read.
    #[error("failed to read the answer from the terminal: {0}")]
    ReadYes(#[source] std::io::Error),

    /// A preview that was to write a lock ended well and sent none.
    #[error("the run ended with no lock in its stream, so no lock was written")]
    NoLockSent,

    /// What the worker sent as the machine's lock reads as none, so it
    /// was not written.
    #[error("the worker sent a lock that reads as none, so no lock was written: {reason}")]
    LockSentIsNone { reason: String },

    /// The lock could not be written into the project.
    #[error("the lock could not be written at {}: {source}", path.display())]
    LockNotWritten {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error(transparent)]
    Command(#[from] CommandError),

    /// A command this build of lusid does not hold was given.
    #[error("the command was refused before its machine was read: {0}")]
    CommandNotHeld(#[from] holds::CommandNotHeld),

    #[cfg(target_os = "linux")]
    #[error(transparent)]
    Vm(#[from] VmError),

    #[cfg(target_os = "linux")]
    #[error(transparent)]
    Ssh(#[from] SshError),

    #[error("failed to convert params toml to json: {0}")]
    ParamsTomlToJson(#[from] serde_json::Error),

    /// The facts a machine's entry declares could not be written as the
    /// JSON its worker is handed as `--system`.
    #[error("failed to write the machine's declared facts as json: {0}")]
    SystemToJson(#[source] serde_json::Error),

    #[error(transparent)]
    Tui(#[from] TuiError),

    #[error(transparent)]
    Secrets(#[from] SecretsCliError),

    #[error("failed to re-encrypt secrets for target: {0}")]
    ReencryptSecrets(#[from] ReencryptForTargetError),

    #[cfg(target_os = "linux")]
    #[error("failed to serialize VM SSH keypair: {0}")]
    SshKeypair(#[from] SshKeypairError),

    #[error(transparent)]
    Embedded(#[from] EmbeddedError),

    /// A run into a root was refused, or went wrong inside the root.
    #[cfg(target_os = "linux")]
    #[error(transparent)]
    Root(#[from] root::RootError),

    /// A run or a shell in a dev VM could not find lusid's own directories
    /// on this machine, where a VM is kept, or could not make its HTTP client.
    #[error("failed to set up lusid's directories and HTTP client for the dev VM: {0}")]
    DevContext(#[source] ContextError),

    /// `lusid mcp` ended, and not by its client closing stdin.
    #[error("failed to serve MCP: {0}")]
    Mcp(#[source] McpError),

    /// A session did not take a file it was asked to put on its machine:
    /// one that takes none, or in a test a stand-in told to fail the put.
    #[error("a file could not be put on the machine: {0}")]
    PutRefused(#[source] std::io::Error),

    #[error("failed to read output from remote SSH command: {0}")]
    ReadSshOutput(#[source] tokio::io::Error),

    /// A run or a shell over SSH was asked of a machine whose entry has no
    /// `remote`.
    ///
    /// Note(cc): no command or tool reaches this, since each picks its way
    /// in through `way_in_to`, which takes SSH only for an entry with a
    /// `remote`. It stays as `run_remote`'s and `ssh_remote`'s own guard.
    #[error(
        "machine {machine_id:?} is not configured for remote management - \
         add a [machines.{machine_id}] `remote = {{ host = \"...\" }}` block"
    )]
    NoRemoteConfig { machine_id: String },

    /// `ssh` named a machine whose entry has no `remote`, which is this
    /// one, so there is no machine to open a shell on.
    #[error(
        "machine {machine_id:?} is this machine: its entry has no `remote`, so `lusid ssh` \
         opens no shell on it - use --dev for a shell in its dev VM"
    )]
    SshToThisMachine { machine_id: String },

    /// The identity `lusid` would read lies in the project, which the dev
    /// VM of the machine mounts whole. No VM was made, started or reached.
    #[error(
        "the identity {} lies in the project, {}, which the dev VM of {machine_id:?} mounts \
         whole: the key that opens the project's secrets would be a file the guest reads, so \
         no VM was booted. Keep the identity outside the project, and name it with \
         `--identity` or `LUSID_IDENTITY`",
        identity.display(),
        project.display()
    )]
    IdentityInTheShare {
        machine_id: String,
        identity: PathBuf,
        project: PathBuf,
    },

    #[error("HOME env var is unset and no `ssh_key` configured for remote machine")]
    HomeUnset,

    #[error("failed to ensure SSH config directory exists at {}: {source}", path.display())]
    EnsureSshDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error(
        "cannot expand leading `~` in {path}: only `~` and `~/...` are supported \
         (no `~user` syntax)",
        path = path.display()
    )]
    UnsupportedTildePath { path: PathBuf },

    #[error(
        "invalid `remote.user`: {user:?} (must be 1..=32 ASCII alphanumeric/underscore/dash; \
         first character must be alphanumeric or underscore, not a dash)"
    )]
    InvalidSshUser { user: String },

    #[cfg(target_os = "linux")]
    #[error(
        "failed to load operator SSH private key from {}: {source}",
        path.display()
    )]
    LoadOperatorKey {
        path: PathBuf,
        #[source]
        source: SshKeypairError,
    },

    #[error(
        "operator SSH private key at {} is passphrase-protected, which is \
         not supported; decrypt with `ssh-keygen -p -f <path>` or use an \
         unencrypted key",
        path.display()
    )]
    LoadOperatorKeyEncrypted { path: PathBuf },

    #[error("failed to bootstrap /var/lib/lusid on target (exit {exit:?}): {stderr}")]
    BootstrapRemoteDir { exit: Option<u32>, stderr: String },

    /// The first step of the remote way was answered by the box's own
    /// worker, which opens every session with its version: the box is
    /// strict, and its sshd starts that worker whatever is asked of it.
    /// The worker found no opening and refused the session, so nothing
    /// was staged and nothing changed. `said` is the worker's refusal.
    #[error(
        "the machine answered lusid's first command with its own worker, which refused the \
         session: it is a strict box, whose sshd allows this key that one command, and its \
         entry does not say so. Nothing was staged there and nothing was changed. Add `strict \
         = true` to the entry's `remote`. The box's worker said: {said}"
    )]
    StrictBox { said: String },

    /// The entry says its box is strict, and the box did not answer a
    /// session with a worker's version: its sshd handed the command to a
    /// shell, which found no `lusid-apply`, or found one that knows no
    /// `--session`. Nothing of an opening was sent.
    #[error(
        "the entry of machine {machine_id:?} says its box is strict, with `strict = true` in \
         its `remote`, and the box is not: it did not answer `lusid-apply --session` with its \
         own worker's version (exit {exit:?}), so lusid sent it nothing. A strict box holds \
         its own worker and starts it as the forced command of the key that reaches it. The \
         box said: {said}"
    )]
    NotAStrictBox {
        machine_id: String,
        exit: Option<u32>,
        said: String,
    },

    /// A strict box's worker speaks another version of the stream than
    /// this lusid. A session takes a sender of the worker's own version
    /// alone, so nothing was sent and nothing changed.
    #[error(
        "the worker of the strict box {machine_id:?} speaks version {box_version} of the \
         stream, and this lusid speaks version {lusid_version}: a strict box takes a sender \
         of its own worker's version alone, so lusid sent it nothing and nothing was changed. \
         Reach it with a lusid of version {box_version}, or make the box again from an image \
         whose worker is of version {lusid_version}"
    )]
    BoxOfAnotherVersion {
        machine_id: String,
        box_version: u32,
        lusid_version: u32,
    },

    /// `ssh` named a machine whose entry says its box is strict: its sshd
    /// starts the box's own worker whatever is asked of it, and opens no
    /// shell.
    #[error(
        "machine {machine_id:?} is a strict box: its entry's `remote` says `strict = true`, \
         so its sshd starts the box's own worker and nothing else, and `lusid ssh` opens no \
         shell on it - use --dev for a shell in its dev VM"
    )]
    SshToAStrictBox { machine_id: String },

    /// A file or a directory of the project that a session would send to
    /// a strict box could not be read. The line that begins was not sent,
    /// so no run began.
    #[error("failed to read {} to send it to the box: {source}", path.display())]
    ReadToSend {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A file of the project that a session would send to a strict box
    /// has a name that is not UTF-8, which a session's header cannot
    /// hold. The line that begins was not sent, so no run began.
    #[error(
        "the name of {} is not UTF-8, so no session can send it to a strict box: no run began",
        path.display()
    )]
    NameToSend { path: PathBuf },

    #[error("failed to write a session's request as JSON: {0}")]
    RequestToJson(#[source] serde_json::Error),

    /// The test's door `LUSID_FORCED_COMMAND` holds no command line.
    #[error("LUSID_FORCED_COMMAND holds no command line a shell would read: {line:?}")]
    ForcedCommand { line: String },

    /// The directory a run's files are staged in could not be made and
    /// held on the machine, under a name no other run's has. Nothing was
    /// staged. `stderr` is the log of the worker's file, which was started
    /// to hold the directory.
    #[error(
        "failed to make the directory staged for this run, {dir}, on the machine \
         (exit {exit:?}): {stderr}"
    )]
    MakeRunStage {
        dir: String,
        exit: Option<u32>,
        stderr: String,
    },

    /// The worker was put beside its path on the machine, and could not
    /// be moved into place there, or for a user other than root could not
    /// be installed as root's.
    #[error("failed to put lusid-apply in place on the machine (exit {exit:?}): {stderr}")]
    InstallApplyBinary { exit: Option<u32>, stderr: String },

    /// `runs` named a run the machine keeps no record of: none was kept
    /// under that name by the user the worker runs as there, or a later
    /// run of its kind has dropped it.
    #[error("machine {machine_id:?} keeps no record of the run {run}")]
    NoRecord { machine_id: String, run: RunName },

    /// A cancel named a run that is over: it ended, or its worker was
    /// killed. Nothing was canceled, and nothing changed.
    #[error(
        "the run {run} of machine {machine_id:?} is over, so nothing was canceled; \
         `lusid runs {machine_id} {run}` shows how it ended"
    )]
    RunOver { machine_id: String, run: RunName },

    /// A call of an MCP tool started nothing in its machine's dev VM: the
    /// VM was not handed to it, or the session into it is gone. No command
    /// comes here: one boots its VM itself.
    #[error("nothing was started in the dev VM: {0}")]
    NoDevVm(#[from] mcp::NoDevVm),

    /// `runs` followed a run to its final event, which says the run did
    /// not succeed. `code` is what a worker exits with for that ending,
    /// and so what `lusid` exits with: the read itself went well.
    #[error(
        "the run {run} of machine {machine_id:?} did not succeed, so lusid exits as that \
         run's worker did, with {code}"
    )]
    RunDidNotSucceed {
        machine_id: String,
        run: RunName,
        code: i32,
    },

    /// `runs` followed a run to the end of its record, which holds no
    /// final event, and no worker holds the record: the run was killed, its
    /// machine went down while it ran, or it could not write its record to
    /// the end.
    #[error(
        "the run {run} of machine {machine_id:?} did not end: its record holds no final \
         event, and no worker holds it"
    )]
    RunDidNotEnd { machine_id: String, run: RunName },

    /// What the worker wrote for `runs` is no listing of this version:
    /// the worker and this `lusid` are of two builds.
    #[error("what the worker wrote is no listing of the machine's runs: {0}")]
    RunsListing(#[source] serde_json::Error),

    /// A line could not be written to stdout, as when its reader has gone.
    #[error("failed to write to stdout: {0}")]
    WriteStdout(#[source] std::io::Error),

    /// A line of `lusid`'s own could not be written to stderr, as when its
    /// reader has gone.
    #[error("failed to write to stderr: {0}")]
    WriteStderr(#[source] std::io::Error),

    /// `check` with no machine named was given a project that declares
    /// none, so it would read no plan and say nothing is wrong.
    #[error("{} declares no machine, so there is no plan to check", config.display())]
    NoMachineToCheck { config: PathBuf },

    /// `check --json` could not encode its result.
    #[error("failed to encode the check as JSON: {0}")]
    CheckJson(#[source] serde_json::Error),

    /// `check` found a mistake in the plan of each of `machines`, of the
    /// `checked` it read. Each mistake is on stdout, with its place.
    #[error(
        "the plan of {} of {checked} machine(s) checked is not sound: {}",
        machines.len(),
        machines.join(", ")
    )]
    NotSound {
        machines: Vec<String>,
        checked: usize,
    },

    /// An apply was given no approval and has no terminal UI to ask for
    /// one in.
    #[error(
        "interactive confirmation requires a TTY; pass --change-set <file> with what a \
         preview wrote under --json, or --yes / -y to auto-accept every epoch, or run from \
         a terminal without --no-tui or --json"
    )]
    NoApproval,

    /// The terminal UI showed an apply's preview and was left with no yes
    /// to it: the operator said no, or left before the ask or at it. No
    /// apply of that preview was started. Where the preview was made
    /// after an apply stopped, what that apply had applied stays applied.
    #[error("the terminal UI was left with no yes to the preview, so no apply of it was started")]
    NotApproved,

    /// `lusid` left a run before the run had ended: a signal ended
    /// `lusid`, the terminal UI was left, the program that read `--json`
    /// went away, or the session to the run's machine closed. The run is
    /// its worker's, and goes on. Or `lusid` followed a run through its
    /// record, and stopped before it had shown how the run ended.
    #[error(transparent)]
    LeftRun(LeftRun),

    /// The file `--change-set` names holds no change set an apply can
    /// take. No machine was reached. The reason says what to do.
    #[error("no change set can be taken from {}: {reason}", path.display())]
    ChangeSetFile {
        path: PathBuf,
        #[source]
        reason: ChangeSetFileError,
    },

    /// A change set could not be written as the JSON its worker reads.
    #[error("failed to write the change set as JSON: {0}")]
    ChangeSetToJson(#[source] serde_json::Error),

    /// A way in started a worker for an apply held to a change set and
    /// staged the change set nowhere. The way is at fault, and no input:
    /// its `start` hands `Job::command` where it put the file.
    #[error("the change set was not staged for the worker, so no worker was started")]
    ChangeSetNotStaged,

    /// An apply on this machine could not write its change set where its
    /// worker reads it, in lusid's cache.
    #[error("failed to stage the change set for the worker at {}: {source}", path.display())]
    StageChangeSet {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A path the plan writes holds a `..` that follows a symlink, in a
    /// `module` or in a host path. A run in a dev VM or over SSH reads a
    /// copy of the project that holds no symlink, and would read another
    /// file there, so none was started. `error` is the mistake a check of
    /// the plan gives. Write the path so that no symlink comes before the
    /// `..`.
    #[error(
        "the plan has a mistake, and no run was started ({}): {}",
        tui::kind_word(&error.kind),
        tui::placed(&error.kind, &error.message)
    )]
    PlanRefused {
        /// Boxed, so that a mistake's fields do not size every error.
        error: Box<lusid_apply_stdio::RunError>,
    },

    /// The plan reads a file that a symlink of the project leads to
    /// outside the project. The dev VM of an entry with no `remote` mounts
    /// the project and nothing else of this machine, so the run there would
    /// read the file as missing, and none was started. Keep the file in the
    /// project.
    #[error(
        "the plan reads {} of the project, which leads to {}, outside the project at {}: \
         the dev VM mounts the project and nothing else of this machine, so a run there \
         would not find the file, and none was started; keep the file in the project",
        read.display(),
        leads_to.display(),
        project.display()
    )]
    OutsideTheMount {
        /// What the plan reads, by its place in the project.
        read: PathBuf,

        /// Where this machine's disk leads from there, every symlink
        /// followed.
        leads_to: PathBuf,

        /// The project's directory, which the VM mounts.
        project: PathBuf,
    },

    /// The read of a plan for what its run stages did not come back: the
    /// thread it ran on panicked. That is a fault of lusid's, and no
    /// mistake of the plan.
    #[error("failed to read the plan for what its run stages: {0}")]
    ReadBeside(#[source] tokio::task::JoinError),

    /// The secrets directory holds a `..` that follows a symlink. A run in
    /// a dev VM or over SSH reads a copy of the project that holds no
    /// symlink, where the directory's text leads elsewhere, so none was
    /// started. Name the directory so that no symlink comes before the
    /// `..`.
    #[error("the secrets directory cannot be spelled one way, and no run was started: {0}")]
    SecretsDir(#[source] lusid_params::DotDotAfterSymlink),

    /// The command reached a piece that no build for Windows holds yet.
    #[error(transparent)]
    NoWindowsCase(#[from] NoWindowsCase),
}

/// The code `lusid` exits with where an apply's change set was not applied
/// in full: the worker's own code for a change set it refused and for a run
/// that stopped at an epoch that is not as approved
/// (`lusid-apply/src/main.rs`), and `lusid`'s for a file it read and could
/// take no change set from. A fresh preview mends each.
const EXIT_CHANGE_SET_NOT_APPLIED: i32 = 3;

/// The code `lusid` exits with where the operator gave no yes to the
/// preview an apply showed: the worker's own code for a run aborted at an
/// ask (`lusid-apply/src/main.rs`).
const EXIT_NOT_APPROVED: i32 = 130;

impl AppError {
    /// The code `lusid` exits with for this error: a worker's failure gives
    /// `WorkerFailure::exit_code`, a file that was read and holds no change
    /// set an apply can take gives the worker's code for a change set it
    /// refused, a preview that got no yes gives the worker's code for an
    /// abort, a run left in flight or no longer followed gives a code no
    /// worker exits with, a run that was followed to an ending that is no
    /// success gives the worker's code for that ending, and every other
    /// error gives 1. A file that could not be read is one of those: no
    /// fresh preview mends a path that names nothing.
    pub fn exit_code(&self) -> i32 {
        match self {
            AppError::Tui(TuiError::Worker(failure)) => failure.exit_code(),
            AppError::ChangeSetFile {
                reason:
                    ChangeSetFileError::Stream(_)
                    | ChangeSetFileError::NoChangeSet
                    | ChangeSetFileError::TwoChangeSets,
                ..
            } => EXIT_CHANGE_SET_NOT_APPLIED,
            AppError::NotApproved | AppError::LockNotApproved => EXIT_NOT_APPROVED,
            AppError::LeftRun(_) => EXIT_LEFT_RUN,
            AppError::RunDidNotSucceed { code, .. } => *code,
            _ => 1,
        }
    }
}

/// Resolve the config path (CLI flag → `LUSID_CONFIG` env → CWD → `.`) and
/// load `lusid.toml` from it.
pub async fn get_config(cli: &Cli) -> Result<Config, AppError> {
    let config_path = cli
        .config_path
        .clone()
        .or_else(|| env::var("LUSID_CONFIG").ok().map(PathBuf::from))
        .or_else(|| env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let config = Config::load(&config_path, cli).await?;
    Ok(config)
}

/// What `lusid` does with a worker's stream, picked once per command at
/// dispatch.
#[derive(Debug)]
enum Renderer<'events, Out> {
    /// Draw the terminal UI on stdout: on the screen the caller keeps,
    /// where its command shows more than one run, and else on a screen of
    /// this run's own.
    Tui(Option<&'events mut Screen>),

    /// Print a digest on stderr, a line per event.
    Plain,

    /// Print the digest of a run's record, read back, and of each line
    /// its run writes meanwhile where the worker follows it: as `Plain`
    /// does, but that a record with no final event is no failed read. Its
    /// run did not end, and the digest's last line says so. How the run
    /// ended is handed back, as soon as the digest has shown it: the final
    /// event's word, and `None` until then.
    PlainOfRecord(&'events mut Option<RunEnding>),

    /// Pass the stream on as it is to `Out`: stdout, or a test's stand-in
    /// for it.
    Json(Out),

    /// Pass the lines of a run's record on to `out`, as `Json` does a live
    /// stream, each read by `reader` first: a reader from the point the
    /// worker writes the record from, with the version ahead of it, or one
    /// of a part of the record. A record with no final event is no failed
    /// read, and how the run ended is handed back as `PlainOfRecord` does.
    JsonOfRecord {
        out: Out,
        reader: StreamReader,
        ended: &'events mut Option<RunEnding>,
    },

    /// Hand each event to a caller that reads the run itself, as an MCP
    /// tool does, and say no to an epoch that asks to be applied. Nothing
    /// goes to stdout, so `Out` is only a placeholder.
    Events(&'events mut Vec<AppUpdate>),

    /// Read the run to its end as `Events` does, and hand each event on as
    /// it arrives, to a caller that may stop listening before the run has
    /// ended: an MCP tool that returns once its run has said its name, and
    /// leaves the run to go on. The run is read to its end all the same, so
    /// that its worker never waits on a pipe nobody reads.
    Passed(UnboundedSender<AppUpdate>),

    /// Keep what the worker wrote on stdout, whole and unread, for a caller
    /// that reads it itself: a listing of the machine's runs, which is no
    /// stream. Nothing goes to stdout, so `Out` is only a placeholder.
    Kept(&'events mut Vec<u8>),
}

impl Renderer<'static, tokio::io::Stdout> {
    /// The renderer of a `preview`'s run or an `apply`'s, which pick
    /// alike. `--json` asks for the stream itself, whatever stdout is.
    /// Without it the TUI is drawn only when the operator did not opt out
    /// and stdout is a real terminal, so that a pipe never gets ratatui's
    /// escape sequences.
    fn pick(json: bool, no_tui: bool, stdout_is_tty: bool) -> Self {
        if json {
            Renderer::Json(tokio::io::stdout())
        } else if !no_tui && stdout_is_tty {
            Renderer::Tui(None)
        } else {
            Renderer::Plain
        }
    }

    /// This renderer, picked as for a live run, as the one that shows a
    /// run from its record: what `runs <machine> <run>` is given. On a
    /// terminal that is the terminal UI, on `screen`, the screen of a run
    /// `lusid` came back to. Else it is the plain log, or under `--json`
    /// the record's lines from the line `from`, and each hands how the
    /// run ended back through `ended`. A renderer [`pick`](Self::pick)
    /// never gives is given back as it is.
    fn of_a_record<'events>(
        self,
        from: u64,
        ended: &'events mut Option<RunEnding>,
        screen: &'events mut Screen,
    ) -> Renderer<'events, tokio::io::Stdout> {
        match self {
            Renderer::Json(out) => Renderer::JsonOfRecord {
                out,
                reader: StreamReader::from_point(from),
                ended,
            },
            Renderer::Tui(_) => Renderer::Tui(Some(screen)),
            Renderer::Plain => Renderer::PlainOfRecord(ended),
            already @ (Renderer::PlainOfRecord(_)
            | Renderer::JsonOfRecord { .. }
            | Renderer::Events(_)
            | Renderer::Passed(_)
            | Renderer::Kept(_)) => already,
        }
    }
}

impl<Out> Renderer<'_, Out> {
    /// Whether this is a front end that answers: it can show a run's ask
    /// and take the answer, and writes it on the stdin of a worker that is
    /// then started with `--answers`: the run's own worker, for a run it
    /// started, and the reading worker, for one it came back to. The
    /// terminal UI alone does, for a run it started and for one it came
    /// back to. The plain log and `--json`, of a live run or of a record,
    /// and the reader of an MCP tool's run show no ask a person could
    /// answer, so a run that none but they read needs approval where it
    /// asks.
    fn answers(&self) -> bool {
        match self {
            Renderer::Tui(_) => true,
            Renderer::Plain
            | Renderer::PlainOfRecord(_)
            | Renderer::Json(_)
            | Renderer::JsonOfRecord { .. }
            | Renderer::Events(_)
            | Renderer::Passed(_)
            | Renderer::Kept(_) => false,
        }
    }
}

/// Dispatch on the parsed subcommand.
pub async fn run(cli: Cli, config: Config) -> Result<(), AppError> {
    let secrets_dir = resolve_secrets_dir(&cli, &config);
    let identity_path = match &cli.command {
        // A check decrypts no secret, and neither does a read of a
        // machine's records, so each looks for no identity.
        Cmd::Check { .. } | Cmd::Runs { .. } => None,
        _ => resolve_identity_path(cli.identity.as_deref()),
    };
    let no_tui = cli.no_tui;
    let pick = |output: OutputArgs| Renderer::pick(output.json, no_tui, is_tty_stdout());
    let given_identity = cli.identity;
    match cli.command {
        Cmd::Check { machine_id, json } => cmd_check(config, machine_id, secrets_dir, json).await,
        Cmd::Preview {
            machine,
            root,
            select,
            output,
            lock,
        } => {
            let reached = Reached::read(OsKind::BUILT_FOR, &config, &machine, root)?;
            let renderer = pick(output);
            let id = machine.machine_id;
            if lock.write_lock {
                let written = WrittenTo::settle(&config, &reached, &id, lock.yes)?;
                let mode = Mode::WriteLock {
                    answers: renderer.answers(),
                };
                let ran = reached
                    .run(config, id, secrets_dir, identity_path, mode, renderer)
                    .await;
                return written.write(ran);
            }
            let mode = preview_of(select.select, renderer.answers());
            reached
                .run(config, id, secrets_dir, identity_path, mode, renderer)
                .await
        }
        Cmd::Apply {
            machine,
            root,
            approval,
            select,
            output,
        } => {
            // The machine first, so that a name `lusid.toml` does not hold
            // is refused as that, whatever else the command line holds,
            // but a root in a build that holds no way into one.
            let reached = Reached::read(OsKind::BUILT_FOR, &config, &machine, root)?;
            let renderer = pick(output);
            match approval.settle(renderer.answers(), select.select).await? {
                ApplyFlow::Start(approval) => {
                    let (id, mode) = (machine.machine_id, Mode::Apply { approval });
                    reached
                        .run(config, id, secrets_dir, identity_path, mode, renderer)
                        .await
                }
                // Each run of the flow reaches the machine anew, as a
                // `preview` and then an `apply --change-set` would.
                ApplyFlow::PreviewFirst { selection } => {
                    let run = async |mode: Mode, screen: &mut Screen| {
                        reached
                            .run(
                                config.clone(),
                                machine.machine_id.clone(),
                                secrets_dir.clone(),
                                identity_path.clone(),
                                mode,
                                Renderer::<tokio::io::Stdout>::Tui(Some(screen)),
                            )
                            .await
                    };
                    preview_then_apply(selection, run).await
                }
            }
        }
        Cmd::Runs {
            machine,
            run,
            json,
            from,
            cancel,
        } => {
            let way = machine.way_in(&config, Starts::ARead)?;
            if way == WayIn::Dev {
                // A read is handed no identity, and its dev VM mounts the
                // project all the same: the identity a run would read
                // must not lie there.
                let identity = resolve_identity_path(given_identity.as_deref());
                share_of_the_dev_vm(&config, &machine.machine_id, identity.as_deref())?;
            }
            let from = from.unwrap_or(0);
            if let (true, Some(run)) = (cancel, &run) {
                let id = machine.machine_id.clone();
                cancel_run(way, config.clone(), id, secrets_dir.clone(), run.clone()).await?;
                // On stderr, where the plain log of the run follows: under
                // `--json` stdout holds the record's lines and nothing else.
                let told = format!(
                    "told the run {run} to stop: it starts nothing more once what it has out \
                     has ended"
                );
                write_stderr_line(&told)?;
            }
            let picked = pick(OutputArgs { json });
            cmd_runs(
                way,
                config,
                machine.machine_id,
                secrets_dir,
                run,
                picked,
                from,
            )
            .await
        }
        Cmd::Ssh { machine } => {
            holds::refuses_command(OsKind::BUILT_FOR, "ssh")?;
            // A shell is no worker: the way is read as that of a read,
            // which every build that holds this command starts.
            let way = machine.way_in(&config, Starts::ARead)?;
            cmd_ssh(way, config, machine.machine_id, identity_path).await
        }
        Cmd::Machines { command } => match command {
            MachinesCmd::List { json } => cmd_machines_list(config, json).await,
        },
        Cmd::Secrets { command } => cmd_secrets(command, secrets_dir, identity_path).await,
        Cmd::Mcp { reading } => mcp::serve(config, secrets_dir, identity_path, reading)
            .await
            .map_err(AppError::Mcp),
    }
}

/// CLI flag wins over `<root>/secrets` default. No `lusid.toml` field for
/// this yet - add one only once a real project needs to override.
fn resolve_secrets_dir(cli: &Cli, config: &Config) -> PathBuf {
    cli.secrets_dir
        .clone()
        .unwrap_or_else(|| config.root().join("secrets"))
}

/// Pick the SSH private key used to decrypt project secrets.
///
/// Order: explicit `--identity` / `LUSID_IDENTITY` wins; otherwise we fall
/// back to `~/.ssh/id_ed25519` if it exists on disk. `None` means "no
/// identity supplied" - `Secrets::load` then returns an empty bundle, and
/// plans that reference `@resource/secret` fail at apply time with a clear
/// missing-secret error.
///
/// The auto-selection is logged so the operator sees which key was picked
/// when no flag was passed; without that, a CI runner with an unrelated
/// ed25519 key would silently fail later with "no alias for identity".
fn resolve_identity_path(explicit: Option<&Path>) -> Option<PathBuf> {
    let home = env::var_os("HOME").filter(|h| !h.is_empty());
    let resolved = resolve_identity_path_with_home(explicit, home.as_deref(), |p| {
        std::fs::metadata(p).is_ok()
    });
    if explicit.is_none()
        && let Some(path) = &resolved
    {
        tracing::info!(
            path = %path.display(),
            "auto-selected SSH identity for secrets decryption",
        );
    }
    resolved
}

/// Pure helper for [`resolve_identity_path`]: `home` and the existence probe
/// are injected so the resolution is testable without touching the
/// environment or filesystem.
fn resolve_identity_path_with_home(
    explicit: Option<&Path>,
    home: Option<&std::ffi::OsStr>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    let home = home?;
    let candidate = PathBuf::from(home).join(".ssh/id_ed25519");
    exists(&candidate).then_some(candidate)
}

/// How an `apply` gets its approval.
#[derive(Debug)]
enum ApplyFlow {
    /// Preview first, on the terminal UI, which shows the whole preview
    /// and asks once. A yes starts the apply, held to the change set that
    /// preview gave ([`preview_then_apply`]). `selection` is the part of
    /// the plan the preview covers, and so the apply.
    PreviewFirst { selection: Vec<SelectionName> },

    /// Start the worker's apply, which this approves.
    Start(Approval),
}

/// How an apply gets its approval: from the change set it was handed, or
/// from `--yes`, or under `--step` from the answers the terminal UI's
/// prompt gets before each epoch, or else from the one answer the terminal
/// UI gets to the preview it shows first.
///
/// A change set is the approval, whole, so an apply handed one needs no
/// terminal, and `yes` adds nothing to it: the command line refuses the
/// pair, and a caller that makes it approves no more than the change set
/// holds. Such an apply is answered where the terminal UI is there: its
/// prompt can show a change the preview could not know, and take the
/// answer. The plain log, `--json` and a pipe have no prompt, so a run
/// under one of them has nobody there to answer, unless a front end that
/// answers attaches to it.
///
/// A change set comes with the file it was read from, as the command
/// line named it, which is what the worker calls it in a refusal.
/// The change set of a preview the terminal UI showed never comes here:
/// [`preview_then_apply`] makes that approval itself.
///
/// `selection` is the part of the plan an apply with no change set
/// covers. A change set holds the selection of its own preview, so the
/// command line refuses `--select` beside one.
///
/// With neither a change set nor `yes`, an apply needs the terminal UI:
/// the plain log, `--json` and a pipe can show no ask, so the apply is
/// refused, under `step` too. On the terminal UI `step` keeps the prompt
/// before each epoch, and without it the apply previews first. The command
/// line refuses `step` beside `yes` and beside a change set, and a caller
/// that gives such a pair gets what the other of the two approves. A parse
/// and a preview never ask, so neither calls this.
fn approval(
    change_set: Option<(ChangeSet, PathBuf)>,
    yes: bool,
    step: bool,
    use_tui: bool,
    selection: Vec<SelectionName>,
) -> Result<ApplyFlow, AppError> {
    let approval = match (change_set, yes) {
        (Some((change_set, file)), _) => {
            debug_assert!(
                selection.is_empty(),
                "the command line refuses `--select` beside a change set"
            );
            Approval::ChangeSet {
                change_set,
                answers: use_tui,
                name: file.to_string_lossy().into_owned(),
            }
        }
        (None, true) => Approval::Yes {
            selection,
            answers: use_tui,
        },
        (None, false) if !use_tui => return Err(AppError::NoApproval),
        (None, false) if step => Approval::Asked { selection },
        (None, false) => return Ok(ApplyFlow::PreviewFirst { selection }),
    };
    Ok(ApplyFlow::Start(approval))
}

/// Where a `preview --write-lock` writes its lock, once it is let start.
struct WrittenTo {
    /// The project's directory.
    root: PathBuf,
    /// The lock's place in it, as the machine's entry names it.
    place: PathBuf,
}

impl WrittenTo {
    /// Let a preview of the machine `machine_id` that writes its lock
    /// start, or refuse it, before any way in is taken: an entry that
    /// names no lock has no file to write, and a way in to a real
    /// machine waits for a yes ([`lock::Start`]). From here the lock is
    /// expected on the worker's stream.
    fn settle(
        config: &Config,
        reached: &Reached,
        machine_id: &str,
        yes: bool,
    ) -> Result<Self, AppError> {
        let machine = || machine_id.to_owned();
        let entry = config.get_machine(machine_id)?;
        reach::refuses_a_user_s_lock(machine_id, entry.side)?;
        let named = entry.lock;
        let place = named.ok_or_else(|| AppError::NoLockNamed { machine: machine() })?;
        let free = matches!(reached, Reached::InRoot(_) | Reached::By(WayIn::Dev));
        match lock::Start::of(free, yes, lock::can_ask()) {
            lock::Start::Free | lock::Start::Yes => {}
            lock::Start::Ask => {
                if !lock::asked(machine_id, &place)? {
                    return Err(AppError::LockNotApproved);
                }
            }
            lock::Start::Refused => {
                return Err(AppError::NoYesToWriteLock { machine: machine() });
            }
        }
        lock::expect();
        Ok(Self {
            root: config.root().to_path_buf(),
            place,
        })
    }

    /// Write the lock the worker sent, where `ran` says its run ended
    /// well, and say what was written. A run that did not writes none,
    /// and the file is as it was.
    fn write(self, ran: Result<(), AppError>) -> Result<(), AppError> {
        let sent = lock::taken();
        ran?;
        let sent = sent.ok_or(AppError::NoLockSent)?;
        for line in lock::write(&self.root, &self.place, &sent)? {
            write_stderr_line(&line)?;
        }
        Ok(())
    }
}

/// The mode of a `preview` of the part of the plan `selection` names.
/// `answers` is whether the renderer that shows the run answers
/// ([`Renderer::answers`]): a preview asks about no change, and may ask for
/// the password `sudo` wants, which only such a renderer can give.
fn preview_of(selection: Vec<SelectionName>, answers: bool) -> Mode {
    Mode::Preview { selection, answers }
}

/// `check`: read the plan of the machine `machine_id` names, or of every
/// machine of `config` with none named, and print whether each is sound.
/// Reaches no machine. A plain line is printed as its machine is checked,
/// and the JSON form once, at the end.
async fn cmd_check(
    config: Config,
    machine_id: Option<String>,
    secrets_dir: PathBuf,
    json: bool,
) -> Result<(), AppError> {
    let entries: Vec<(String, MachineConfig)> = match machine_id {
        Some(id) => {
            let entry = config.get_machine(&id)?;
            vec![(id, entry)]
        }
        None => config.machines.clone().into_iter().collect(),
    };
    if entries.is_empty() {
        return Err(AppError::NoMachineToCheck {
            config: config.path.clone(),
        });
    }

    let mut checked = Vec::with_capacity(entries.len());
    for (id, entry) in entries {
        let machine = check::check_machine(&config, id, entry, &secrets_dir).await?;
        if !json {
            write_stdout_line(&machine.line())?;
        }
        checked.push(machine);
    }
    if json {
        write_stdout_line(&check::report_json(&checked).map_err(AppError::CheckJson)?)?;
    }

    let mistaken: Vec<String> = checked
        .iter()
        .filter(|machine| machine.result.is_err())
        .map(|machine| machine.id.clone())
        .collect();
    if mistaken.is_empty() {
        Ok(())
    } else {
        Err(AppError::NotSound {
            machines: mistaken,
            checked: checked.len(),
        })
    }
}

/// Write `line` and a newline to stderr, as a line of `lusid`'s own that
/// is no line of its log.
fn write_stderr_line(line: &str) -> Result<(), AppError> {
    let mut stderr = std::io::stderr().lock();
    stderr
        .write_all(line.as_bytes())
        .and_then(|()| stderr.write_all(b"\n"))
        .and_then(|()| stderr.flush())
        .map_err(AppError::WriteStderr)
}

/// Write `line` and a newline to stdout, and flush it.
fn write_stdout_line(line: &str) -> Result<(), AppError> {
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(line.as_bytes())
        .and_then(|()| stdout.write_all(b"\n"))
        .and_then(|()| stdout.flush())
        .map_err(AppError::WriteStdout)
}

async fn cmd_machines_list(config: Config, json: bool) -> Result<(), AppError> {
    let machines = config.machines_list();
    let out = if json {
        // No field is a path and every key is text, so JSON holds each.
        serde_json::to_string(&machines).expect("the machines encode as JSON")
    } else {
        machines_table(&machines).to_string()
    };
    write_stdout_line(&out)
}

/// A table with no row yet, drawn as every table `lusid` prints is, whose
/// columns are headed `header`.
fn table_headed(header: &[&str]) -> Table {
    let mut table = Table::new();
    table
        .load_preset(comfy_table::presets::UTF8_FULL)
        .apply_modifier(comfy_table::modifiers::UTF8_ROUND_CORNERS)
        .set_content_arrangement(comfy_table::ContentArrangement::Dynamic)
        .set_header(header.to_vec());
    table
}

/// The machines as a table for a person to read, a row each.
fn machines_table(machines: &[ListedMachine]) -> Table {
    let mut table = table_headed(&["id", "plan", "hostname", "arch", "os", "remote"]);
    for machine in machines {
        let ListedMachine {
            id,
            plan,
            hostname,
            arch,
            os,
            remote,
        } = machine;
        let remote = match remote {
            Some(ListedRemote { user, host, port }) => format!("{user}@{host}:{port}"),
            None => "-".to_owned(),
        };
        table.add_row(vec![
            id.clone(),
            plan.clone(),
            hostname.to_string(),
            arch.to_string(),
            os.to_string(),
            remote,
        ]);
    }
    table
}

async fn cmd_secrets(
    command: SecretsCommand,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
) -> Result<(), AppError> {
    let env = SecretsCliEnv {
        secrets_dir,
        identity_path,
    };
    lusid_secrets::cli::run(command, env).await?;
    Ok(())
}

/// `runs <machine>`, and `runs <machine> <run>`: start the worker of the
/// machine `machine_id` names in its reading mode, by `way`, and print the
/// listing of its runs, or follow the run `run` through its record, to its
/// end: from the line that carries the number `from`, which is 0 but under
/// `--json`.
///
/// `picked` is the renderer a live run would be given. The listing is
/// JSON where that is `--json`'s, and else the table, on a terminal too. A
/// run is shown by that renderer as one of a record
/// ([`Renderer::of_a_record`]): on a terminal the terminal UI, whose
/// screen answers an ask that stands and can cancel the run.
///
/// A listing succeeds or fails by the read. A run that is followed is
/// another thing: once the command has shown how that run ended, it exits
/// as the run ended ([`as_the_run_ended`]), whatever comes after, so that
/// coming back to a run says what staying with it would have. Where it
/// stops watching before that, it says which run it stopped following and
/// exits 6 ([`follow_or_leave`]). A refusal keeps its own code and words:
/// a run the machine keeps no record of is refused by its name.
async fn cmd_runs(
    way: WayIn,
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    run: Option<RunName>,
    picked: Renderer<'static, tokio::io::Stdout>,
    from: u64,
) -> Result<(), AppError> {
    match run {
        None => {
            let json = matches!(picked, Renderer::Json(_));
            let mut written = Vec::new();
            let renderer = Renderer::<tokio::io::Stdout>::Kept(&mut written);
            let mode = Mode::Runs(Read::List);
            cmd_run(way, config, machine_id, secrets_dir, None, mode, renderer).await?;
            let listing = runs_listing(&written)?;
            let out = if json {
                String::from_utf8_lossy(&written).trim_end().to_owned()
            } else {
                runs_table(&listing.runs).to_string()
            };
            write_stdout_line(&out)
        }
        Some(run) => {
            let mut ended = None;
            let cancel = {
                let (config, id) = (config.clone(), machine_id.clone());
                let (secrets_dir, run) = (secrets_dir.clone(), run.clone());
                move || -> Canceling {
                    let (config, id) = (config.clone(), id.clone());
                    leave::on_its_way(Box::pin(cancel_run(
                        way,
                        config,
                        id,
                        secrets_dir.clone(),
                        run.clone(),
                    )))
                }
            };
            let mut screen = Screen::of_a_record(Box::new(cancel));
            let renderer = picked.of_a_record(from, &mut ended, &mut screen);
            let mode = Mode::Runs(Read::Show {
                run: run.clone(),
                from,
                within: None,
                follow: true,
                answers: renderer.answers() && holds::a_follower_answers(OsKind::BUILT_FOR),
            });
            let id = machine_id.clone();
            let followed = cmd_run(way, config, id, secrets_dir, None, mode, renderer).await;
            // The terminal UI hands back no ending: its screen holds it.
            let shown = ended.or_else(|| screen.ending().cloned());
            as_the_run_ended(machine_id, run, shown, followed)
        }
    }
}

/// Tell the run `run` of the machine `machine_id` to stop: start that
/// machine's worker in its reading mode, by `way`, which writes a cancel
/// onto the run's road and returns. The one function that cancels a run:
/// the `--cancel` of `runs` calls it, and so does any other front end that
/// stops a run.
///
/// `Ok` is a cancel that was written to a run in flight. The run takes it
/// wherever it stands and cuts nothing in the middle: what it has out runs
/// to its end, nothing more is started, and the run ends as aborted. This
/// does not wait for that: a caller reads how the run ended from its
/// record, as [`cmd_runs`] does. A run that ends before it next looks ends
/// as it would have.
///
/// A run the machine keeps no record of is refused by its name
/// ([`AppError::NoRecord`]), and so is one that is over
/// ([`AppError::RunOver`]): nothing is changed. Who may cancel is who may
/// answer the run: the user it is as on its machine, and root.
pub(crate) async fn cancel_run(
    way: WayIn,
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    run: RunName,
) -> Result<(), AppError> {
    let mut written = Vec::new();
    let renderer = Renderer::<tokio::io::Stdout>::Kept(&mut written);
    let mode = cancel_of(&run);
    let id = machine_id.clone();
    let told = cmd_run(way, config, id, secrets_dir, None, mode, renderer).await;
    cancel_told(machine_id, run, told)
}

/// The mode of the worker that writes a cancel to the run `run`. With
/// [`cancel_told`] it is a cancel, for a caller that starts the worker by
/// a road of its own, as the MCP server does into a dev VM.
pub(crate) fn cancel_of(run: &RunName) -> Mode {
    Mode::Runs(Read::Cancel { run: run.clone() })
}

/// What a cancel of the run `run` of `machine_id` came to, where `told`
/// is how the worker that was to write it ended: as [`cancel_run`] says.
pub(crate) fn cancel_told(
    machine_id: String,
    run: RunName,
    told: Result<(), AppError>,
) -> Result<(), AppError> {
    match told {
        Err(error) if is_no_record(&error) => Err(AppError::NoRecord { machine_id, run }),
        Err(error) if is_run_over(&error) => Err(AppError::RunOver { machine_id, run }),
        told => told,
    }
}

/// What following the run `run` of `machine_id` comes to, where `shown`
/// is its final event's word, once the follow has shown it, and `followed`
/// is what the follow itself came to.
///
/// A run whose ending was shown is said to have ended so, whatever came
/// after: `Ok` for a run that succeeded, and else the error whose exit
/// code is the one that run's worker exited with
/// ([`RunEnding::exit_code`]). A front end that did not start the worker
/// has no exit of it to read, and the final event says the same.
///
/// With no ending shown, a follow that failed keeps its failure: a run
/// that `lusid` stopped following, or a refusal, of which a run the
/// machine keeps no record of is named. A record with no final event, read
/// to its end by a worker that followed the run, is a run that did not
/// end: the worker returns only once the run is over.
fn as_the_run_ended(
    machine_id: String,
    run: RunName,
    shown: Option<RunEnding>,
    followed: Result<(), AppError>,
) -> Result<(), AppError> {
    match (shown.map(|ending| ending.exit_code()), followed) {
        (Some(0), _) => Ok(()),
        (Some(code), _) => Err(AppError::RunDidNotSucceed {
            machine_id,
            run,
            code,
        }),
        (None, Err(error)) if is_no_record(&error) => Err(AppError::NoRecord { machine_id, run }),
        (None, Err(error)) => Err(error),
        (None, Ok(())) => Err(AppError::RunDidNotEnd { machine_id, run }),
    }
}

/// The code the worker exits with where it is asked to show a run it keeps
/// no record of (`lusid-apply/src/main.rs`).
const EXIT_NO_RECORD: i32 = 5;

/// Whether a read of one run's record failed because the machine keeps no
/// record of that run: the worker that read it exited with
/// [`EXIT_NO_RECORD`]. A command and an MCP tool each turn that into
/// [`AppError::NoRecord`], which names the run.
pub(crate) fn is_no_record(error: &AppError) -> bool {
    matches!(
        error,
        AppError::Tui(TuiError::Worker(WorkerFailure::Exited {
            code: EXIT_NO_RECORD
        }))
    )
}

/// The code the worker exits with where it is asked to cancel a run that
/// is over (`lusid-apply/src/main.rs`).
const EXIT_RUN_OVER: i32 = 7;

/// Whether a cancel failed because its run is over: the worker that was
/// to write it exited with [`EXIT_RUN_OVER`].
fn is_run_over(error: &AppError) -> bool {
    matches!(
        error,
        AppError::Tui(TuiError::Worker(WorkerFailure::Exited {
            code: EXIT_RUN_OVER
        }))
    )
}

/// The listing of a machine's runs that a worker wrote for `runs
/// <machine>`, read from `written`, all of its stdout.
pub(crate) fn runs_listing(written: &[u8]) -> Result<Runs, AppError> {
    serde_json::from_slice(written).map_err(AppError::RunsListing)
}

/// The runs as a table for a person to read, a row each: the run's name,
/// what it was, its plan file, the names of its selection, when it began
/// and how it ended.
fn runs_table(runs: &[ListedRun]) -> Table {
    let mut table = table_headed(&["run", "kind", "plan", "selection", "began", "ended"]);
    for run in runs {
        let (plan, selection) = match &run.started {
            Some(start) if !start.selection.is_empty() => {
                let names: Vec<String> = start.selection.iter().map(ToString::to_string).collect();
                (start.plan.clone(), names.join(" "))
            }
            Some(start) => (start.plan.clone(), "-".to_owned()),
            None => ("-".to_owned(), "-".to_owned()),
        };
        let began = match run.began {
            Some(began) => format!("{began:.3}"),
            None => "-".to_owned(),
        };
        table.add_row(vec![
            run.run.to_string(),
            run.run.kind().word().to_owned(),
            plan,
            selection,
            began,
            listed_ending(run),
        ]);
    }
    table
}

/// `preview <machine>` and `apply <machine>`, and the run of an MCP tool:
/// run the worker for the machine `machine_id` names by `way`, the way in
/// that [`way_in_to`] read from the machine's entry and the dev VM's flag.
pub(crate) async fn cmd_run<Out>(
    way: WayIn,
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
    mode: Mode,
    renderer: Renderer<'_, Out>,
) -> Result<(), AppError>
where
    Out: PassedTo,
{
    // Before any way in is taken: a locked machine whose lock file is not
    // there, or is no lock, is refused with no VM booted, no machine
    // reached and no worker started.
    let entry = config.get_machine(&machine_id)?;
    reach::held_lock(config.root(), entry.lock, &mode)?;
    // Before any other way in is taken too: an entry that says a side
    // has the local way alone.
    reach::refuses_a_side_by(&machine_id, entry.side, way)?;
    match way {
        WayIn::Local => {
            run_local(
                config,
                machine_id,
                secrets_dir,
                identity_path,
                mode,
                renderer,
            )
            .await
        }
        #[cfg(target_os = "linux")]
        WayIn::Dev => {
            run_dev(
                config,
                machine_id,
                secrets_dir,
                identity_path,
                mode,
                renderer,
            )
            .await
        }
        // The remote way and the way to a strict box are told apart
        // where the entry's `remote` is read.
        #[cfg(target_os = "linux")]
        WayIn::Remote | WayIn::Strict => {
            run_remote(
                config,
                machine_id,
                secrets_dir,
                identity_path,
                mode,
                renderer,
            )
            .await
        }
        // Only a build for Linux takes another way: `way_in_to` refused it.
        #[cfg(not(target_os = "linux"))]
        WayIn::Dev => Err(not_in_this_build(machine_id, OtherWay::DevVm)),
        #[cfg(not(target_os = "linux"))]
        WayIn::Remote | WayIn::Strict => Err(not_in_this_build(machine_id, OtherWay::Remote)),
    }
}

/// The refusal of `way` for the machine `machine_id` names, where a
/// build that holds the local mode alone is asked past [`holds::refuses`]
/// for a way it leaves out. Each road refuses the way where it picks it, so this stands
/// behind them all: a new road that refuses nothing still starts nothing.
#[cfg(not(target_os = "linux"))]
fn not_in_this_build(machine_id: String, way: OtherWay) -> AppError {
    let os = OsKind::BUILT_FOR;
    AppError::Config(ConfigError::NotInThisBuild {
        machine_id,
        way,
        os,
    })
}

/// The run of a machine that is this one: run the worker on this machine,
/// over the plan of the machine `machine_id` names, which the caller has
/// found to be this machine.
async fn run_local<Out>(
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
    mode: Mode,
    renderer: Renderer<'_, Out>,
) -> Result<(), AppError>
where
    Out: PassedTo,
{
    let MachineConfig {
        plan,
        machine,
        set,
        side,
        lock,
        list,
        params,
    } = config.get_machine(&machine_id)?;
    let job = Job {
        root: config.root(),
        plan,
        // The worker reads the project where it stands, and is told its
        // secrets directory as it is.
        beside: Vec::new(),
        secrets_place: None,
        log: &config.log,
        system: check::declared_system(&machine),
        set,
        lock: reach::held_lock(config.root(), lock, &mode)?,
        list,
        params: params.as_ref(),
        mode,
    };
    let label = job.label(&machine_id, false);
    let reads = job.mode.reads_the_records();
    let follows = job.mode.follows().cloned();
    let watched = Watched::of(&machine_id);
    let way = LocalWay {
        job,
        side,
        secrets_dir: &secrets_dir,
        identity_path: identity_path.as_deref(),
        watched: watched.clone(),
        watching: None,
        unpacked: None,
    };
    if reads {
        return read_by(way, &label, renderer, follows, &watched).await;
    }
    left_or(run_worker(way, &label, renderer, None).await, &watched)
}

/// Run a worker in its reading mode by `way`, to its end. A read of the
/// records is no run, and none is left in flight. One that follows the run
/// `follows` is a front end attached to that run, which may leave it
/// ([`follow_or_leave`]). A listing follows no run, and ends as any
/// command does.
async fn read_by<W, Out>(
    way: W,
    label: &str,
    renderer: Renderer<'_, Out>,
    follows: Option<RunName>,
    watched: &Watched,
) -> Result<(), AppError>
where
    W: Way,
    Out: PassedTo,
{
    let followed = follows.map(|run| {
        // The run was named to `lusid`, which names it as it leaves.
        watched.said_its_name(run);
        watched
    });
    run_worker(way, label, renderer, followed).await
}

/// Follow a run to its end, or leave it: the one way a front end that
/// follows a run through its record stops watching it. `following` shows
/// the run as a worker in its reading mode reads it, which has started,
/// `followed` is what this process knows of that worker, and `giving_back`
/// gives back what the worker's way took.
///
/// From here on `lusid` takes the signals that end it, and one that comes
/// is a follower that leaves, as each ending [`left_following`] names is.
/// Until its worker is started `lusid` follows nothing, and a signal ends
/// it as the system does. By the local way the worker that read the run is
/// ended as `lusid` leaves, and waited on, so that none is there once
/// `lusid` has exited: it holds nothing of the run, and would else end a
/// moment after, by its own watch on its stdout. A worker over SSH is not
/// reached, and ends so, once the server has closed its session.
///
/// What this returns for a follow that showed how its run ended is not
/// what the command exits with: its caller reads the ending first.
pub(crate) async fn follow_or_leave<Following, GivingBack>(
    following: Following,
    giving_back: GivingBack,
    followed: &Watched,
) -> Result<(), AppError>
where
    Following: Future<Output = Result<(), AppError>>,
    GivingBack: Future<Output = ()>,
{
    let signal = leave::a_signal_that_ends_lusid();
    tokio::pin!(signal);
    // unbiased: a follow that ends as a signal comes is left either way.
    let (ended, signaled) = tokio::select! {
        ended = following => (left_following(ended, followed), false),
        name = &mut signal => {
            let why = format!("lusid was ended by {name}");
            (Err(AppError::LeftRun(followed.stopped_following(why))), true)
        }
    };
    let tidied = async {
        if let Some(reader) = followed.worker_here() {
            // The task that waits on the worker tells `followed` of its
            // end once it has reaped it. So a worker not seen to end is a
            // child of this process still, but for the instant between
            // the two, in which the ending goes to a number the system
            // has just freed. The worker holds nothing of the run, so it
            // is ended at once, in a way no process holds off.
            if let Err(error) = end_at_once(reader) {
                tracing::warn!(%error, reader, "the worker that read the run could not be ended: lusid waits for it to end");
            }
            followed.its_worker_seen_to_end().await;
        }
        giving_back.await;
    };
    if signaled {
        // The wait on the first signal is over, and `lusid` still holds
        // the signals: a second one ends the wait below.
        signal.set(leave::a_signal_that_ends_lusid());
    }
    // unbiased: the reading worker is waited on and the way gives back,
    // whatever came of the follow, and only a signal ends that wait, as on
    // a session that does not close.
    tokio::select! {
        () = tidied => {}
        _ = &mut signal => {}
    }
    ended
}

/// What a follow came to, where `ended` is what reading the run through
/// its record came to. A follower holds nothing of the run, so whatever
/// stops the watching, with the record still there to read, is a follower
/// that leaves, which `lusid` names with why: the program that read its
/// `--json` or its plain log went away, the session to the run's machine
/// was lost, or the worker that read the record ended with no word of its
/// own, as one a signal ended. Coming back reads the run's end after each.
///
/// A refusal is none of them, and keeps its code and its words, since
/// coming back gets the same refusal: a stream `lusid` refuses, a run the
/// machine keeps no record of, a point past a run's end. The rule turns on
/// what stopped the watching, never on whether the worker was seen to end
/// by then, which is where it parts from [`left_or`].
fn left_following(ended: Result<(), AppError>, followed: &Watched) -> Result<(), AppError> {
    let why = match &ended {
        Err(AppError::Tui(TuiError::Left)) => "the terminal UI was left".to_owned(),
        Err(AppError::Tui(gone @ (TuiError::PassStdout(_) | TuiError::PassStderr(_)))) => {
            gone.to_string()
        }
        Err(AppError::Tui(TuiError::Worker(WorkerFailure::NoStatus))) => {
            "the session to its machine closed with no word of how the worker that read it ended"
                .to_owned()
        }
        Err(AppError::Tui(TuiError::Worker(WorkerFailure::Signaled { signal }))) => {
            format!("the worker that read it was ended by signal {signal}")
        }
        Err(AppError::Tui(TuiError::Worker(WorkerFailure::SignaledUnknown { name }))) => {
            format!("the worker that read it was ended by a signal its server names {name:?}")
        }
        // On Windows a Ctrl-C at the console ends the reading worker with
        // `lusid`, and either end may be seen first.
        Err(AppError::Tui(TuiError::Worker(WorkerFailure::EndedFromItsConsole))) => {
            "the worker that read it was ended from its console, as by a Ctrl-C".to_owned()
        }
        _ => return ended,
    };
    Err(AppError::LeftRun(followed.stopped_following(why)))
}

/// What a run came to, where `ended` is what watching it came to. The run
/// is the worker's, by every way in, and goes on when `lusid` stops
/// watching. So whatever ended the watching while the run was in flight is
/// a run `lusid` left, which it names with why: a terminal UI that was
/// left, a stream or a log line that could not be passed on, a stream that
/// was refused, a session that closed with no word of the worker's end.
/// An ending after the worker was seen to end is the run's own, and so is
/// a start that failed before any worker of the run was started. A start
/// that failed after it, as one whose reading worker could not be started,
/// leaves a run in flight.
fn left_or(ended: Result<(), AppError>, watched: &Watched) -> Result<(), AppError> {
    match ended {
        Err(AppError::Tui(TuiError::Left)) => {
            Err(AppError::LeftRun(watched.left("the terminal UI was left")))
        }
        // No word of the worker's end came with its session's close
        // (`seen_to_end`).
        Err(AppError::Tui(TuiError::Worker(WorkerFailure::NoStatus))) if watched.in_flight() => {
            Err(AppError::LeftRun(watched.lost()))
        }
        Err(error) if watched.in_flight() => Err(AppError::LeftRun(
            watched.left(format!("lusid stopped watching: {error}")),
        )),
        ended => ended,
    }
}

/// The `local` way in: the worker is a child of this process. It stages the
/// worker, written out of this binary into lusid's cache, and beside it the
/// change set of an apply held to one. The worker reads the plan and the
/// project's secrets where they are, in the project's own directory. It
/// gives back the change set's file, which it removes. A read of the
/// records is handed neither the project nor its secrets.
///
/// The worker of a run is started to own it, with `--carry-on`: it makes
/// itself a session of its own, with no terminal, and the run goes to its
/// end whatever becomes of this process, which watches it for as long as
/// it lives ([`leave`]).
struct LocalWay<'a> {
    job: Job<'a>,

    /// The side the machine's entry says its runs are, which this way
    /// alone hands the worker of a run, as `--side`.
    side: Option<Side>,
    secrets_dir: &'a Path,
    identity_path: Option<&'a Path>,

    /// What this process knows of the run it watches: its name, once the
    /// stream has said it, and its worker's process.
    watched: Arc<Watched>,

    /// The run is watched from its worker's start until this way is
    /// dropped. `None` before the start, and for a read of the records.
    watching: Option<Watching>,

    /// The worker as it was unpacked, kept from the start until this way
    /// is dropped: on Windows it holds the worker's file and its
    /// directory where they were checked, for each worker this way
    /// starts from there and for the change set staged beside it.
    unpacked: Option<embedded::Unpacked>,
}

/// End the process `process`, a child of this one, with `SIGKILL`, which
/// no process holds off.
#[cfg(unix)]
fn end_at_once(process: u32) -> std::io::Result<()> {
    let process = process.try_into().map_err(|_| nix::errno::Errno::ESRCH)?;
    Ok(kill(Pid::from_raw(process), Signal::SIGKILL)?)
}

/// Windows's case: the process is ended through a handle opened by its
/// id, with the exit code 1, as Rust's own `Child::kill` ends one.
/// Windows keeps a process's id for as long as a handle to it is open,
/// and the task that waits on the worker holds one until it has seen
/// the end.
///
/// A worker that has ended already is no failure: a Ctrl-C at the
/// console ends the reading worker with `lusid`, often first. The
/// handle here was granted the right to end the process, so a refusal
/// with the system's error 5 after that is the one `TerminateProcess`
/// gives for a process that has ended (its page, "Remarks").
#[cfg(windows)]
fn end_at_once(process: u32) -> std::io::Result<()> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess},
    };

    // SAFETY: the call takes numbers alone, and what it returns is
    // checked before it is used.
    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, process) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `handle` is the open handle the call above returned.
    let ended = unsafe { TerminateProcess(handle, 1) };
    let refused = std::io::Error::last_os_error();
    // SAFETY: `handle` is open, and is closed here once.
    unsafe { CloseHandle(handle) };
    match ended {
        0 if refused.kind() != std::io::ErrorKind::PermissionDenied => Err(refused),
        _ => Ok(()),
    }
}

/// Write `bytes` as the file at `path`, which only this user can read.
#[cfg(unix)]
async fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .await?;
    file.write_all(bytes).await?;
    file.flush().await
}

/// Windows's case. A file there has no mode: it takes the access list
/// of the directory it is made in, and `path` lies in the worker's
/// directory in lusid's cache, which the unpacking held to this account
/// alone and the way holds open still (`embedded::Unpacked`). So the
/// file is made new, and refused where one stands at `path`, which
/// would keep the list it was made with.
#[cfg(windows)]
async fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    file.write_all(bytes).await?;
    file.flush().await
}

impl Way for LocalWay<'_> {
    async fn start(&mut self) -> Result<Worker, AppError> {
        let unpacked = embedded::resolve_or_extract_here().await?;
        let worker = unpacked.path.clone();
        self.unpacked = Some(unpacked);
        let reads = self.job.mode.reads_the_records();

        let mut secrets = Vec::new();
        if !reads {
            secrets.push("--secrets-dir".to_owned());
            secrets.push(self.secrets_dir.to_string_lossy().into_owned());
            if let Some(identity_path) = self.identity_path {
                secrets.push("--identity".to_owned());
                secrets.push(identity_path.to_string_lossy().into_owned());
            }
        }
        // Two runs at once share the cache, and one process may start a
        // second apply while it still watches its first, as `lusid mcp`
        // does. So the file is named for this start, and a run that gives
        // its own back takes none from the start after it.
        let change_set = match self.job.change_set_file()? {
            Some(bytes) => {
                let path = worker.with_file_name(format!("{}.{CHANGE_SET_FILE}", start_tag()));
                if let Err(source) = write_private(&path, &bytes).await {
                    // A write that failed part way leaves a file no run
                    // reads or removes. A file that stood there before
                    // the write is not this start's, and is left.
                    if source.kind() != std::io::ErrorKind::AlreadyExists {
                        remove_change_set(&path).await;
                    }
                    return Err(AppError::StageChangeSet { path, source });
                }
                let staged = path.to_string_lossy().into_owned();
                let _ = self.watched.staged_change_set.set(path);
                Some(staged)
            }
            None => None,
        };
        let started = self
            .start_staged(worker, secrets, change_set.as_deref(), reads)
            .await;
        // No worker began that would read the change set, so it goes now.
        if started.is_err()
            && let Some(path) = self.watched.staged_change_set.get()
        {
            remove_change_set(path).await;
        }
        started
    }

    /// Best-effort, and never shadows the run's result.
    ///
    /// Where the run was left in flight, the file goes only once the
    /// worker has read it ([`Watched::change_set_to_remove`]).
    async fn give_back(&mut self) {
        if let Some(path) = self.watched.change_set_to_remove() {
            remove_change_set(path).await;
        }
    }
}

impl LocalWay<'_> {
    /// Start `worker`, with what was staged for it: `secrets`, the
    /// arguments that say where they are, and `change_set`, where the
    /// change set's file was put. `reads` says that the worker reads the
    /// records and runs no plan.
    async fn start_staged(
        &mut self,
        worker: PathBuf,
        secrets: Vec<String>,
        change_set: Option<&str>,
        reads: bool,
    ) -> Result<Worker, AppError> {
        // The local way stages no directory for the run: its worker reads
        // the project where it stands.
        let command = self.job.command(
            &worker,
            &self.job.root.to_string_lossy(),
            secrets,
            change_set,
            None,
        )?;
        // The entry's side, and a test's door, for the worker of a run
        // alone: a read of the records keeps no set.
        let sets = env::var_os(reach::LOCAL_SETS);
        // A lock is read of the whole description: the worker that
        // writes one is told no side. An entry of the user's side was
        // refused its lock before this.
        let side = reach::side_told(&self.job.mode, self.side);
        let command = command.of_the_local_way(side, sets, reads);
        if reads {
            let worker = if self.job.mode.cancels() {
                start_reader_here(&command).await?
            } else {
                start_here(&command).await?
            };
            self.watched.started(worker.process);
            let worker = seen_to_end(worker, self.watched.clone());
            return Ok(ended_on_a_task_of_its_own(worker));
        }

        // Watched from before the worker starts. A signal that comes
        // before the worker's process is known finds no run in flight,
        // and ends `lusid` with no line. One that comes after it, before
        // the run has said its name, waits on the run to say it or end.
        self.watching = Some(leave::watch(self.watched.clone())?);
        let started = start_here(&command.carrying_on()).await?;
        let job = &self.job;
        followed_through_its_record(started, &self.watched, async |run| {
            start_reader_here(&job.following(worker, run)?).await
        })
        .await
    }
}

/// Remove the change set the local way staged at `path`, where it is
/// there. It cannot fail the run, so it logs what goes wrong.
async fn remove_change_set(path: &Path) {
    let removed = tokio::fs::remove_file(path).await;
    if let Err(err) = removed
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(
            ?err,
            path = %path.display(),
            "the change set staged for the worker could not be removed"
        );
    }
}

/// `worker`, with its end told to `watched` once it is seen.
///
/// A channel that closed with neither an exit status nor a signal says
/// nothing of the worker: the session was lost, and a run that carries on
/// goes on. So that end is not the worker's, and `lusid` then leaves a run
/// in flight.
fn seen_to_end(worker: Worker, watched: Arc<Watched>) -> Worker {
    Worker {
        ended: Box::pin(async move {
            let ended = worker.ended.await;
            if !matches!(ended, Ok(WorkerEnd::Channel(None))) {
                watched.seen_to_end();
            }
            ended
        }),
        ..worker
    }
}

/// `worker`, with its end waited on by a task of its own, so that it is
/// seen whatever becomes of whoever reads the worker's streams: a follower
/// that leaves ends its reading worker, and waits to see it end.
fn ended_on_a_task_of_its_own(worker: Worker) -> Worker {
    let ended = tokio::spawn(worker.ended);
    Worker {
        ended: Box::pin(async move { ended.await? }),
        ..worker
    }
}

/// `worker`, the worker of a run, which owns it, as `watched` watches it
/// from its start: the worker is started, its run's name is read off its
/// stream as it passes, and its end is told once it is seen.
fn watched_from_its_start(worker: Worker, watched: &Arc<Watched>) -> Worker {
    let mut worker = seen_to_end(worker, watched.clone());
    watched.started(worker.process);
    worker.stdout = Box::pin(NameTap::new(worker.stdout, watched.clone()));
    worker
}

/// `worker`, the worker of a run it owns, as `lusid` reads that run: through
/// the run's record, as any front end attached to it does. `follow` starts
/// a worker in its reading mode on the run's machine, which follows the
/// run it is handed from its start.
///
/// A worker that carries on writes its stream on its stdout as far as the
/// line that names the run, and every line after it to the run's record
/// alone, so that no line of a run in flight waits on `lusid` to read it.
/// `lusid` reads those lines here, and then all of the stream from the
/// reader's stdout. What it is handed back is one worker to render:
///
/// - **stdin** is the run's own worker's, where a front end that started
///   the run answers its asks. It is open from the worker's start, so the
///   run's first ask finds its starter there.
/// - **stdout** is the reading worker's: the record's lines from the first.
/// - **stderr** is the log of both ([`both_logs`]).
/// - **its end** is the run's own worker's ([`ended_with_its_reader`]).
///
/// A stream that names no run is one whose record could not be begun: no
/// record is there to follow, both of its lines are on the worker's own
/// stdout, and the worker is handed back as it is. A reading worker that cannot
/// be started fails the start, with the run in flight.
pub(crate) async fn followed_through_its_record<Follow>(
    worker: Worker,
    watched: &Arc<Watched>,
    follow: Follow,
) -> Result<Worker, AppError>
where
    Follow: AsyncFnOnce(&RunName) -> Result<Worker, AppError>,
{
    let Worker {
        stdin,
        stdout,
        stderr,
        ended,
        process,
    } = watched_from_its_start(worker, watched);
    let mut stdout = BufReader::new(stdout);
    let mut opening = Vec::new();
    for _ in 0..2 {
        // A read that fails here fails again for whoever renders the
        // stream, which says so.
        if stdout.read_until(b'\n', &mut opening).await.is_err() {
            break;
        }
    }
    let Some(run) = watched.named() else {
        return Ok(Worker {
            stdin,
            stdout: Box::pin(std::io::Cursor::new(opening).chain(stdout)),
            stderr,
            ended,
            process,
        });
    };
    let reader = follow(run).await?;
    Ok(Worker {
        stdin,
        stdout: reader.stdout,
        stderr: Box::pin(both_logs(stderr, reader.stderr)),
        ended: ended_with_its_reader(ended, reader.ended),
        process,
    })
}

/// How the worker of a run ended, for a `lusid` that reads the run through
/// `reader`, the end of the worker that follows its record.
///
/// The run's own worker says how the run ended, so its end is the one
/// returned. The reading worker ends once the run is over, and is waited on
/// then. A reading worker that fails while the run's worker has not ended is
/// returned as it failed, at once: `lusid` reads nothing more of the run,
/// which goes on, and says that it leaves it ([`left_or`]).
fn ended_with_its_reader(run: Ended, reader: Ended) -> Ended {
    Box::pin(async move {
        let (mut run, mut reader) = (run, reader);
        // biased: a run's worker that has ended says how the run ended,
        // whatever became of its reading worker.
        tokio::select! {
            biased;
            ended = &mut run => {
                let _ = reader.await;
                ended
            }
            followed = &mut reader => match followed {
                Ok(end) if WorkerFailure::from_end(end.clone()).is_ok() => run.await,
                failed => failed,
            },
        }
    })
}

/// How a worker ends, as [`Worker::ended`] holds it.
type Ended = Pin<Box<dyn Future<Output = Result<WorkerEnd, TuiError>> + Send>>;

/// The log of a run's worker and of the worker that follows the run, as
/// one stream: each line of either, whole, as it comes. It ends once both
/// have.
///
/// Nothing is kept past what a pipe holds: where whoever renders the log
/// does not read it, the copy waits, and the run's own worker drops what
/// its stderr does not take.
fn both_logs(
    run: Pin<Box<dyn AsyncRead + Send>>,
    reader: Pin<Box<dyn AsyncRead + Send>>,
) -> impl AsyncRead + Send {
    let (to, from) = tokio::io::duplex(64 * 1024);
    let to = Arc::new(tokio::sync::Mutex::new(to));
    for log in [run, reader] {
        let to = to.clone();
        tokio::spawn(async move {
            let mut log = BufReader::new(log);
            let mut line = Vec::new();
            loop {
                line.clear();
                match log.read_until(b'\n', &mut line).await {
                    Ok(0) => break,
                    Ok(_) => {
                        // Whoever rendered the log has gone.
                        if to.lock().await.write_all(&line).await.is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "a worker's log could not be read: the rest of it is not shown");
                        break;
                    }
                }
            }
        });
    }
    from
}

/// Hand a started worker's three streams to `renderer`, to the worker's
/// end. `wait` resolves with how the worker ended. Every path that starts a
/// worker renders through here.
async fn render<Stdin, Stdout, Stderr, Wait, Out>(
    subcommand: &str,
    renderer: Renderer<'_, Out>,
    stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
) -> Result<(), TuiError>
where
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Wait: Future<Output = Result<(), TuiError>>,
    Out: PassedTo,
{
    match renderer {
        Renderer::Tui(screen) => {
            let mut own = Screen::new();
            let screen = screen.unwrap_or(&mut own);
            tui(screen, subcommand, stdin, stdout, stderr, wait).await
        }
        Renderer::Plain => plain(subcommand, stdin, stdout, stderr, wait).await,
        Renderer::PlainOfRecord(ended) => {
            plain_of_record(subcommand, stdin, stdout, stderr, wait, ended).await
        }
        Renderer::Json(out) => {
            pass_through(stdin, stdout, stderr, wait, out, tokio::io::stderr()).await
        }
        Renderer::JsonOfRecord { out, reader, ended } => {
            let err = tokio::io::stderr();
            pass_record_through(stdin, stdout, stderr, wait, out, err, reader, ended).await
        }
        Renderer::Events(events) => {
            collect(stdin, stdout, stderr, wait, events, tokio::io::stderr()).await
        }
        Renderer::Passed(to) => {
            let mut passed = PassedOn(to);
            collect(
                stdin,
                stdout,
                stderr,
                wait,
                &mut passed,
                tokio::io::stderr(),
            )
            .await
        }
        Renderer::Kept(kept) => keep(stdin, stdout, stderr, wait, kept, tokio::io::stderr()).await,
    }
}

/// Lusid's directory on the target of a run over SSH, root's. Holds the
/// worker, root's, the records of its runs under `runs`, which the worker
/// makes, and the [`REMOTE_STAGE`].
const REMOTE_ROOT: &str = "/var/lib/lusid";

/// The stage of a machine reached over SSH, root's, which holds a
/// directory for each SSH user that stages there, that user's alone: a
/// start writes only into its own user's, so it takes nothing from a start
/// of another user. A user's directory holds under `runs` one directory
/// for each run, named for the one start ([`RunStage`]), and for a user
/// other than root the worker before root installs it.
const REMOTE_STAGE: &str = "/var/lib/lusid/stage";

/// What a way stages for one run alone, each at its name in the directory
/// of that run: the project under `project`, each file at its place in it
/// ([`Job::staged`]), the re-encrypted secrets under `secrets`, the change
/// set of an apply held to one, and in a dev VM the VM's own key as
/// `identity`. No two runs share a file of these, so a start takes nothing
/// from a run in flight, and the run removes the whole directory at its
/// end.
struct RunStage {
    /// Whose part of the stage the directory is in: the session's user.
    user: String,

    /// The one name of the run's directory in that user's stage, which
    /// names the one start. The worker and what holds the directory for
    /// the start are each told these two, and never a path.
    name: String,

    /// The run's directory on the worker's machine.
    dir: String,
}

impl RunStage {
    /// The directory of the run that `start` names, staged by `user`, for
    /// the worker at `worker`: where the worker itself looks for it
    /// ([`lusid_apply::staged_for`]).
    fn of(worker: &str, user: &str, start: &str) -> Self {
        let dir = lusid_apply::staged_for(Path::new(worker), user, start);
        Self {
            user: user.to_owned(),
            name: start.to_owned(),
            dir: dir.to_string_lossy().into_owned(),
        }
    }

    fn project(&self) -> String {
        format!("{}/project", self.dir)
    }

    fn secrets(&self) -> String {
        format!("{}/secrets", self.dir)
    }

    fn change_set(&self) -> String {
        format!("{}/{CHANGE_SET_FILE}", self.dir)
    }

    fn identity(&self) -> String {
        format!("{}/identity", self.dir)
    }

    /// Have the directory made on the machine and held for this start, by
    /// the worker's file at `worker`, started as the session's own user
    /// ([`Session::hold`]), and return once it says the directory is made.
    /// A name that is taken is refused there, so what two runs stage never
    /// lies under one name.
    ///
    /// The lock that process holds is what says the directory is a
    /// start's: a run that begins on the machine removes each directory
    /// nobody holds. So nothing is staged before this returns.
    async fn hold<S: Session>(&self, session: &mut S, worker: &str) -> Result<HeldStage, AppError> {
        let args = ["--stage-of", &self.user, "--hold-staged", &self.name];
        let command = WorkerCommand::new(worker, args.map(str::to_owned).to_vec());
        let Worker {
            mut stdin,
            stdout,
            mut stderr,
            ended,
            process: _,
        } = session.hold(&command).await?;
        let mut said = String::new();
        let read = BufReader::new(stdout).read_line(&mut said).await;
        if read.is_ok() && said.trim_end() == lusid_apply::held_line(&self.name) {
            return Ok(HeldStage {
                dir: self.dir.clone(),
                stdin,
                stderr,
                ended,
            });
        }
        // The holder made no directory, and says why on its stderr as it
        // ends. One that has not ended reads the end of its stdin here.
        let _ = stdin.shutdown().await;
        let exit = match ended.await {
            Ok(WorkerEnd::Channel(exit)) => exit,
            Ok(WorkerEnd::ChannelSignal(_)) => None,
            Ok(WorkerEnd::Status(status)) => {
                status.code().and_then(|code| u32::try_from(code).ok())
            }
            Err(err) => {
                tracing::debug!(
                    ?err,
                    "how what holds a run's directory ended cannot be read"
                );
                None
            }
        };
        let mut why = String::new();
        let _ = stderr.read_to_string(&mut why).await;
        Err(AppError::MakeRunStage {
            dir: self.dir.clone(),
            exit,
            stderr: why.trim_end().to_owned(),
        })
    }
}

/// A run's directory, held for this start by a process of the way's
/// session on the run's machine ([`RunStage::hold`]). The process lets the
/// directory go when its stdin ends: when this start says so
/// ([`let_go`](Self::let_go)), or when the session closes, however it
/// closes. It then removes the directory, unless the run's worker has taken
/// it. So a way keeps this for as long as its session is open, and takes
/// no step for a start that is ended.
struct HeldStage {
    /// The run's directory on the worker's machine.
    dir: String,

    /// The holder's stdin, whose end tells it to let go.
    stdin: Pin<Box<dyn AsyncWrite + Send>>,

    /// The holder's log, which says why where it could not remove the
    /// directory.
    stderr: Pin<Box<dyn AsyncRead + Send>>,

    /// Resolves once the holder has ended.
    ended: Pin<Box<dyn Future<Output = Result<WorkerEnd, TuiError>> + Send>>,
}

impl HeldStage {
    /// Let the directory go at once, after a start that made it and then
    /// failed before its worker began: no worker is there to give it back,
    /// so what held it removes it, and this returns once that has ended.
    /// It does not wait on the session's close, which comes after it
    /// (`run_worker`), or never where `lusid` is ended first. It cannot
    /// fail the run, whose error is the start's, so
    /// it logs what goes wrong: the next run to begin on the machine then
    /// removes the directory.
    async fn let_go(mut self) {
        if let Err(err) = self.stdin.shutdown().await {
            tracing::warn!(
                ?err,
                dir = self.dir,
                "what holds a failed start's directory could not be told to let it go"
            );
        }
        let end = self.ended.await;
        if !matches!(end, Ok(WorkerEnd::Channel(Some(0)))) {
            let mut said = String::new();
            let _ = self.stderr.read_to_string(&mut said).await;
            tracing::warn!(
                ?end,
                said = said.trim_end(),
                dir = self.dir,
                "what a failed start staged for its run may not have been removed"
            );
        }
    }
}

/// The project's secrets as one run forwards them: a future that
/// re-encrypts them for the run's machine. The way awaits it where it
/// stages them, so a run that fails before that step has decrypted nothing.
pub(crate) type Forwarding<'a, Secrets> =
    Pin<Box<dyn Future<Output = Result<Secrets, AppError>> + Send + 'a>>;

/// The secrets a run forwards, of what re-encrypting them for its machine
/// came to. A project with no `lusid-secrets.toml`, and a machine its
/// `[machines]` does not list, both forward none: operators can set
/// `--identity` globally and only configure machines that need secrets.
/// Plans that reference `@resource/secret` will fail at apply time with a
/// clear missing-secret error.
///
/// An unknown machine is warn-logged - a typo'd machine id would otherwise
/// silently produce a run with no secrets and an opaque plan failure later.
fn secrets_to_forward(
    reencrypted: Result<Vec<ReencryptedSecret>, ReencryptForTargetError>,
) -> Result<Vec<ReencryptedSecret>, AppError> {
    match reencrypted {
        Ok(secrets) => Ok(secrets),
        Err(ReencryptForTargetError::Recipients(RecipientsError::Missing { .. })) => Ok(Vec::new()),
        Err(ReencryptForTargetError::UnknownMachine { machine_id }) => {
            tracing::warn!(
                machine_id,
                "machine not in [machines] in lusid-secrets.toml; \
                 proceeding without secrets (check the machine id for typos)"
            );
            Ok(Vec::new())
        }
        Err(other) => Err(other.into()),
    }
}

/// The run of a machine reached over SSH: connect to the target, then run
/// the worker there by the [`RemoteWay`], or for an entry whose `remote`
/// says the box is strict, by the [`StrictWay`](strict::StrictWay). The
/// secrets are re-encrypted for the target's existing
/// `/etc/ssh/ssh_host_ed25519_key`, when `--identity` is supplied.
#[cfg(target_os = "linux")]
async fn run_remote<Out>(
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
    mode: Mode,
    renderer: Renderer<'_, Out>,
) -> Result<(), AppError>
where
    Out: PassedTo,
{
    let entry = config.get_machine(&machine_id)?;
    let secrets_place = stage::secrets_place(config.root(), &secrets_dir, &mode)?;
    let beside = stage::read_beside(config.root(), &entry, &secrets_dir, &mode).await?;
    let MachineConfig {
        plan,
        machine,
        set,
        side: _,
        lock,
        list,
        params,
    } = entry;
    let remote = machine
        .remote
        .as_ref()
        .ok_or_else(|| AppError::NoRemoteConfig {
            machine_id: machine_id.clone(),
        })?;
    validate_ssh_user(remote.user())?;
    // A strict box holds its own worker, and is sent none.
    let worker = match remote.strict {
        true => None,
        false => Some(embedded::embedded_lusid_apply(
            machine.os.kind(),
            machine.arch,
        )?),
    };

    let job = Job {
        root: config.root(),
        plan,
        beside,
        secrets_place,
        log: &config.log,
        system: check::declared_system(&machine),
        set,
        lock: reach::held_lock(config.root(), lock, &mode)?,
        list,
        params: params.as_ref(),
        mode,
    };
    let secrets: Forwarding<'_, Vec<ReencryptedSecret>> = Box::pin(async {
        match identity_path.as_deref() {
            Some(host_identity_path) => secrets_to_forward(
                reencrypt_for_declared_machine(host_identity_path, &secrets_dir, &machine_id).await,
            ),
            None => Ok(Vec::new()),
        }
    });
    match strict::Forced::asked_for()? {
        Some(session) => {
            run_over_ssh(session, job, &machine_id, remote, worker, secrets, renderer).await
        }
        None => {
            let session = connect_remote(remote).await?;
            run_over_ssh(session, job, &machine_id, remote, worker, secrets, renderer).await
        }
    }
}

/// Run `job` for the machine `machine_id` names over `session`, which
/// reaches the machine of `remote`: by the [`RemoteWay`], which puts
/// `worker` there, and where `worker` is `None`, by the way to a strict
/// box, which holds its own.
async fn run_over_ssh<S, Out>(
    session: S,
    job: Job<'_>,
    machine_id: &str,
    remote: &Remote,
    worker: Option<&'static [u8]>,
    secrets: Forwarding<'_, Vec<ReencryptedSecret>>,
    renderer: Renderer<'_, Out>,
) -> Result<(), AppError>
where
    S: Session,
    Out: PassedTo,
{
    let label = job.label(machine_id, false);
    let reads = job.mode.reads_the_records();
    let follows = job.mode.follows().cloned();
    let watched = Watched::of(machine_id);
    let Some(worker) = worker else {
        let way = strict::StrictWay {
            session,
            job,
            machine_id,
            secrets,
            watched: watched.clone(),
        };
        return watched_over_a_session(way, &label, renderer, reads, follows, &watched).await;
    };
    let way = RemoteWay {
        session,
        job,
        remote,
        worker,
        secrets,
        tag: start_tag(),
        held: None,
        watched: watched.clone(),
    };
    watched_over_a_session(way, &label, renderer, reads, follows, &watched).await
}

/// Run a worker by `way`, the dev or the remote way, whose worker owns its
/// run as the local way's does: the run goes on when this process or its
/// session goes. So where `lusid` goes before the run has ended it says
/// which run it leaves ([`left_or`]), on a signal too. A read of the
/// records is no run, and none is left: `follows` is the run it follows,
/// where it follows one ([`read_by`]).
async fn watched_over_a_session<W, Out>(
    way: W,
    label: &str,
    renderer: Renderer<'_, Out>,
    reads: bool,
    follows: Option<RunName>,
    watched: &Arc<Watched>,
) -> Result<(), AppError>
where
    W: Way,
    Out: PassedTo,
{
    if reads {
        return read_by(way, label, renderer, follows, watched).await;
    }
    // A signal that comes before the worker is started finds no run in
    // flight, and ends `lusid` with no line.
    let _watching = leave::watch(watched.clone())?;
    left_or(run_worker(way, label, renderer, None).await, watched)
}

/// The `remote` way in: the worker runs on the target itself, over SSH. It
/// puts the worker in [`REMOTE_ROOT`], and stages in a directory of the
/// run's own under [`REMOTE_STAGE`] ([`RunStage`]) the secrets re-encrypted
/// for the target, the plan's directory and what the plan reads of the
/// project beside it, each at its place in a project directory there
/// ([`Job::staged`]), and the change set of an apply held to one.
///
/// The worker owns the run: it is started with `--carry-on`, and told
/// what was staged for it, which it removes at the run's end. So the way
/// clears nothing, before the run or after it, and a start takes nothing
/// from a run in flight on the target. It gives back the session, and with
/// it the hold on the run's directory ([`HeldStage`]).
///
/// For a read of the records it puts the worker and stages nothing else.
struct RemoteWay<'a, S> {
    session: S,

    job: Job<'a>,

    remote: &'a Remote,

    /// The worker built for the target's architecture. The embedded bytes
    /// are a `&'static [u8]` so `Cow::Borrowed` ships them to SFTP without
    /// a copy.
    worker: &'static [u8],

    secrets: Forwarding<'a, Vec<ReencryptedSecret>>,

    /// What names this one start: the files it puts beside the worker's
    /// path, and the directory it stages for the run ([`start_tag`]).
    tag: String,

    /// The run's directory, held for this start from its making to the
    /// session's close. `None` until the worker is started.
    held: Option<HeldStage>,

    /// What this process knows of the run it watches.
    watched: Arc<Watched>,
}

impl<S: Session> Way for RemoteWay<'_, S> {
    async fn start(&mut self) -> Result<Worker, AppError> {
        let login = self.remote.user();
        let reads_the_records = self.job.mode.reads_the_records();

        // 1. Make lusid's directory, and 2. put the worker in it, root's.
        let guest_apply_path =
            put_roots_worker(&mut self.session, self.worker, login, &self.tag).await?;
        let stage = RunStage::of(&guest_apply_path, login, &self.tag);
        let guest_project = stage.project();

        // A read of the records stages nothing of a run: its worker is
        // started as it is.
        if reads_the_records {
            let command =
                self.job
                    .command(&guest_apply_path, &guest_project, Vec::new(), None, None)?;
            return self.session.start(&started_as_root(command, login)).await;
        }

        // 3. Have the directory of this run's own made and held, as the
        //    SSH user, in that user's own stage. Every later step stages
        //    there.
        //    No step clears or writes over what another run staged: that
        //    run may be in flight, and reads it. A start that fails from
        //    here on lets its directory go, so that what held it removes
        //    it: no worker began that would.
        let held = stage.hold(&mut self.session, &guest_apply_path).await?;
        match self.stage_and_start(&stage, &guest_apply_path).await {
            Ok(worker) => {
                self.held = Some(held);
                Ok(worker)
            }
            Err(error) => {
                held.let_go().await;
                Err(error)
            }
        }
    }

    /// The session alone: what was staged for the run is the run's to
    /// give back, and its worker may still be reading it. The close ends
    /// what held the run's directory for this start, which removes the
    /// directory where no worker took it.
    async fn give_back(&mut self) {
        self.session.close().await;
        self.held = None;
    }
}

impl<S: Session> RemoteWay<'_, S> {
    /// Stage what the run reads in `stage`, its own directory, which is
    /// made, and start the worker at `guest_apply_path`.
    async fn stage_and_start(
        &mut self,
        stage: &RunStage,
        guest_apply_path: &str,
    ) -> Result<Worker, AppError> {
        let guest_secrets_dir = stage.secrets();
        let guest_project = stage.project();

        // 4. Re-encrypt the secrets for the target, and upload them.
        let secrets = (&mut self.secrets).await?;
        let forward_secrets = !secrets.is_empty();
        for secret in secrets {
            self.session
                .put(Volume::FileBytes {
                    local: Cow::Owned(secret.ciphertext),
                    permissions: Some(0o600),
                    remote: format!("{guest_secrets_dir}/{}.age", secret.stem),
                })
                .await?;
        }

        // 5. Upload the plan's directory, and what the plan reads of the
        //    project beside it, each to its place in the project.
        for volume in self.job.staged(&guest_project) {
            self.session.put(volume).await?;
        }

        // 6. Upload the change set of an apply held to one. The SSH user
        //    owns the file, as it owns the plan's directory: root reads
        //    both.
        let mut change_set = None;
        if let Some(bytes) = self.job.change_set_file()? {
            let staged = change_set.insert(stage.change_set());
            self.session
                .put(Volume::FileBytes {
                    local: Cow::Owned(bytes),
                    permissions: Some(0o600),
                    remote: staged.clone(),
                })
                .await?;
        }

        // 7. Build the worker's command. The worker owns the run, and is
        //    told what was staged for it, by the directory's name.
        let secrets = if forward_secrets {
            staged_secrets("/etc/ssh/ssh_host_ed25519_key", &guest_secrets_dir)
        } else {
            Vec::new()
        };
        let command = self
            .job
            .command(
                guest_apply_path,
                &guest_project,
                secrets,
                change_set.as_deref(),
                Some(stage),
            )?
            .carrying_on();

        // 8. Start the worker.
        let login = self.remote.user();
        let worker = self.session.start(&started_as_root(command, login)).await?;
        let (job, session) = (&self.job, &mut self.session);
        followed_through_its_record(worker, &self.watched, async |run| {
            let following = job.following(guest_apply_path, run)?;
            session.start(&started_as_root(following, login)).await
        })
        .await
    }
}

/// `ssh <machine>`: open an interactive shell on the machine `machine_id`
/// names, or in its dev VM, by `way`, the way in that [`way_in_to`] read.
/// A machine that is this one is refused: no shell is opened on it. So
/// is a strict box, whose sshd opens none.
async fn cmd_ssh(
    way: WayIn,
    config: Config,
    machine_id: String,
    identity_path: Option<PathBuf>,
) -> Result<(), AppError> {
    match way {
        WayIn::Local => Err(AppError::SshToThisMachine { machine_id }),
        #[cfg(target_os = "linux")]
        WayIn::Dev => ssh_dev(config, machine_id, identity_path).await,
        #[cfg(target_os = "linux")]
        WayIn::Remote => ssh_remote(config, machine_id).await,
        WayIn::Strict => Err(AppError::SshToAStrictBox { machine_id }),
        // Only a build for Linux opens a shell: `run` refused the command.
        #[cfg(not(target_os = "linux"))]
        WayIn::Dev => Err(not_in_this_build(machine_id, OtherWay::DevVm)),
        #[cfg(not(target_os = "linux"))]
        WayIn::Remote => Err(not_in_this_build(machine_id, OtherWay::Remote)),
    }
}

/// Open an interactive shell on the target over SSH.
#[cfg(target_os = "linux")]
async fn ssh_remote(config: Config, machine_id: String) -> Result<(), AppError> {
    let MachineConfig { machine, .. } = config.get_machine(&machine_id)?;
    let remote = machine
        .remote
        .as_ref()
        .ok_or_else(|| AppError::NoRemoteConfig {
            machine_id: machine_id.clone(),
        })?;
    validate_ssh_user(remote.user())?;

    let mut ssh = connect_remote(remote).await?;
    let _exit_code = ssh.terminal().await?;
    if let Err(err) = ssh.disconnect().await {
        tracing::debug!(?err, "ssh disconnect failed");
    }

    Ok(())
}

// -- helpers of the way over SSH --------------------------------------------

/// Connect to the remote SSH endpoint using the operator's private key.
#[cfg(target_os = "linux")]
async fn connect_remote(remote: &Remote) -> Result<Ssh, AppError> {
    let key_path = resolve_ssh_key_path(remote)?;
    // Classify a passphrase-protected key separately from generic load
    // failures. The hint about `ssh-keygen -p` is actionable only in that
    // specific case; surfacing it on file-not-found or garbage-bytes would
    // mislead the operator.
    let private_key = match load_private_key(&key_path).await {
        Ok(k) => k,
        Err(source) if source.is_encrypted() => {
            return Err(AppError::LoadOperatorKeyEncrypted { path: key_path });
        }
        Err(source) => {
            return Err(AppError::LoadOperatorKey {
                path: key_path,
                source,
            });
        }
    };
    let known_hosts_path = resolve_known_hosts_path()?;
    ensure_known_hosts_parent(&known_hosts_path)?;
    let host = remote.host.clone();
    let port = remote.port();
    let ssh = Ssh::connect(SshConnectOptions {
        private_key,
        addrs: (host.clone(), port),
        username: remote.user().to_owned(),
        timeout: Duration::from_secs(10),
        retry: SshConnectRetry::Transient,
        host_key_verification: HostKeyVerification::Tofu {
            host,
            port,
            known_hosts_path,
        },
    })
    .await?;
    Ok(ssh)
}

/// `~/.ssh/known_hosts` - OpenSSH's canonical location. No CLI override for
/// now; operators who need one can shadow `HOME` or symlink. Errors when
/// `HOME` is unset since we have nowhere sensible to default to.
fn resolve_known_hosts_path() -> Result<PathBuf, AppError> {
    let home = env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or(AppError::HomeUnset)?;
    Ok(PathBuf::from(home).join(".ssh/known_hosts"))
}

/// Ensure `~/.ssh/` exists at mode `0700` so russh's `learn_known_hosts_path`
/// (which would otherwise `create_dir_all` at umask-default `0755`) doesn't
/// leave the operator with a too-permissive directory on first run. Idempotent:
/// `DirBuilder::create` with `recursive(true)` no-ops on an existing path
/// without mutating its mode, so an operator who has intentionally set a
/// different mode (e.g. `0750` for a shared system) keeps it.
#[cfg(unix)]
fn ensure_known_hosts_parent(known_hosts_path: &Path) -> Result<(), AppError> {
    use std::os::unix::fs::DirBuilderExt;
    let Some(parent) = known_hosts_path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|source| AppError::EnsureSshDir {
            path: parent.to_path_buf(),
            source,
        })
}

/// Windows's case: refused, by name. A directory there has no mode to
/// keep other users from it.
#[cfg(windows)]
fn ensure_known_hosts_parent(_known_hosts_path: &Path) -> Result<(), AppError> {
    Err(NoWindowsCase {
        piece: "a directory only its user can read",
    }
    .into())
}

/// Resolve the operator's SSH private key path: `remote.ssh_key` (with `~`
/// expansion) or default to `${HOME}/.ssh/id_ed25519`. Errors when the path
/// would expand to a tilde-prefixed value (i.e. configured `~/...` but
/// `HOME` is unset or empty), or when no key is configured at all and HOME
/// is missing.
fn resolve_ssh_key_path(remote: &Remote) -> Result<PathBuf, AppError> {
    let home = env::var_os("HOME").filter(|h| !h.is_empty());
    let configured = remote.ssh_key.as_deref();
    let raw = match (configured, home.as_deref()) {
        (Some(path), home) => expand_tilde(path, home),
        (None, Some(home)) => PathBuf::from(home).join(".ssh/id_ed25519"),
        (None, None) => return Err(AppError::HomeUnset),
    };
    // A literal `~` survived `expand_tilde` - either HOME was unset (only
    // bare `~`/`~/...` can need HOME) or the form is `~user/...` which we
    // don't expand. Distinguish the two so the error tells the operator
    // what to fix; otherwise the tilde would flow through to
    // `load_private_key` as a relative path and fail with a confusing
    // not-found.
    if raw.to_string_lossy().starts_with('~') {
        return Err(if home.is_some() {
            AppError::UnsupportedTildePath { path: raw }
        } else {
            AppError::HomeUnset
        });
    }
    Ok(raw)
}

/// Manual tilde-expansion (no `shellexpand` in the workspace; not worth a
/// new dep). Treats both bare `~` and `~/...`. Pure - `home` is passed in
/// rather than read from the environment so the function is trivially
/// testable and parallel-safe. When `home` is `None`, returns the input
/// unchanged; the caller is responsible for surfacing a clear error.
fn expand_tilde(path: &Path, home: Option<&std::ffi::OsStr>) -> PathBuf {
    let Some(home) = home else {
        return path.to_path_buf();
    };
    let s = path.to_string_lossy();
    if s.as_ref() == "~" {
        PathBuf::from(home)
    } else if let Some(rest) = s.strip_prefix("~/") {
        PathBuf::from(home).join(rest)
    } else {
        path.to_path_buf()
    }
}

/// Validate `<ssh-user>` against shell-injection. First character must be
/// ASCII alphanumeric or underscore (NOT dash - `chown -x` would treat the
/// value as a flag); subsequent characters add dash; total length 1..=32.
///
/// More permissive than shadow-utils' `useradd` regex (we allow uppercase and
/// leading digits) but strictly a subset of shell-safe characters: no
/// metacharacters can survive validation, so the validated string is safe to
/// interpolate raw into a shell command. Callers still apply
/// `shell_words::quote` as belt-and-suspenders defense in depth.
fn validate_ssh_user(user: &str) -> Result<(), AppError> {
    let mut chars = user.chars();
    let first_ok = matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric() || c == '_');
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !first_ok || !rest_ok || user.len() > 32 {
        return Err(AppError::InvalidSshUser {
            user: user.to_owned(),
        });
    }
    Ok(())
}

/// Run the per-image `ready_check` snippet over SSH and block on its exit.
///
/// Bridges between "guest port 22 answers" (what `Vm::run` waits for) and
/// "guest is done with first-boot races". cloud-init's modules run after
/// sshd is already listening, and the Arch image's snippet also waits while
/// anything holds pacman's db lock, so a plan that starts with `pacman -Sy`
/// does not race it.
///
/// A non-zero exit is logged with the snippet's output, and the run goes
/// on. `cloud-init status --wait` exits 1 where cloud-init met an error,
/// and 2 where it only logged a warning (`cloudinit/cmd/status.py` of
/// cloud-init 25.1.4). Ending the run on 2 would end it on a warning, and
/// ending it on either would hide the more useful failure that the apply
/// then reports.
async fn wait_for_vm_ready<S: Session>(
    session: &mut S,
    ready_check: Option<&str>,
) -> Result<(), AppError> {
    let Some(snippet) = ready_check else {
        return Ok(());
    };
    tracing::info!(snippet, "running VM ready_check");
    let (exit, stdout, stderr) = session.run(snippet).await?;
    if exit != Some(0) {
        tracing::warn!(
            exit = ?exit,
            stdout,
            stderr,
            "VM ready_check exited non-zero; continuing"
        );
    }
    Ok(())
}

/// A word that names one start of a worker, which no other start holds:
/// this process's id, the time, and a count of this process's starts. A
/// start names with it the file it puts beside the worker's path and the
/// directory it stages for its run. Two starts on one machine then put two
/// of each, and neither writes over what the other put.
///
/// Two starts of one process never share a word. Two processes share one
/// only with one id, at one nanosecond, and then the second start's
/// directory is refused as it is made ([`RunStage::hold`]).
fn start_tag() -> String {
    static STARTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    // A clock set before 1970 still gives a time: how far before.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_else(|before| before.duration())
        .as_nanos();
    let count = STARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{now}-{count}", std::process::id())
}

/// Put `worker` at `path` on the machine of `session`, as the session's
/// user, and never by a write to `path` itself: the bytes go to a file
/// beside it, named with `tag`, which is then renamed over it. A worker
/// that runs from `path` keeps the file it was started from, so a start
/// takes nothing from a run in flight.
async fn put_worker_beside<S: Session>(
    session: &mut S,
    worker: &'static [u8],
    path: &str,
    tag: &str,
) -> Result<(), AppError> {
    let beside = format!("{path}.{tag}.new");
    session
        .put(Volume::FileBytes {
            local: Cow::Borrowed(worker),
            permissions: Some(0o755),
            remote: beside.clone(),
        })
        .await?;
    let rename = format!(
        "mv -f {} {}",
        shell_words::quote(&beside),
        shell_words::quote(path)
    );
    let (exit, _, stderr) = session.run(&rename).await?;
    if exit != Some(0) {
        return Err(AppError::InstallApplyBinary { exit, stderr });
    }
    Ok(())
}

/// Put `worker` where a worker that runs as root is started from, the
/// `lusid-apply` of [`REMOTE_ROOT`], over a session whose user is `login`,
/// and return that path. The steps of every way whose worker is root and
/// whose login may not be: the remote way, and the dev way for an entry
/// whose worker is root.
///
/// First lusid's directory and the stage are made root's, and the login's
/// own directory in the stage the login's alone
/// ([`bootstrap_remote_dirs`]), so that SFTP can write into that directory
/// and nowhere else. Then the worker is put, and never by a write to the
/// path a worker is started from: a run in flight runs from the file there.
/// Root puts it beside that path and renames it. For any other login it is
/// uploaded to the login's stage, then installed root-owned via `sudo -n`
/// beside the path in lusid's directory, which only root can change, and
/// renamed there: what root starts is what was installed.
async fn put_roots_worker<S: Session>(
    session: &mut S,
    worker: &'static [u8],
    login: &str,
    tag: &str,
) -> Result<String, AppError> {
    let path = format!("{REMOTE_ROOT}/lusid-apply");
    bootstrap_remote_dirs(session, login, login == ROOT).await?;
    if login == ROOT {
        put_worker_beside(session, worker, &path, tag).await?;
        return Ok(path);
    }
    let upload_path = format!("{REMOTE_STAGE}/{login}/lusid-apply.{tag}.upload");
    let beside = format!("{path}.{tag}.new");
    session
        .put(Volume::FileBytes {
            local: Cow::Borrowed(worker),
            permissions: Some(0o755),
            remote: upload_path.clone(),
        })
        .await?;
    let install_cmd = format!(
        "sudo -n install -m 0755 -o root -g root {upload} {beside} \
         && sudo -n mv -f {beside} {path} && rm -f {upload}",
        upload = shell_words::quote(&upload_path),
        beside = shell_words::quote(&beside),
        path = shell_words::quote(&path),
    );
    let (exit, _, stderr) = session.run(&install_cmd).await?;
    if exit != Some(0) {
        return Err(AppError::InstallApplyBinary { exit, stderr });
    }
    Ok(path)
}

/// `command` as a session whose user is `login` starts it for a worker
/// that runs as root: under `sudo -n` for any login but root.
fn started_as_root(command: WorkerCommand, login: &str) -> WorkerCommand {
    if login == ROOT {
        command
    } else {
        command.under_sudo()
    }
}

/// Make [`REMOTE_ROOT`] and [`REMOTE_STAGE`] root's with mode `0755`, and
/// the directory of `user` in the stage that user's with mode `0700`,
/// under `sudo -n` for a user other than root. Idempotent, and run on
/// every start, so whoever owns these directories and whatever their
/// modes, the worker starts in this layout: the SSH user can enter lusid's
/// directory, and of the worker, the records and the stage can change only
/// its own part of the stage.
///
/// No step gives a directory to the start's user that another user stages
/// into: the two that every user shares go to root by every start, and the
/// third is the start's user's own. So a start takes nothing from a start
/// of another user that is still staging.
///
/// The `chmod`s give five digits, which clears a setgid bit an earlier
/// owner left. It makes no `runs`: the worker makes the one of the records,
/// and refuses one that is not its user's alone, and what holds a run's
/// directory makes the one of the user's stage, as that user.
///
/// Note(cc): `chown` and `chmod` follow a link. Where an earlier lusid gave
/// the whole stage to one user, a link that user left at the directory of
/// another leads that one's first step to the link's target. That user had
/// `sudo` there already. Trigger to refuse a link there by name: a user who
/// stages on a machine and is not trusted with root there.
///
/// `user` is expected to be validated by `validate_ssh_user`, so it is one
/// name with no character the shell reads; we still apply
/// `shell_words::quote` as defense in depth so the shell command remains
/// safe if the validator is ever relaxed. The paths are constants with no
/// character the shell reads.
async fn bootstrap_remote_dirs<S: Session>(
    session: &mut S,
    user: &str,
    is_root: bool,
) -> Result<(), AppError> {
    let sudo = if is_root { "" } else { "sudo -n " };
    let (root, stage) = (REMOTE_ROOT, REMOTE_STAGE);
    let own = shell_words::quote(&format!("{stage}/{user}")).into_owned();
    let cmd = format!(
        "{sudo}mkdir -p {root} {stage} \
         && {sudo}chown root:root {root} {stage} && {sudo}chmod 00755 {root} {stage} \
         && {sudo}mkdir -p {own} \
         && {sudo}chown {user} {own} && {sudo}chmod 00700 {own}",
        user = shell_words::quote(user),
    );
    let (exit, stdout, stderr) = session.run(&cmd).await?;
    if exit != Some(0) {
        // No step of this command writes on its stdout. A box that opens
        // it with a worker's version started its own worker in the
        // command's place.
        if let Some(said) = strict::answered_by_a_worker(&stdout) {
            return Err(AppError::StrictBox { said });
        }
        return Err(AppError::BootstrapRemoteDir { exit, stderr });
    }
    Ok(())
}

/// How long a run or a shell in a dev VM waits for its SSH server. A new
/// VM's first boot runs cloud-init before SSH listens, which took under a
/// minute for a Debian 13 cloud image under KVM.
const DEV_VM_SSH_TIMEOUT: Duration = Duration::from_secs(180);

/// What a dev VM is handed of the project's secrets: the files
/// re-encrypted for the VM's own keypair alone, and that keypair's private
/// half in OpenSSH PEM form, which the worker in the guest opens them with.
struct VmSecrets {
    identity: String,
    secrets: Vec<ReencryptedSecret>,
}

/// The secrets a dev run forwards, and `None` where it forwards none.
///
/// The dev VM SHADOWS the production target `<machine>` names: it should
/// see exactly the [files]-scoped subset that `lusid apply <machine>`
/// would ship over SSH, just under the VM's ephemeral keypair. Same
/// scoping as remote, different cryptographic recipient (the VM's own
/// pubkey). The operator identity never leaves the host.
///
/// The VM keypair is the encryption recipient (host side) AND the guest's
/// decryption identity (guest side). Re-using it avoids a second keygen
/// and a separate cloud-init injection path.
async fn vm_secrets(
    identity_path: Option<&Path>,
    secrets_dir: &Path,
    machine_id: &str,
    vm_keys: &VmKeys,
) -> Result<Option<VmSecrets>, AppError> {
    // No --identity supplied: no secrets.
    let Some(identity_path) = identity_path else {
        return Ok(None);
    };
    let secrets = secrets_to_forward(
        reencrypt_for_target(identity_path, secrets_dir, machine_id, &vm_keys.public).await,
    )?;
    // Machine declared but on no [files] entry - nothing to ship.
    if secrets.is_empty() {
        return Ok(None);
    }
    Ok(Some(VmSecrets {
        identity: vm_keys.private.as_str().to_owned(),
        secrets,
    }))
}

/// A machine's dev VM that is up, with a session open into it: what a run
/// in the VM needs of it. [`boot_dev`] gives the VM lusid keeps on this
/// machine, and a test makes one over a stand-in for the session, with no
/// VM.
pub(crate) struct DevVm<S> {
    /// The session into the VM.
    pub session: S,

    /// The VM's login user.
    pub user: String,

    /// The image's snippet that waits out the guest's first boot.
    pub ready_check: Option<String>,

    /// The worker built for the VM's architecture.
    pub worker: &'static [u8],

    /// The VM's own keypair, which a run's secrets are re-encrypted for.
    /// It lives inside the VM's instance dir (see `lusid_vm`).
    pub keys: VmKeys,
}

/// A dev VM's own keypair, each half in OpenSSH form: the public one is
/// who a run's secrets are re-encrypted for, and the private one what the
/// worker in the guest opens them with. Text, so that what runs in a VM
/// names no type of `lusid-ssh`, which gives the pair.
pub(crate) struct VmKeys {
    pub public: String,
    pub private: Zeroizing<String>,
}

#[cfg(test)]
impl VmKeys {
    /// The keys of a stand-in's VM. No run in a stand-in's VM is handed
    /// an identity, so it forwards no secret and reads neither half.
    pub(crate) fn of_a_stand_in() -> Self {
        Self {
            public: String::new(),
            private: Zeroizing::new(String::new()),
        }
    }
}

#[cfg(target_os = "linux")]
impl VmKeys {
    /// Both halves of `keypair`, as OpenSSH writes them.
    pub fn of(keypair: &SshKeypair) -> Result<Self, SshKeypairError> {
        Ok(Self {
            public: keypair.public_openssh()?,
            private: Zeroizing::new(keypair.private_openssh()?),
        })
    }
}

impl<S: Session> DevVm<S> {
    /// Wait out the guest's first boot, as a run in the VM does before it
    /// stages anything ([`wait_for_vm_ready`]): for a caller that must
    /// know the VM is ready before it starts a run there.
    pub async fn ready(&mut self) -> Result<(), AppError> {
        wait_for_vm_ready(&mut self.session, self.ready_check.as_deref()).await
    }
}

/// Whether `identity` is a file a guest that mounts `project` reads: one
/// that lies in the project once every link on the way to either is
/// followed. A link in the project to a key outside it is no such file:
/// the guest is handed the link's text, and follows it in its own disk.
fn lies_in(project: &Path, identity: &Path) -> bool {
    let real = |path: &Path| {
        std::fs::canonicalize(path)
            .or_else(|_| std::path::absolute(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    real(identity).starts_with(real(project))
}

/// The directory the dev VM of the machine `machine_id` names mounts: the
/// project for an entry with no `remote`, and none for one with one
/// ([`dev_share`]). The one place a road into a dev VM reads it, before
/// the VM is made, started or reached.
///
/// The guest reads every file of a project it mounts. So where
/// `identity`, the key `lusid` would read to open the project's secrets,
/// lies in the project, the road is refused by name: the operator's
/// identity enters no guest. An entry with a `remote` mounts nothing, and
/// is not refused.
pub(crate) fn share_of_the_dev_vm<'a>(
    config: &'a Config,
    machine_id: &str,
    identity: Option<&Path>,
) -> Result<Option<&'a Path>, AppError> {
    let MachineConfig { machine, .. } = config.get_machine(machine_id)?;
    let share = dev_share(&machine, config.root());
    if let (Some(project), Some(identity)) = (share, identity)
        && lies_in(project, identity)
    {
        return Err(AppError::IdentityInTheShare {
            machine_id: machine_id.to_owned(),
            identity: identity.to_path_buf(),
            project: project.to_path_buf(),
        });
    }
    Ok(share)
}

/// The dev VM of the machine `machine_id` names, whose entry is
/// `machine`: made where there is none, started where it is stopped, and
/// given `share`, what [`share_of_the_dev_vm`] gave. The one place
/// `lusid` asks `lusid-vm` for a dev VM, so that every road names the VM
/// one way and makes it with one login.
///
/// - The VM is kept under [`dev_vm_id`], which holds the project: two
///   projects with one machine id each have a VM.
/// - Its login is the one the entry's worker gives ([`DevWorker::login`]).
/// - A VM an earlier `lusid` made is kept under the machine's id alone.
///   `lusid-vm` is told so (`VmOptions::formerly`), and moves that VM to
///   its new name where it mounts this project or nothing, or refuses it
///   by name where it runs.
/// - An entry that declares macOS is refused here too, behind the
///   refusal each road makes as it picks the dev VM, so that a new road
///   that makes none still asks for no VM of a Mac. So is an entry that
///   says a `side`, whose worker no dev VM tells one: an MCP
///   tool's run in the dev VM is refused here.
#[cfg(target_os = "linux")]
async fn dev_vm(
    config: &Config,
    machine_id: &str,
    machine: &Machine,
    share: Option<&Path>,
) -> Result<Vm, AppError> {
    reach::refuses_for_its_os(machine_id, machine, OtherWay::DevVm)?;
    let side = config.get_machine(machine_id)?.side;
    reach::refuses_a_side(machine_id, side, OtherWay::DevVm)?;
    let project = config.root();
    let mut ctx = Context::create(project).map_err(AppError::DevContext)?;
    let instance_id = dev_vm_id(machine_id, project);
    let options = asked_of_lusid_vm(&instance_id, project, machine_id, machine, share);
    Ok(Vm::run(&mut ctx, options).await?)
}

/// What [`dev_vm`] asks of `lusid-vm` for the dev VM of the machine
/// `machine_id` names in the project at `project`, a pure function:
/// `instance_id` is [`dev_vm_id`] of the two.
#[cfg(target_os = "linux")]
fn asked_of_lusid_vm<'a>(
    instance_id: &'a str,
    project: &'a Path,
    machine_id: &'a str,
    machine: &'a Machine,
    share: Option<&'a Path>,
) -> VmOptions<'a> {
    VmOptions {
        instance_id,
        machine,
        ports: vec![],
        login: dev_worker(machine).login(),
        share,
        formerly: Some(FormerId {
            id: machine_id,
            mounts: project,
        }),
    }
}

/// Boot the dev VM of the machine `machine_id` names, a local QEMU VM
/// matching the machine spec, where it is not running, and connect to it
/// over SSH as its login. A VM that does not exist yet is made first, with
/// the login the entry's worker gives ([`DevWorker::login`]), and one that
/// was made with another login is refused. The first step of
/// every road into a dev VM but the shell's ([`ssh_dev`]), which boots
/// the VM itself: a shell needs no worker, and this refuses a machine
/// whose architecture this `lusid` embeds none for.
///
/// The VM mounts what [`share_of_the_dev_vm`] gives, which refuses
/// `identity`, the key `lusid` would read, where it lies in the share.
#[cfg(target_os = "linux")]
pub(crate) async fn boot_dev(
    config: &Config,
    machine_id: &str,
    identity: Option<&Path>,
) -> Result<DevVm<Ssh>, AppError> {
    let share = share_of_the_dev_vm(config, machine_id, identity)?;
    let MachineConfig { machine, .. } = config.get_machine(machine_id)?;
    let worker = embedded::embedded_lusid_apply(machine.os.kind(), machine.arch)?;

    let vm = dev_vm(config, machine_id, &machine, share).await?;

    let keypair = vm.ssh_keypair().await?;

    let session = Ssh::connect(SshConnectOptions {
        private_key: keypair.private_key.clone(),
        addrs: (Ipv4Addr::LOCALHOST, vm.ssh_port),
        username: vm.user.clone(),
        timeout: DEV_VM_SSH_TIMEOUT,
        retry: SshConnectRetry::Booting,
        // The server on this port is held to no host key. `Vm::run` gave
        // the port: its QEMU holds it for as long as it runs, and one that
        // cannot take it fails the boot (`lusid-vm`'s README, "Another
        // user of the machine").
        host_key_verification: HostKeyVerification::Disabled,
    })
    .await?;

    Ok(DevVm {
        session,
        user: vm.user,
        ready_check: vm.ready_check,
        worker,
        keys: VmKeys::of(&keypair)?,
    })
}

/// The run of a machine's dev VM: boot the VM ([`boot_dev`]), then run the
/// worker there ([`run_in_dev_vm`]).
///
/// Bringing the VM up may take minutes, and a run there may be refused
/// for its plan or its secrets directory. So both are read once before
/// the boot, for those refusals alone
/// ([`stage::refused_before_the_reach`]). `run_in_dev_vm` reads them
/// again, as they stand once the VM is up, for where the worker reads the
/// project and what the way stages.
#[cfg(target_os = "linux")]
async fn run_dev<Out>(
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
    mode: Mode,
    renderer: Renderer<'_, Out>,
) -> Result<(), AppError>
where
    Out: PassedTo,
{
    share_of_the_dev_vm(&config, &machine_id, identity_path.as_deref())?;
    let entry = config.get_machine(&machine_id)?;
    stage::refused_before_the_reach(config.root(), &entry, &secrets_dir, &mode).await?;
    let vm = boot_dev(&config, &machine_id, identity_path.as_deref()).await?;
    run_in_dev_vm(
        vm,
        config,
        machine_id,
        secrets_dir,
        identity_path,
        mode,
        renderer,
    )
    .await
}

/// Run the worker in `vm`, the dev VM of the machine `machine_id` names,
/// which is up: by the [`DevWay`], over the VM's session. The plan is read
/// here first, as it stands now ([`stage::project_of_a_dev_run`]): for
/// what the way stages beside the plan file's directory where the entry
/// has a `remote`, and for what a run that reads the mount refuses where
/// it has none.
pub(crate) async fn run_in_dev_vm<S, Out>(
    vm: DevVm<S>,
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
    mode: Mode,
    renderer: Renderer<'_, Out>,
) -> Result<(), AppError>
where
    S: Session,
    Out: PassedTo,
{
    let root = config.root();
    let entry = config.get_machine(&machine_id)?;
    let secrets_place = stage::secrets_place(root, &secrets_dir, &mode)?;
    let (beside, mount) =
        match stage::project_of_a_dev_run(root, &entry, &secrets_dir, &mode).await? {
            stage::DevProject::Staged(beside) => (beside, None),
            stage::DevProject::Mounted(mount) => (Vec::new(), Some(mount)),
        };
    let MachineConfig {
        plan,
        machine,
        set,
        side: _,
        lock,
        list,
        params,
    } = entry;
    let DevVm {
        session,
        user,
        ready_check,
        worker,
        keys,
    } = vm;

    let job = Job {
        root,
        plan,
        beside,
        secrets_place,
        log: &config.log,
        system: check::declared_system(&machine),
        set,
        lock: reach::held_lock(config.root(), lock, &mode)?,
        list,
        params: params.as_ref(),
        mode,
    };
    let label = job.label(&machine_id, true);
    let reads = job.mode.reads_the_records();
    let follows = job.mode.follows().cloned();
    let watched = Watched::in_the_dev_vm_of(&machine_id);
    let way = DevWay {
        session,
        job,
        worker_is: dev_worker(&machine),
        mount,
        user: &user,
        ready_check: ready_check.as_deref(),
        worker,
        secrets: Box::pin(vm_secrets(
            identity_path.as_deref(),
            &secrets_dir,
            &machine_id,
            &keys,
        )),
        tag: start_tag(),
        held: None,
        watched: watched.clone(),
    };
    watched_over_a_session(way, &label, renderer, reads, follows, &watched).await
}

/// The `dev` way in, from the point where the machine's VM is up: the
/// worker runs in the VM, over SSH, as who the machine's entry gives
/// ([`dev_worker`]). The session is the VM's login's.
///
/// Where the worker is root, the way takes the remote way's steps for a
/// login that is not root ([`put_roots_worker`]): the worker goes in
/// [`REMOTE_ROOT`] and is started under `sudo -n`, and the stage is
/// [`REMOTE_STAGE`]. So such a run stages and keeps its record where a run
/// over SSH does. Else the worker is the VM's login: it goes in that
/// login's home, the one the entry declares or `/home/<login>` of the
/// image's own, and is started with no `sudo`.
///
/// It stages in a directory of the run's own in the stage beside the
/// worker ([`RunStage`]) the change set of an apply held to one and, where
/// the project has secrets for the machine, the VM's own key and the
/// secrets re-encrypted for it. Where the worker reads the project is by
/// the machine's entry:
///
/// - An entry with a `remote`: in that directory, as over SSH. The way
///   stages there the plan's directory and what the plan reads of the
///   project beside it, each at its place in a project directory
///   ([`Job::staged`]), and the worker's `--root` is that directory.
/// - An entry with no `remote`: where the VM mounts it, read-only, at the
///   path the project has on this machine ([`mount`](Self::mount)). The
///   way stages nothing of the project, and the worker's `--root` is the
///   mount, so a `linked` item's link leads into the mount and holds once
///   the run has ended, as it holds on the machine itself.
///
/// The worker owns the run, as the remote way's does: it is started with
/// `--carry-on` and told the run's directory, by `--stage-of` and
/// `--staged`, which it removes at the run's end. It is told so for a run
/// that reads the mount too, and removes that directory alone: nothing of
/// the mount lies in it. So a run was staged a copy of the project exactly
/// where its `--root` lies in the directory it was told. The way gives
/// back the session, and with it the hold on the run's directory
/// ([`HeldStage`]). For a read of the records it puts the worker and
/// stages nothing else.
struct DevWay<'a, S> {
    session: S,

    job: Job<'a>,

    /// Who the worker is, as the machine's entry gives it ([`dev_worker`]).
    worker_is: DevWorker<'a>,

    /// The project where the VM mounts it, for an entry with no `remote`:
    /// the path it has on this machine (`dev_share`), which is where the
    /// worker reads it. `None` for an entry with a `remote`, whose worker
    /// reads the copy this way stages.
    mount: Option<&'a Path>,

    /// The VM's login user, whom the session is open as.
    user: &'a str,

    /// The image's snippet that waits out the guest's first boot.
    ready_check: Option<&'a str>,

    /// The worker built for the VM's architecture.
    worker: &'static [u8],

    secrets: Forwarding<'a, Option<VmSecrets>>,

    /// What names this one start: the file it puts beside the worker's
    /// path, and the directory it stages for the run ([`start_tag`]).
    tag: String,

    /// The run's directory, held for this start from its making to the
    /// session's close. `None` until the worker is started.
    held: Option<HeldStage>,

    /// What this process knows of the run it watches.
    watched: Arc<Watched>,
}

impl<S: Session> Way for DevWay<'_, S> {
    async fn start(&mut self) -> Result<Worker, AppError> {
        wait_for_vm_ready(&mut self.session, self.ready_check).await?;

        // The worker first, and never by a write to the path a worker is
        // started from: a run in flight in the VM runs from the file there.
        let guest_apply_path = match self.logins_home() {
            // The steps the remote way takes for a login that is not root.
            None => put_roots_worker(&mut self.session, self.worker, self.user, &self.tag).await?,
            Some(home) => {
                let path = home.join("lusid-apply").display().to_string();
                put_worker_beside(&mut self.session, self.worker, &path, &self.tag).await?;
                path
            }
        };
        let stage = RunStage::of(&guest_apply_path, self.user, &self.tag);

        // A read of the records stages nothing of a run, and is told no
        // project. Its worker is started as the run's was, so it reads the
        // state directory the run wrote.
        if self.job.mode.reads_the_records() {
            let command = self
                .job
                .command(&guest_apply_path, "", Vec::new(), None, None)?;
            let command = self.started(command);
            return self.session.start(&command).await;
        }

        // The directory of this run's own, made and held, which every
        // later step stages into: a run in flight in the VM reads what was
        // staged for it. A start that fails from here on lets it go, so
        // that what held it removes it.
        let held = stage.hold(&mut self.session, &guest_apply_path).await?;
        match self.stage_and_start(&stage, &guest_apply_path).await {
            Ok(worker) => {
                self.held = Some(held);
                Ok(worker)
            }
            Err(error) => {
                held.let_go().await;
                Err(error)
            }
        }
    }

    /// The session alone, whether the run failed or not, so a failed run
    /// leaves no session open. What was staged for the run is the run's to
    /// give back. The close ends what held the run's directory for this
    /// start, which removes the directory where no worker took it.
    async fn give_back(&mut self) {
        self.session.close().await;
        self.held = None;
    }
}

impl<S: Session> DevWay<'_, S> {
    /// `command` as the VM's login starts it for the worker this way runs:
    /// under `sudo -n` where the worker is root, and as it is where the
    /// worker is the login.
    fn started(&self, command: WorkerCommand) -> WorkerCommand {
        if self.runs_as_root() {
            started_as_root(command, self.user)
        } else {
            command
        }
    }

    /// Whether the worker runs as root, and so from lusid's own directory
    /// in the VM. Any other worker runs as the VM's login, from that
    /// login's home.
    fn runs_as_root(&self) -> bool {
        matches!(self.worker_is, DevWorker::Root)
    }

    /// The home of the VM's login where the worker runs as that login,
    /// which is where it is put and where it stages: the home the entry
    /// declares, as written, and `/home/<login>` of the image's own login.
    /// `None` where the worker is root.
    fn logins_home(&self) -> Option<PathBuf> {
        match self.worker_is {
            DevWorker::Root => None,
            DevWorker::Declared(user) => Some(user.home.clone()),
            DevWorker::ImagesLogin => Some(Path::new("/home").join(self.user)),
        }
    }

    /// Stage what the run reads in `stage`, its own directory, which is
    /// made, and start the worker at `guest_apply_path`.
    async fn stage_and_start(
        &mut self,
        stage: &RunStage,
        guest_apply_path: &str,
    ) -> Result<Worker, AppError> {
        // The project is read in the mount, where the VM has one, and
        // nothing of it is staged. The VM mounts no path that is not
        // UTF-8, so the path's text is the path.
        let (guest_project, mut volumes) = match self.mount {
            Some(mount) => (mount.to_string_lossy().into_owned(), Vec::new()),
            None => {
                let staged = stage.project();
                let volumes = self.job.staged(&staged);
                (staged, volumes)
            }
        };

        let mut change_set = None;
        if let Some(bytes) = self.job.change_set_file()? {
            let guest_change_set = stage.change_set();
            volumes.push(Volume::FileBytes {
                local: Cow::Owned(bytes),
                permissions: Some(0o600),
                remote: guest_change_set.clone(),
            });
            change_set = Some(guest_change_set);
        }

        // The worker in the guest is pointed at the VM's own key, staged
        // as `identity`, via `--identity --guest-mode`.
        let mut secrets = Vec::new();
        if let Some(VmSecrets {
            identity,
            secrets: reencrypted,
        }) = (&mut self.secrets).await?
        {
            let guest_identity_path = stage.identity();
            let guest_secrets_dir = stage.secrets();
            volumes.push(Volume::FileBytes {
                local: Cow::Owned(identity.into_bytes()),
                permissions: Some(0o600),
                remote: guest_identity_path.clone(),
            });
            for secret in reencrypted {
                volumes.push(Volume::FileBytes {
                    local: Cow::Owned(secret.ciphertext),
                    permissions: None,
                    remote: format!("{guest_secrets_dir}/{}.age", secret.stem),
                });
            }
            secrets = staged_secrets(&guest_identity_path, &guest_secrets_dir);
        }

        // The worker owns the run, and is told what was staged for it, by
        // the directory's name.
        let command = self
            .job
            .command(
                guest_apply_path,
                &guest_project,
                secrets,
                change_set.as_deref(),
                Some(stage),
            )?
            .carrying_on();

        for volume in volumes {
            self.session.put(volume).await?;
        }

        let command = self.started(command);
        let worker = self.session.start(&command).await?;
        let root = self.runs_as_root();
        let (job, user, session) = (&self.job, self.user, &mut self.session);
        followed_through_its_record(worker, &self.watched, async |run| {
            let following = job.following(guest_apply_path, run)?;
            let following = if root {
                started_as_root(following, user)
            } else {
                following
            };
            session.start(&following).await
        })
        .await
    }
}

/// Boot the machine's dev VM (idempotent - reuses the instance if it
/// already exists) and attach the local TTY to a remote interactive shell
/// via `Ssh::terminal`. No TUI, no apply - just a shell inside the guest,
/// as the VM's login: the user the entry declares where a run's worker is
/// that user ([`DevWorker::login`]), and else the image's own. The VM
/// mounts what a run's does ([`share_of_the_dev_vm`]), so the shell is
/// refused as a run is where `identity_path` lies in the share.
#[cfg(target_os = "linux")]
async fn ssh_dev(
    config: Config,
    machine_id: String,
    identity_path: Option<PathBuf>,
) -> Result<(), AppError> {
    let share = share_of_the_dev_vm(&config, &machine_id, identity_path.as_deref())?;
    let MachineConfig {
        plan: _,
        machine,
        set: _,
        side: _,
        lock: _,
        list: _,
        params: _,
    } = config.get_machine(&machine_id)?;

    let vm = dev_vm(&config, &machine_id, &machine, share).await?;

    let mut ssh = Ssh::connect(SshConnectOptions {
        private_key: vm.ssh_keypair().await?.private_key,
        addrs: (Ipv4Addr::LOCALHOST, vm.ssh_port),
        username: vm.user.clone(),
        timeout: DEV_VM_SSH_TIMEOUT,
        retry: SshConnectRetry::Booting,
        // The server on this port is held to no host key. `Vm::run` gave
        // the port: its QEMU holds it for as long as it runs, and one that
        // cannot take it fails the boot (`lusid-vm`'s README, "Another
        // user of the machine").
        host_key_verification: HostKeyVerification::Disabled,
    })
    .await?;

    wait_for_vm_ready(&mut ssh, vm.ready_check.as_deref()).await?;

    let _exit_code = ssh.terminal().await?;

    if let Err(err) = ssh.disconnect().await {
        tracing::debug!(?err, "ssh disconnect failed");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use lusid_apply_stdio::{
        AbortedAt, AbortedBy, ChangeSet, EpochAsk, STREAM_VERSION, StreamError,
    };
    use lusid_plan::PlanId;

    use super::*;
    use crate::reach::stand_in::StandIn;
    use crate::reach::{Beside, WorkerCommand};
    use crate::test_stream::{SUCCEEDED_LINE, clean_stream, version_line};
    use crate::worker::{WorkerEnd, WorkerFailure};

    #[test]
    fn expand_tilde_bare() {
        let home = OsStr::new("/home/alice");
        assert_eq!(
            expand_tilde(Path::new("~"), Some(home)),
            PathBuf::from("/home/alice")
        );
    }

    #[test]
    fn expand_tilde_with_subpath() {
        let home = OsStr::new("/home/alice");
        assert_eq!(
            expand_tilde(Path::new("~/.ssh/id_ed25519"), Some(home)),
            PathBuf::from("/home/alice/.ssh/id_ed25519")
        );
    }

    #[test]
    fn expand_tilde_absolute_passthrough() {
        let home = OsStr::new("/home/alice");
        assert_eq!(
            expand_tilde(Path::new("/etc/keys/k"), Some(home)),
            PathBuf::from("/etc/keys/k")
        );
    }

    #[test]
    fn expand_tilde_no_home_passthrough() {
        // Without home we deliberately return the input unchanged so the
        // call site can surface a clear "HOME unset" error rather than
        // producing a silent relative path.
        assert_eq!(
            expand_tilde(Path::new("~/foo"), None),
            PathBuf::from("~/foo")
        );
    }

    #[test]
    fn validate_ssh_user_accepts_normal() {
        validate_ssh_user("root").unwrap();
        validate_ssh_user("mikey").unwrap();
        validate_ssh_user("user_1").unwrap();
        validate_ssh_user("svc-account").unwrap();
        validate_ssh_user("a").unwrap();
    }

    #[test]
    fn validate_ssh_user_rejects_leading_dash() {
        let err = validate_ssh_user("-x").unwrap_err();
        assert!(matches!(err, AppError::InvalidSshUser { .. }));
    }

    #[test]
    fn validate_ssh_user_rejects_empty() {
        assert!(matches!(
            validate_ssh_user("").unwrap_err(),
            AppError::InvalidSshUser { .. }
        ));
    }

    #[test]
    fn validate_ssh_user_rejects_metachars() {
        for bad in &["mikey;rm", "mikey$x", "mikey ls", "mikey/x", "mikey`"] {
            assert!(validate_ssh_user(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn validate_ssh_user_rejects_too_long() {
        let too_long = "a".repeat(33);
        assert!(matches!(
            validate_ssh_user(&too_long).unwrap_err(),
            AppError::InvalidSshUser { .. }
        ));
    }

    #[test]
    fn expand_tilde_user_form_passthrough() {
        // `~user/...` is not expanded; the call site detects the leading
        // tilde and surfaces `UnsupportedTildePath` so the operator sees a
        // specific error instead of a confusing not-found.
        let home = OsStr::new("/home/alice");
        assert_eq!(
            expand_tilde(Path::new("~bob/.ssh/k"), Some(home)),
            PathBuf::from("~bob/.ssh/k")
        );
    }

    #[test]
    fn resolve_identity_explicit_wins_over_default() {
        // An explicit path is returned as-is even if HOME is set and the
        // default key would also exist; we never silently override the
        // operator's choice.
        let explicit = Path::new("/etc/lusid/operator");
        let resolved = resolve_identity_path_with_home(
            Some(explicit),
            Some(OsStr::new("/home/alice")),
            |_| true,
        );
        assert_eq!(resolved.as_deref(), Some(explicit));
    }

    #[test]
    fn resolve_identity_uses_ssh_key_when_present() {
        let resolved =
            resolve_identity_path_with_home(None, Some(OsStr::new("/home/alice")), |_| true);
        assert_eq!(resolved, Some(PathBuf::from("/home/alice/.ssh/id_ed25519")));
    }

    #[test]
    fn resolve_identity_returns_none_when_default_absent() {
        // No explicit path and the default key doesn't exist: fall through
        // to "no identity", matching today's "no --identity supplied"
        // behaviour.
        let resolved =
            resolve_identity_path_with_home(None, Some(OsStr::new("/home/alice")), |_| false);
        assert!(resolved.is_none());
    }

    #[test]
    fn resolve_identity_returns_none_when_home_unset() {
        let resolved = resolve_identity_path_with_home(None, None, |_| true);
        assert!(resolved.is_none());
    }

    /// How long a stand-in worker may take. Each ends at once, so only a
    /// wait that hangs meets it.
    pub(crate) const STAND_IN_BUDGET: Duration = Duration::from_secs(300);

    /// The plain renderer, which writes nothing to stdout: its type is
    /// only a placeholder.
    const PLAIN: Renderer<tokio::io::Sink> = Renderer::Plain;

    /// A renderer's name, for a table of cases.
    fn name_of<Out>(renderer: &Renderer<'_, Out>) -> &'static str {
        match renderer {
            Renderer::Tui(_) => "tui",
            Renderer::Plain => "plain",
            Renderer::Json(_) => "json",
            // No flag picks these: a caller inside `lusid` asks for each.
            Renderer::Events(_) => "events",
            Renderer::Passed(_) => "passed",
            Renderer::PlainOfRecord(_) => "plain of a record",
            Renderer::JsonOfRecord { .. } => "json of a record",
            Renderer::Kept(_) => "kept",
        }
    }

    #[test]
    fn json_flag_picks_the_pass_through_whatever_stdout_is() {
        // (--json, --no-tui, stdout is a terminal), then the renderer.
        let cases = [
            ((true, false, true), "json"),
            ((true, false, false), "json"),
            ((true, true, true), "json"),
            ((true, true, false), "json"),
            ((false, false, true), "tui"),
            ((false, false, false), "plain"),
            ((false, true, true), "plain"),
            ((false, true, false), "plain"),
        ];
        for ((json, no_tui, stdout_is_tty), expected) in cases {
            let picked = name_of(&Renderer::pick(json, no_tui, stdout_is_tty));
            assert_eq!(
                picked, expected,
                "--json {json}, --no-tui {no_tui}, a terminal {stdout_is_tty}"
            );
        }
    }

    /// `runs <machine> <run>` picks as a live run does, and is given the
    /// renderer of a record: the terminal UI on a terminal, on the screen
    /// of a run `lusid` came back to, and the plain log otherwise, or
    /// under `--json` the record's lines. The terminal UI alone answers.
    #[test]
    fn runs_of_a_run_on_a_terminal_is_given_the_terminal_ui_and_the_plain_log_otherwise() {
        // (--json, --no-tui, stdout is a terminal), then the renderer.
        let cases = [
            ((false, false, true), "tui"),
            ((false, true, true), "plain of a record"),
            ((false, false, false), "plain of a record"),
            ((false, true, false), "plain of a record"),
            ((true, false, true), "json of a record"),
            ((true, false, false), "json of a record"),
        ];
        for ((json, no_tui, stdout_is_tty), expected) in cases {
            let case = format!("--json {json}, --no-tui {no_tui}, a terminal {stdout_is_tty}");
            let mut ended = None;
            let mut screen = Screen::of_a_record(Box::new(|| Box::pin(async { Ok(()) })));
            let picked = Renderer::pick(json, no_tui, stdout_is_tty);
            let picked = picked.of_a_record(0, &mut ended, &mut screen);
            assert_eq!(name_of(&picked), expected, "{case}");
            assert_eq!(picked.answers(), expected == "tui", "{case}");
            if expected == "tui" {
                // The screen it was handed, which can tell the run to stop.
                assert!(matches!(picked, Renderer::Tui(Some(_))), "{case}");
            }
        }
    }

    /// A preview on a terminal is given the terminal UI, and the plain log
    /// where stdout is no terminal or the command line holds `--no-tui`.
    /// Under `--json` it is given neither. Each case is a command line as
    /// `lusid` reads it. `--no-tui` is taken from the line and not from
    /// what is read, since `LUSID_NO_TUI` in the shell that runs the test
    /// sets it too.
    #[test]
    fn a_preview_on_a_terminal_is_given_the_terminal_ui_and_the_plain_log_otherwise() {
        // The command line, whether stdout is a terminal, then the renderer.
        let cases: [(&[&str], bool, &str); 6] = [
            (&["lusid", "preview", "web"], true, "tui"),
            (&["lusid", "preview", "web", "--dev"], true, "tui"),
            (&["lusid", "preview", "web"], false, "plain"),
            (&["lusid", "--no-tui", "preview", "web"], true, "plain"),
            (&["lusid", "preview", "web", "--json"], true, "json"),
            (&["lusid", "preview", "web", "--json"], false, "json"),
        ];
        for (line, stdout_is_tty, expected) in cases {
            let cli = Cli::try_parse_from(line).expect("the command line reads");
            let Cmd::Preview { output, .. } = cli.command else {
                panic!("{line:?} is a preview");
            };
            let no_tui = line.contains(&"--no-tui");
            assert!(cli.no_tui || !no_tui, "{line:?} holds --no-tui");
            let picked = name_of(&Renderer::pick(output.json, no_tui, stdout_is_tty));
            assert_eq!(picked, expected, "{line:?}, a terminal {stdout_is_tty}");
        }
    }

    /// A way in whose worker is a shell script on this machine, started as
    /// the local way starts its worker.
    struct Shell(String);

    impl Way for Shell {
        async fn start(&mut self) -> Result<Worker, AppError> {
            let script = vec!["-c".to_owned(), self.0.clone()];
            start_here(&WorkerCommand::new("sh", script)).await
        }

        async fn give_back(&mut self) {}
    }

    #[test]
    fn a_run_left_in_flight_exits_6_and_names_the_run_and_one_seen_to_end_exits_as_it_ended() {
        let broken = || std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        let watched = Watched::of("web");
        watched.started(Some(4242));
        watched.said_its_name("20261206-023643-123-apply".parse().unwrap());

        // The terminal UI was left, and the reader of `--json` went away,
        // each with the run in flight.
        let left = [
            AppError::Tui(TuiError::Left),
            AppError::Tui(TuiError::PassStdout(broken())),
        ];
        for watching_ended in left {
            let ended = left_or(Err(watching_ended), &watched).unwrap_err();

            assert!(matches!(ended, AppError::LeftRun(_)), "{ended:?}");
            assert_eq!(ended.exit_code(), 6);
            let said = ended.to_string();
            assert!(
                said.contains("left the run 20261206-023643-123-apply of web in flight"),
                "{said}"
            );
        }

        // So did whatever else ended the watching while the run was in
        // flight, as a stream that was refused: the line says why.
        let refused = AppError::Tui(TuiError::Stream(StreamError::NoFinalEvent));
        let ended = left_or(Err(refused), &watched).unwrap_err();
        assert_eq!(ended.exit_code(), 6, "{ended:?}");
        let said = ended.to_string();
        assert!(
            said.contains("lusid stopped watching: the worker's stream ended with no final event"),
            "{said}"
        );
        assert!(left_or(Ok(()), &watched).is_ok());

        // An ending after the worker was seen to end is the run's own: its
        // worker's failure, and a stream that could not be passed on then.
        watched.seen_to_end();
        let failed = AppError::Tui(TuiError::Worker(WorkerFailure::Exited { code: 3 }));
        let ended = left_or(Err(failed), &watched).unwrap_err();
        assert_eq!(ended.exit_code(), 3, "{ended:?}");
        let passed = left_or(Err(AppError::Tui(TuiError::PassStdout(broken()))), &watched);
        let passed = passed.unwrap_err();
        assert!(
            matches!(passed, AppError::Tui(TuiError::PassStdout(_))),
            "{passed:?}"
        );
        assert_eq!(passed.exit_code(), 1);
    }

    #[test]
    fn a_session_that_closed_with_no_exit_status_with_no_worker_in_flight_is_that_failure_and_exits_1()
     {
        // In flight, such a close leaves the run: the test of the dev and
        // the remote way, `a_session_that_closes_with_no_word_...`, holds it.
        let no_status = || AppError::Tui(TuiError::Worker(WorkerFailure::NoStatus));
        let is_no_status = |ended: &AppError| {
            matches!(
                ended,
                AppError::Tui(TuiError::Worker(WorkerFailure::NoStatus))
            )
        };
        let watched = Watched::of("web");

        // Before its worker was started, the close is the start's own.
        let ended = left_or(Err(no_status()), &watched).unwrap_err();
        assert!(is_no_status(&ended), "{ended:?}");
        assert_eq!(ended.exit_code(), 1);

        // After its worker, on another machine, was seen to end, the close
        // is the run's own.
        watched.started(None);
        watched.seen_to_end();
        let ended = left_or(Err(no_status()), &watched).unwrap_err();
        assert!(is_no_status(&ended), "{ended:?}");
        assert_eq!(ended.exit_code(), 1);
    }

    // Rests on `sh`, which stands in for the worker, and on a signal that
    // ends it, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn local_worker_exit_maps_to_lusid_exit_code() {
        // A shell stands in for the worker. It writes a whole stream, then
        // ends each way a worker can: the four codes `lusid-apply` gives,
        // the code of a Rust panic, and a signal.
        let stream = clean_stream();
        let cases = [
            ("exit 0", None),
            ("exit 1", Some(1)),
            ("exit 2", Some(2)),
            ("exit 130", Some(130)),
            ("exit 101", Some(101)),
            ("kill -TERM $$", Some(128 + 15)),
        ];
        for (script, expected) in cases {
            let way = Shell(format!("printf %s '{stream}'; {script}"));
            let run = run_worker(way, "apply web", PLAIN, None);
            let exit_code = tokio::time::timeout(STAND_IN_BUDGET, run)
                .await
                .expect("the stand-in worker ended")
                .err()
                .map(|error| error.exit_code());
            assert_eq!(exit_code, expected, "a worker that ends by `{script}`");
        }

        // No process on this machine ends with no status, so no stand-in
        // can: the failure is made by hand.
        assert_eq!(WorkerFailure::NoStatus.exit_code(), 1);
    }

    /// What every stand-in run asks of its worker, over a plan file that no
    /// stand-in reads.
    fn job() -> Job<'static> {
        Job {
            root: Path::new("/project"),
            plan: PlanId::Path(PathBuf::from("plans/web.lusid")),
            beside: Vec::new(),
            secrets_place: None,
            log: "info",
            system: check::declared_system(&web_entry(None).machine),
            set: web_entry(None).set,
            lock: None,
            list: lusid_apply::EntryList::default(),
            params: None,
            mode: Mode::Apply {
                approval: Approval::Yes {
                    selection: Vec::new(),
                    answers: false,
                },
            },
        }
    }

    /// A remote machine whose SSH user is `user`.
    fn remote_as(user: &str) -> Remote {
        Remote {
            host: "target".to_owned(),
            port: None,
            user: Some(user.to_owned()),
            ssh_key: None,
            strict: false,
        }
    }

    /// One secret, as re-encryption hands it to a way.
    fn sealed_secret() -> Vec<ReencryptedSecret> {
        vec![ReencryptedSecret {
            stem: "api_token".to_owned(),
            ciphertext: b"sealed".to_vec(),
        }]
    }

    /// A run in a dev VM or over SSH forwards the secrets re-encryption
    /// gave, each as it gave it. A project with no `lusid-secrets.toml`,
    /// and a machine its `[machines]` does not list, forward none, and any
    /// other failure fails the run with its cause.
    #[test]
    fn a_run_forwards_the_secrets_re_encryption_gave_and_none_where_the_project_or_machine_has_none()
     {
        let forwarded = secrets_to_forward(Ok(sealed_secret())).expect("the secrets are forwarded");
        let forwarded: Vec<(String, Vec<u8>)> = forwarded
            .into_iter()
            .map(|secret| (secret.stem, secret.ciphertext))
            .collect();
        assert_eq!(forwarded, [("api_token".to_owned(), b"sealed".to_vec())]);

        let none = [
            ReencryptForTargetError::Recipients(RecipientsError::Missing {
                path: PathBuf::from("/project/lusid-secrets.toml"),
            }),
            ReencryptForTargetError::UnknownMachine {
                machine_id: "web".to_owned(),
            },
        ];
        for error in none {
            let forwarded = secrets_to_forward(Err(error)).expect("none is forwarded");
            assert!(forwarded.is_empty(), "{} forwarded", forwarded.len());
        }

        let unread = ReencryptForTargetError::ReadFile {
            path: PathBuf::from("/project/secrets/api_token.age"),
            source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        };
        let failed = secrets_to_forward(Err(unread)).expect_err("the run fails");
        assert!(
            failed
                .to_string()
                .contains("/project/secrets/api_token.age"),
            "{failed}"
        );
    }

    /// The remote way over a stand-in for its SSH session, with `secrets`
    /// as what re-encryption gave.
    fn remote_way<'a>(
        session: StandIn,
        job: Job<'a>,
        remote: &'a Remote,
        secrets: Vec<ReencryptedSecret>,
    ) -> RemoteWay<'a, StandIn> {
        RemoteWay {
            session,
            job,
            remote,
            worker: b"worker",
            secrets: Box::pin(async move { Ok(secrets) }),
            tag: "t".to_owned(),
            held: None,
            watched: Watched::of("web"),
        }
    }

    /// The dev way from the point where its VM is up, over a stand-in for
    /// the SSH session into the VM.
    fn dev_way(session: StandIn, job: Job<'_>, secrets: Option<VmSecrets>) -> DevWay<'_, StandIn> {
        DevWay {
            session,
            job,
            worker_is: DevWorker::ImagesLogin,
            mount: None,
            user: "debian",
            ready_check: Some("cloud-init status --wait"),
            worker: b"worker",
            secrets: Box::pin(async move { Ok(secrets) }),
            tag: "t".to_owned(),
            held: None,
            watched: Watched::in_the_dev_vm_of("web"),
        }
    }

    /// Run a worker through [`run_worker`], and fail the test where the
    /// run hangs.
    async fn run_within_budget<W: Way>(way: W, label: &str) -> Result<(), AppError> {
        tokio::time::timeout(STAND_IN_BUDGET, run_worker(way, label, PLAIN, None))
            .await
            .expect("the stand-in worker ended")
    }

    /// Run a worker through [`run_worker`] with no connection: by the dev
    /// way where `label` ends with `--dev`, and else by the remote way as
    /// root, each over `session` and with no secrets to forward. A label
    /// that opens with `parse` runs a parse, and one that opens with
    /// `preview` a preview.
    async fn run_over<Out>(
        label: &str,
        session: StandIn,
        renderer: Renderer<'_, Out>,
    ) -> Result<(), AppError>
    where
        Out: PassedTo,
    {
        let remote = remote_as("root");
        let mode = match label.split(' ').next() {
            Some("parse") => Mode::Parse,
            Some("preview") => Mode::Preview {
                selection: Vec::new(),
                answers: false,
            },
            _ => job().mode,
        };
        let job = Job { mode, ..job() };
        let run = async {
            if label.ends_with("--dev") {
                run_worker(dev_way(session, job, None), label, renderer, None).await
            } else {
                let way = remote_way(session, job, &remote, Vec::new());
                run_worker(way, label, renderer, None).await
            }
        };
        tokio::time::timeout(STAND_IN_BUDGET, run)
            .await
            .expect("the stand-in worker ended")
    }

    /// A stand-in session whose worker writes a whole stream and ends by
    /// `exit`, as an SSH channel reports it.
    fn clean_session(exit: Option<u32>) -> StandIn {
        StandIn::new(&clean_stream(), WorkerEnd::Channel(exit))
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn dev_and_remote_worker_exit_maps_to_lusid_exit_code() {
        // The codes `lusid-apply` gives and the code of a Rust panic, as on
        // the local path. Then a channel that closed with no exit status,
        // and two codes no process exits with, which must not reach the
        // shell as a 0.
        let cases = [
            (Some(0), None),
            (Some(1), Some((WorkerFailure::Exited { code: 1 }, 1))),
            (Some(2), Some((WorkerFailure::Exited { code: 2 }, 2))),
            (Some(130), Some((WorkerFailure::Exited { code: 130 }, 130))),
            (Some(101), Some((WorkerFailure::Exited { code: 101 }, 101))),
            (None, Some((WorkerFailure::NoStatus, 1))),
            (Some(256), Some((WorkerFailure::Exited { code: 256 }, 1))),
            (
                Some(u32::MAX),
                Some((WorkerFailure::Exited { code: i32::MAX }, 1)),
            ),
        ];
        for label in ["apply web --dev", "apply web"] {
            for (exit, expected) in cases.clone() {
                let result = run_over(label, clean_session(exit), PLAIN).await;
                let failed = result.err().map(|error| {
                    let exit_code = error.exit_code();
                    match error {
                        AppError::Tui(TuiError::Worker(failure)) => (failure, exit_code),
                        other => {
                            panic!("{label}, a worker that ends by {exit:?} failed with {other}")
                        }
                    }
                });
                assert_eq!(failed, expected, "{label}, a worker that ends by {exit:?}");
            }
        }
    }

    /// What a run by each of the two ways comes to, where its worker
    /// writes a whole stream and its SSH server then reports that the
    /// signal named `name` ended it: the worker's failure, and the code
    /// `lusid` exits with for it.
    async fn ended_by_the_signal_named(name: &str) -> [(WorkerFailure, i32); 2] {
        let mut ends = Vec::new();
        for label in ["apply web --dev", "apply web"] {
            let end = WorkerEnd::ChannelSignal(name.to_owned());
            let session = StandIn::new(&clean_stream(), end);
            let error = run_over(label, session, PLAIN).await.unwrap_err();
            let exit_code = error.exit_code();
            match error {
                AppError::Tui(TuiError::Worker(failure)) => ends.push((failure, exit_code)),
                other => {
                    panic!("{label}, a worker ended by the signal {name:?} failed with {other}")
                }
            }
        }
        ends.try_into().expect("one end for each way")
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dev_or_a_remote_worker_a_signal_ended_is_that_failure_and_exits_128_plus_its_number()
    {
        for (name, signal) in [("KILL", 9), ("TERM", 15), ("USR2", 12)] {
            let expected = (WorkerFailure::Signaled { signal }, 128 + signal);
            assert_eq!(
                ended_by_the_signal_named(name).await,
                [expected.clone(), expected],
                "SIG{name}"
            );
        }
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dev_or_a_remote_worker_ended_by_a_signal_whose_name_is_not_known_fails_and_exits_1()
    {
        // A name that is no signal's, a name with its `SIG`, which no
        // server sends, and a name of a server's own (RFC 4254, section
        // 6.10): each is a failure, and none reaches the shell as a 0.
        for name in ["XCPU", "SIGKILL", "kill", "", "SIG@openssh.com"] {
            let expected = (
                WorkerFailure::SignaledUnknown {
                    name: name.to_owned(),
                },
                1,
            );
            assert_eq!(
                ended_by_the_signal_named(name).await,
                [expected.clone(), expected],
                "{name:?}"
            );
        }
    }

    /// Each label is run by its own way, as in the test above.
    #[tokio::test]
    async fn dev_and_remote_json_writes_the_workers_lines_to_stdout_unchanged_and_in_order() {
        // A stream as a worker writes it, with a last line that has no
        // newline.
        let lines = format!(
            "{}\n\
             {{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"ResourcesStart\":{{}}}}}}\n\
             {{\"seq\":2,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"ResourceStatesNodeStart\":{{\"atom\":\"apt:curl\"}}}}}}\n\
             {{\"seq\":3,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"RunEnded\":{{\"Succeeded\":{{\"had_changes\":false}}}}}}}}",
            version_line(STREAM_VERSION)
        );
        for subcommand in [
            "apply web --dev",
            "parse web --dev",
            "apply web",
            "parse web",
        ] {
            for (exit, expected) in [(Some(0), None), (Some(1), Some(1))] {
                let mut written = Vec::new();
                let session = StandIn::new(&lines, WorkerEnd::Channel(exit));
                let exit_code = run_over(subcommand, session, Renderer::Json(&mut written))
                    .await
                    .err()
                    .map(|error| error.exit_code());

                assert_eq!(
                    exit_code, expected,
                    "{subcommand}, a worker that ends by {exit:?}"
                );
                assert_eq!(
                    String::from_utf8_lossy(&written),
                    lines,
                    "{subcommand}, a worker that ends by {exit:?}"
                );
            }
        }
    }

    /// What a stand-in run under one renderer came to: what the run
    /// returned, and what it wrote to the writer that stands for stdout.
    struct RenderedRun {
        renderer: &'static str,
        result: Result<(), AppError>,
        written: String,
    }

    /// Run a worker by the remote way once under each renderer a test can
    /// drive, the plain log, the pass-through of `--json` and the one that
    /// keeps the events for a caller, over a stand-in worker that writes
    /// `stream` by hand and then ends by `exit`. The TUI needs a terminal,
    /// and its reading has a test of its own beside it.
    async fn read_by_each_renderer(stream: &str, exit: Option<u32>) -> Vec<RenderedRun> {
        let mut reads = Vec::new();
        for renderer in ["plain", "json", "events"] {
            let mut written = Vec::new();
            let mut events = Vec::new();
            let result = run_over(
                "apply web",
                StandIn::new(stream, WorkerEnd::Channel(exit)),
                match renderer {
                    "plain" => Renderer::Plain,
                    "json" => Renderer::Json(&mut written),
                    _ => Renderer::Events(&mut events),
                },
            )
            .await;
            reads.push(RenderedRun {
                renderer,
                result,
                written: String::from_utf8_lossy(&written).into_owned(),
            });
        }
        reads
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stream_of_a_version_lusid_does_not_know_is_refused_naming_both_and_fails_the_run() {
        let other = STREAM_VERSION + 1;
        // The stream is whole and its worker exits 0: the version alone
        // is what is wrong with it.
        let stream = format!("{}\n{SUCCEEDED_LINE}\n", version_line(other));

        for read in read_by_each_renderer(&stream, Some(0)).await {
            let renderer = read.renderer;
            let error = read.result.expect_err(renderer);

            assert!(
                matches!(
                    error,
                    AppError::Tui(TuiError::Stream(StreamError::UnknownVersion { read, known }))
                        if read == other && known == STREAM_VERSION
                ),
                "{renderer}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "the worker's stream is version {other}, and this lusid reads version {STREAM_VERSION}"
                ),
                "{renderer}"
            );
            assert_eq!(error.exit_code(), 1, "{renderer}");
            assert_eq!(read.written, "", "{renderer}: nothing of it is passed on");
        }
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stream_that_does_not_open_with_a_version_is_refused_and_fails_the_run() {
        // A stream as a worker of an older build writes it, with no
        // envelope, and one of this version whose first line is not the
        // version.
        let streams = [
            "{\"ResourcesStart\":{}}\n{\"RunEnded\":{\"Succeeded\":{\"had_changes\":false}}}\n",
            &format!("{SUCCEEDED_LINE}\n"),
        ];
        for stream in streams {
            for read in read_by_each_renderer(stream, Some(0)).await {
                let renderer = read.renderer;
                let error = read.result.expect_err(renderer);

                assert!(
                    matches!(
                        &error,
                        AppError::Tui(TuiError::Stream(StreamError::NoVersion { known, .. }))
                            if *known == STREAM_VERSION
                    ),
                    "{renderer}, {stream:?}: {error:?}"
                );
                assert!(
                    error.to_string().starts_with(&format!(
                        "the worker's stream does not open with a version, and this lusid \
                         reads version {STREAM_VERSION}: "
                    )),
                    "{renderer}, {stream:?}: {error}"
                );
                assert_eq!(error.exit_code(), 1, "{renderer}, {stream:?}");
                assert_eq!(read.written, "", "{renderer}, {stream:?}");
            }
        }
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stream_that_ends_with_no_final_event_fails_a_run_whose_worker_exited_0() {
        // A stream with no line, and one that stops after its version.
        let cut = format!("{}\n", version_line(STREAM_VERSION));
        for stream in ["", &cut] {
            for read in read_by_each_renderer(stream, Some(0)).await {
                let renderer = read.renderer;
                let error = read.result.expect_err(renderer);

                assert!(
                    matches!(
                        error,
                        AppError::Tui(TuiError::Stream(StreamError::NoFinalEvent))
                    ),
                    "{renderer}, {stream:?}: {error:?}"
                );
                assert_eq!(error.exit_code(), 1, "{renderer}, {stream:?}");
                // What was read before the end was passed on.
                let passed = if renderer == "json" { stream } else { "" };
                assert_eq!(read.written, passed, "{renderer}, {stream:?}");
            }

            // A worker that failed says more than its stream's end does:
            // its own failure is the run's, with its exit code.
            for read in read_by_each_renderer(stream, Some(2)).await {
                let renderer = read.renderer;
                let error = read.result.expect_err(renderer);

                assert!(
                    matches!(
                        error,
                        AppError::Tui(TuiError::Worker(WorkerFailure::Exited { code: 2 }))
                    ),
                    "{renderer}, {stream:?}: {error:?}"
                );
                assert_eq!(error.exit_code(), 2, "{renderer}, {stream:?}");
            }
        }
    }

    /// The directory the remote way stages for a run as `root`, whose start
    /// the stand-in ways here name `t`: one of that user's stage, in the
    /// stage beside the worker.
    const ROOTS_RUN: &str = "/var/lib/lusid/stage/root/runs/t";

    /// The directory the remote way stages for a run as `deploy`.
    const DEPLOYS_RUN: &str = "/var/lib/lusid/stage/deploy/runs/t";

    /// The directory the dev way stages for a run whose worker is root, as
    /// the image's login `debian`.
    const DEBIANS_RUN: &str = "/var/lib/lusid/stage/debian/runs/t";

    /// The directory the dev way stages for a run of the start `t` whose
    /// worker is the VM's login.
    const DEV_RUN: &str = "/home/debian/stage/debian/runs/t";

    /// The words every way in tells a worker what its plan reads as
    /// `system` by: what the entry of [`web_entry`] declares.
    const SYSTEM: &str = r#"--system '{"hostname":"web-a","arch":"x86-64","os":{"type":"linux","linux":"debian","debian":13}}'"#;

    /// The step the remote way has the directory of its run made and held
    /// by, as the SSH user and with no `sudo`, which fails where the name
    /// is taken: the worker's file is told whose stage, and the
    /// directory's one name.
    const ROOT_HOLDS_ITS_RUN: &str =
        "hold /var/lib/lusid/lusid-apply --stage-of root --hold-staged t";

    /// That step as `deploy`.
    const DEPLOY_HOLDS_ITS_RUN: &str =
        "hold /var/lib/lusid/lusid-apply --stage-of deploy --hold-staged t";

    /// That step of a dev run whose worker is root.
    const DEBIAN_HOLDS_ITS_RUN: &str =
        "hold /var/lib/lusid/lusid-apply --stage-of debian --hold-staged t";

    /// The step the dev way has the directory of its run made and held by.
    const DEV_HOLDS_ITS_RUN: &str =
        "hold /home/debian/lusid-apply --stage-of debian --hold-staged t";

    /// What a remote run as a user other than root takes first: lusid's
    /// directory and the stage root's, and that user's own directory in
    /// the stage that user's alone. It makes no `runs`: the worker makes
    /// the one of the records, as root, and what holds a run's directory
    /// the one of the user's stage.
    const BOOTSTRAP_AS_DEPLOY: &str = "run sudo -n mkdir -p /var/lib/lusid /var/lib/lusid/stage \
        && sudo -n chown root:root /var/lib/lusid /var/lib/lusid/stage \
        && sudo -n chmod 00755 /var/lib/lusid /var/lib/lusid/stage \
        && sudo -n mkdir -p /var/lib/lusid/stage/deploy \
        && sudo -n chown deploy /var/lib/lusid/stage/deploy \
        && sudo -n chmod 00700 /var/lib/lusid/stage/deploy";

    /// The two steps the dev way puts its worker by: the bytes beside the
    /// path a worker is started from, named for this start, then a rename
    /// over that path.
    const DEV_PUTS_THE_WORKER: [&str; 2] = [
        r#"put "worker" at /home/debian/lusid-apply.t.new, mode 755"#,
        "run mv -f /home/debian/lusid-apply.t.new /home/debian/lusid-apply",
    ];

    /// The two steps the remote way puts its worker by as root.
    const ROOT_PUTS_THE_WORKER: [&str; 2] = [
        r#"put "worker" at /var/lib/lusid/lusid-apply.t.new, mode 755"#,
        "run mv -f /var/lib/lusid/lusid-apply.t.new /var/lib/lusid/lusid-apply",
    ];

    /// The two steps the remote way puts its worker by as a user other
    /// than root: the upload into that user's stage, then root's install
    /// beside the worker's path and its rename over it.
    const DEPLOY_PUTS_THE_WORKER: [&str; 2] = [
        r#"put "worker" at /var/lib/lusid/stage/deploy/lusid-apply.t.upload, mode 755"#,
        "run sudo -n install -m 0755 -o root -g root /var/lib/lusid/stage/deploy/lusid-apply.t.upload \
         /var/lib/lusid/lusid-apply.t.new \
         && sudo -n mv -f /var/lib/lusid/lusid-apply.t.new /var/lib/lusid/lusid-apply \
         && rm -f /var/lib/lusid/stage/deploy/lusid-apply.t.upload",
    ];

    /// Those two steps of a dev run whose worker is root, as the image's
    /// login `debian`.
    const DEBIAN_PUTS_THE_WORKER: [&str; 2] = [
        r#"put "worker" at /var/lib/lusid/stage/debian/lusid-apply.t.upload, mode 755"#,
        "run sudo -n install -m 0755 -o root -g root /var/lib/lusid/stage/debian/lusid-apply.t.upload \
         /var/lib/lusid/lusid-apply.t.new \
         && sudo -n mv -f /var/lib/lusid/lusid-apply.t.new /var/lib/lusid/lusid-apply \
         && rm -f /var/lib/lusid/stage/debian/lusid-apply.t.upload",
    ];

    /// What a remote run as root takes first: the layout a user other than
    /// root gets, with no `sudo`.
    const BOOTSTRAP_AS_ROOT: &str = "run mkdir -p /var/lib/lusid /var/lib/lusid/stage \
        && chown root:root /var/lib/lusid /var/lib/lusid/stage \
        && chmod 00755 /var/lib/lusid /var/lib/lusid/stage \
        && mkdir -p /var/lib/lusid/stage/root \
        && chown root /var/lib/lusid/stage/root \
        && chmod 00700 /var/lib/lusid/stage/root";

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_remote_way_as_a_user_other_than_root_keeps_lusids_directory_roots_stages_in_order_under_its_run_s_own_name_and_starts_a_worker_that_owns_the_run()
     {
        let session = clean_session(Some(0));
        let steps = session.steps();
        let remote = remote_as("deploy");
        // A value the target's shell would split, and would end a quote in.
        let params: toml::Value = toml::from_str(r#"greeting = "it's on""#).unwrap();
        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        let json = serde_json::to_string(&change_set).unwrap();
        let job = Job {
            params: Some(&params),
            ..held_to(&change_set)
        };

        let way = remote_way(session, job, &remote, sealed_secret());
        run_within_budget(way, "apply web").await.unwrap();

        // The first step sets lusid's directory root's and the stage that
        // user's alone, before anything is put. Then the worker, then the
        // directory of this run's own, and in it what this run alone
        // reads. The worker is started to own the run, as the local way
        // starts its own, and told what was staged for it. After its end
        // the way closes its session, and clears nothing.
        assert_eq!(
            steps.taken(),
            [
                BOOTSTRAP_AS_DEPLOY.to_owned(),
                DEPLOY_PUTS_THE_WORKER[0].to_owned(),
                DEPLOY_PUTS_THE_WORKER[1].to_owned(),
                DEPLOY_HOLDS_ITS_RUN.to_owned(),
                format!(r#"put "sealed" at {DEPLOYS_RUN}/secrets/api_token.age, mode 600"#),
                format!("put the directory /project/plans at {DEPLOYS_RUN}/project/plans"),
                format!("put {json:?} at {DEPLOYS_RUN}/change-set.json, mode 600"),
                format!(
                    r#"start sudo -n /var/lib/lusid/lusid-apply --root {DEPLOYS_RUN}/project --plan {DEPLOYS_RUN}/project/plans/web.lusid --log info {SYSTEM} --set web --guest-mode --identity /etc/ssh/ssh_host_ed25519_key --secrets-dir {DEPLOYS_RUN}/secrets --change-set {DEPLOYS_RUN}/change-set.json --change-set-name preview.jsonl --params '{{"greeting":"it'\''s on"}}' --stage-of deploy --staged t --carry-on"#
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_remote_way_as_root_stages_under_its_run_s_own_name_too_with_no_sudo() {
        let session = clean_session(Some(0));
        let steps = session.steps();
        let remote = remote_as("root");
        let job = Job {
            mode: Mode::Parse,
            ..job()
        };

        let way = remote_way(session, job, &remote, Vec::new());
        run_within_budget(way, "parse web").await.unwrap();

        assert_eq!(
            steps.taken(),
            [
                BOOTSTRAP_AS_ROOT.to_owned(),
                ROOT_PUTS_THE_WORKER[0].to_owned(),
                ROOT_PUTS_THE_WORKER[1].to_owned(),
                ROOT_HOLDS_ITS_RUN.to_owned(),
                format!("put the directory /project/plans at {ROOTS_RUN}/project/plans"),
                format!(
                    "start /var/lib/lusid/lusid-apply --root {ROOTS_RUN}/project \
                     --plan {ROOTS_RUN}/project/plans/web.lusid --log info {SYSTEM} --set web --parse-only \
                     --stage-of root --staged t --carry-on"
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_way_stages_in_order_under_its_run_s_own_name_from_a_vm_that_is_up_then_starts_a_worker_that_owns_the_run_and_closes_its_session()
     {
        let session = clean_session(Some(0));
        let steps = session.steps();
        let secrets = VmSecrets {
            identity: "the vm's key".to_owned(),
            secrets: sealed_secret(),
        };

        let way = dev_way(session, job(), Some(secrets));
        run_within_budget(way, "apply web --dev").await.unwrap();

        assert_eq!(
            steps.taken(),
            [
                "run cloud-init status --wait".to_owned(),
                DEV_PUTS_THE_WORKER[0].to_owned(),
                DEV_PUTS_THE_WORKER[1].to_owned(),
                DEV_HOLDS_ITS_RUN.to_owned(),
                format!("put the directory /project/plans at {DEV_RUN}/project/plans"),
                format!(r#"put "the vm's key" at {DEV_RUN}/identity, mode 600"#),
                format!(r#"put "sealed" at {DEV_RUN}/secrets/api_token.age"#),
                format!(
                    "start /home/debian/lusid-apply --root {DEV_RUN}/project \
                     --plan {DEV_RUN}/project/plans/web.lusid --log info {SYSTEM} --set web --guest-mode \
                     --identity {DEV_RUN}/identity --secrets-dir {DEV_RUN}/secrets --yes \
                     --stage-of debian --staged t --carry-on"
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
    }

    /// A project that holds a key, as one a person keeps beside the
    /// secrets it opens, and the key's path.
    fn a_project_that_holds_an_identity() -> (tempfile::TempDir, PathBuf) {
        let project = scratch_project(&[("keys/id_ed25519", "a private key\n")]);
        let identity = project.path().join("keys/id_ed25519");
        (project, identity)
    }

    /// The guest reads every file of a project it mounts, so the key that
    /// opens the project's secrets must not be one. An entry with a
    /// `remote` mounts nothing, and its dev VM is staged a copy by the
    /// run, which stages no identity.
    // Rests on a symlink, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_dev_vm_of_an_entry_with_no_remote_is_given_the_project_and_refused_an_identity_that_lies_in_it_and_the_dev_vm_of_an_entry_with_a_remote_is_given_none_and_not_refused()
     {
        let (project, inside) = a_project_that_holds_an_identity();
        let elsewhere = scratch_project(&[("id_ed25519", "another private key\n")]);
        let outside = elsewhere.path().join("id_ed25519");
        let with_none = config_of(project.path(), local_entry(Some("deploy")));
        let with_a_remote = config_of(project.path(), web_entry(None));
        let share = |config: &Config, identity: Option<&Path>| {
            share_of_the_dev_vm(config, "web", identity).map(|share| share.map(Path::to_path_buf))
        };

        let refused = share(&with_none, Some(&inside)).expect_err("the identity is in the share");
        assert!(
            matches!(
                &refused,
                AppError::IdentityInTheShare { machine_id, identity, project: mounted }
                    if machine_id == "web" && *identity == inside && mounted == project.path()
            ),
            "{refused:?}"
        );
        let message = refused.to_string();
        assert!(
            message.contains("the dev VM of \"web\" mounts whole")
                && message.contains("no VM was booted")
                && message.contains(&inside.display().to_string()),
            "{message}"
        );

        let mounted = Some(project.path().to_path_buf());
        assert_eq!(share(&with_none, Some(&outside)).unwrap(), mounted);
        assert_eq!(share(&with_none, None).unwrap(), mounted);
        assert_eq!(share(&with_a_remote, Some(&inside)).unwrap(), None);

        // A path outside the project that leads into it names a file the
        // guest reads. A link in the project to a key outside it does
        // not: the guest is handed the link's text.
        link_in(elsewhere.path(), "leads-in", inside.to_str().unwrap());
        let leads_in = elsewhere.path().join("leads-in");
        assert!(share(&with_none, Some(&leads_in)).is_err());
        link_in(project.path(), "leads-out", outside.to_str().unwrap());
        let leads_out = project.path().join("leads-out");
        assert_eq!(share(&with_none, Some(&leads_out)).unwrap(), mounted);
    }

    /// The refusal is the run's first step: nothing of a VM is made,
    /// started or reached on this machine, where the test has no VM.
    // Rests on `run_dev`, which a build for macOS leaves out.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_dev_run_of_an_entry_with_no_remote_whose_identity_lies_in_the_project_is_refused_before_a_vm_is_booted()
     {
        let (project, identity) = a_project_that_holds_an_identity();
        let config = config_of(project.path(), local_entry(Some("deploy")));
        let mut events = Vec::new();
        let renderer = Renderer::<tokio::io::Sink>::Events(&mut events);

        let refused = run_dev(
            config,
            "web".to_owned(),
            project.path().join("secrets"),
            Some(identity),
            Mode::Parse,
            renderer,
        )
        .await
        .expect_err("the identity is in the share");

        assert!(
            matches!(refused, AppError::IdentityInTheShare { .. }),
            "{refused:?}"
        );
    }

    // Rests on `ssh_dev`, which a build for macOS leaves out.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_shell_in_the_dev_vm_of_an_entry_with_no_remote_whose_identity_lies_in_the_project_is_refused_before_a_vm_is_booted()
     {
        let (project, identity) = a_project_that_holds_an_identity();
        let config = config_of(project.path(), local_entry(Some("deploy")));

        let refused = ssh_dev(config, "web".to_owned(), Some(identity))
            .await
            .expect_err("the identity is in the share");

        assert!(
            matches!(refused, AppError::IdentityInTheShare { .. }),
            "{refused:?}"
        );
    }

    /// The entry of [`web_entry`] with no `remote`, which declares the
    /// user named `user`, or none.
    fn local_entry(user: Option<&str>) -> MachineConfig {
        let mut entry = web_entry(None);
        entry.machine.remote = None;
        entry.machine.user = user.map(|name| lusid_system::User {
            name: name.to_owned(),
            home: PathBuf::from("/srv").join(name),
            primary_group: Some(name.to_owned()),
        });
        entry
    }

    /// The dev way of [`dev_way`], whose worker is who the entry `machine`
    /// gives.
    fn dev_way_of<'a>(
        session: StandIn,
        job: Job<'a>,
        machine: &'a lusid_machine::Machine,
        secrets: Option<VmSecrets>,
    ) -> DevWay<'a, StandIn> {
        DevWay {
            worker_is: dev_worker(machine),
            mount: dev_share(machine, job.root),
            ..dev_way(session, job, secrets)
        }
    }

    /// What a dev run whose worker is root takes first, as the image's
    /// login `debian`: the step of a remote run as a user other than root.
    fn bootstrap_as_debian() -> String {
        BOOTSTRAP_AS_DEPLOY.replace("deploy", "debian")
    }

    /// The words a worker is told what its plan reads as `system` by, for
    /// the entry `machine`.
    fn system_of(machine: &lusid_machine::Machine) -> String {
        let system = serde_json::to_string(&check::declared_system(machine)).unwrap();
        format!("--system {}", shell_words::quote(&system))
    }

    /// Hold that a dev run of `entry`, whose worker is root, takes the
    /// steps a run over SSH takes for a login that is not root: lusid's
    /// directory first, the worker installed there as root's, the run's
    /// own directory in the stage under it, and the worker started under
    /// `sudo -n`.
    async fn a_dev_run_as_root_takes_the_steps_of_a_run_over_ssh(entry: MachineConfig) {
        let session = clean_session(Some(0));
        let steps = session.steps();
        let system = system_of(&entry.machine);
        let job = Job {
            system: check::declared_system(&entry.machine),
            ..job()
        };

        let way = dev_way_of(session, job, &entry.machine, None);
        run_within_budget(way, "apply web --dev").await.unwrap();

        assert_eq!(
            steps.taken(),
            [
                "run cloud-init status --wait".to_owned(),
                bootstrap_as_debian(),
                DEBIAN_PUTS_THE_WORKER[0].to_owned(),
                DEBIAN_PUTS_THE_WORKER[1].to_owned(),
                DEBIAN_HOLDS_ITS_RUN.to_owned(),
                format!("put the directory /project/plans at {DEBIANS_RUN}/project/plans"),
                format!(
                    "start sudo -n /var/lib/lusid/lusid-apply --root {DEBIANS_RUN}/project \
                     --plan {DEBIANS_RUN}/project/plans/web.lusid --log info {system} --set web --yes \
                     --stage-of debian --staged t --carry-on"
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dev_run_of_an_entry_with_a_remote_makes_lusid_s_directory_stages_under_it_and_starts_its_worker_under_sudo()
     {
        a_dev_run_as_root_takes_the_steps_of_a_run_over_ssh(web_entry(None)).await;
    }

    /// The worker is root, so it is put and started as the worker of an
    /// entry with a `remote` is. The entry has none, so the VM mounts the
    /// project, and the worker reads it there.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dev_run_of_an_entry_with_no_remote_whose_declared_user_is_root_makes_lusid_s_directory_puts_no_file_of_the_project_and_starts_its_worker_under_sudo_over_the_mount()
     {
        let entry = local_entry(Some("root"));
        let session = clean_session(Some(0));
        let steps = session.steps();
        let system = system_of(&entry.machine);
        let job = Job {
            system: check::declared_system(&entry.machine),
            ..job()
        };

        let way = dev_way_of(session, job, &entry.machine, None);
        run_within_budget(way, "apply web --dev").await.unwrap();

        assert_eq!(
            steps.taken(),
            [
                "run cloud-init status --wait".to_owned(),
                bootstrap_as_debian(),
                DEBIAN_PUTS_THE_WORKER[0].to_owned(),
                DEBIAN_PUTS_THE_WORKER[1].to_owned(),
                DEBIAN_HOLDS_ITS_RUN.to_owned(),
                format!(
                    "start sudo -n /var/lib/lusid/lusid-apply --root /project \
                     --plan /project/plans/web.lusid --log info {system} --set web --yes \
                     --stage-of debian --staged t --carry-on"
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dev_run_of_an_entry_with_no_remote_and_no_user_starts_its_worker_beside_the_login_s_home_with_no_sudo_over_the_mount()
     {
        let entry = local_entry(None);
        let session = clean_session(Some(0));
        let steps = session.steps();

        let way = dev_way_of(session, job(), &entry.machine, None);
        run_within_budget(way, "apply web --dev").await.unwrap();

        assert_eq!(
            steps.taken(),
            [
                "run cloud-init status --wait".to_owned(),
                DEV_PUTS_THE_WORKER[0].to_owned(),
                DEV_PUTS_THE_WORKER[1].to_owned(),
                DEV_HOLDS_ITS_RUN.to_owned(),
                format!(
                    "start /home/debian/lusid-apply --root /project \
                     --plan /project/plans/web.lusid --log info {SYSTEM} --set web --yes \
                     --stage-of debian --staged t --carry-on"
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
    }

    /// The VM of an entry with no `remote` mounts the project at the path
    /// it has on this machine, so the way puts no file of it, and the
    /// worker's `--root` is that path: a `linked` item's link then leads
    /// into the mount, which stays. What is lusid's own is still put, in
    /// the run's directory, which the worker is told and removes: the
    /// worker, the change set, the VM's key and the secrets, and the
    /// project's secrets directory is named at its place in the mount.
    ///
    /// The declared user of [`local_entry`] has a home that is not under
    /// `/home`. The VM's login is that user, so the session's user is.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_way_of_an_entry_with_no_remote_puts_no_file_of_the_project_puts_the_change_set_and_the_secrets_in_the_run_s_directory_and_starts_its_worker_with_root_at_the_project_s_host_path()
     {
        const RUN: &str = "/srv/deploy/stage/deploy/runs/t";
        let entry = local_entry(Some("deploy"));
        let system = system_of(&entry.machine);
        let session = clean_session(Some(0));
        let steps = session.steps();

        let job = Job {
            system: check::declared_system(&entry.machine),
            // What a staged run would be put, which this run is not.
            beside: vec![Beside::File(PathBuf::from("shared/tools.lusid"))],
            secrets_place: Some(PathBuf::from("secrets")),
            mode: Mode::Apply {
                approval: Approval::ChangeSet {
                    change_set: ChangeSet::new(Vec::new(), Vec::new()),
                    answers: false,
                    name: "preview.jsonl".to_owned(),
                },
            },
            ..job()
        };
        let secrets = VmSecrets {
            identity: "the vm's key".to_owned(),
            secrets: sealed_secret(),
        };

        let way = DevWay {
            user: "deploy",
            ..dev_way_of(session, job, &entry.machine, Some(secrets))
        };
        run_within_budget(way, "apply web --dev").await.unwrap();

        let steps = steps.taken();
        let change_set = steps
            .iter()
            .find(|step| step.contains("change-set.json, mode 600"))
            .unwrap_or_else(|| panic!("the change set was put: {steps:#?}"));
        assert_eq!(
            steps,
            [
                "run cloud-init status --wait".to_owned(),
                r#"put "worker" at /srv/deploy/lusid-apply.t.new, mode 755"#.to_owned(),
                "run mv -f /srv/deploy/lusid-apply.t.new /srv/deploy/lusid-apply".to_owned(),
                "hold /srv/deploy/lusid-apply --stage-of deploy --hold-staged t".to_owned(),
                change_set.clone(),
                format!(r#"put "the vm's key" at {RUN}/identity, mode 600"#),
                format!(r#"put "sealed" at {RUN}/secrets/api_token.age"#),
                format!(
                    "start /srv/deploy/lusid-apply --root /project \
                     --plan /project/plans/web.lusid --log info {system} --set web --guest-mode \
                     --identity {RUN}/identity --secrets-dir {RUN}/secrets \
                     --project-secrets-dir /project/secrets \
                     --change-set {RUN}/change-set.json --change-set-name preview.jsonl \
                     --stage-of deploy --staged t --carry-on"
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
        assert!(change_set.ends_with(&format!(" at {RUN}/change-set.json, mode 600")));
    }

    /// A read and a cancel find a run's record in the state directory of
    /// the user the run's worker ran as, so each is started at the path
    /// and as the user the run's worker was: for a run that read the
    /// mount as for one that was staged a copy. Neither is told a project.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_read_of_the_records_and_a_cancel_under_dev_for_an_entry_with_no_remote_start_the_worker_at_the_path_and_as_the_user_the_run_s_was_started()
     {
        const LISTING: &str = "{\"runs\":[]}\n";
        let cases = [
            (Some("deploy"), "deploy", "start /srv/deploy/lusid-apply"),
            (None, "debian", "start /home/debian/lusid-apply"),
            (
                Some("root"),
                "debian",
                "start sudo -n /var/lib/lusid/lusid-apply",
            ),
        ];

        for (declared, login, starts) in cases {
            let entry = local_entry(declared);
            // The worker of a run of the entry, for where and as whom it
            // was started.
            let session = clean_session(Some(0));
            let steps = session.steps();
            let way = DevWay {
                user: login,
                ..dev_way_of(session, job(), &entry.machine, None)
            };
            run_within_budget(way, "apply web --dev").await.unwrap();
            let run = started_line(&steps.taken());
            assert!(
                run.starts_with(&format!("{starts} --root /project ")),
                "{run}"
            );

            for (read, reading) in reads() {
                let job = Job {
                    mode: Mode::Runs(read),
                    ..job()
                };
                let session = StandIn::new(LISTING, WorkerEnd::Channel(Some(0)));
                let steps = session.steps();
                let way = DevWay {
                    user: login,
                    secrets: no_secrets_are_asked_for(),
                    ..dev_way_of(session, job, &entry.machine, None)
                };
                kept_of(way, "runs web --dev").await;

                let steps = steps.taken();
                assert_eq!(
                    started_line(&steps),
                    format!("{starts} --log info {reading}"),
                    "{declared:?}: {reading}"
                );
                let staged = steps.iter().filter(|step| step.contains("/runs/t"));
                assert_eq!(staged.count(), 0, "{declared:?}: {steps:#?}");
            }
        }
    }

    /// The one step of `steps` that starts a worker.
    fn started_line(steps: &[String]) -> String {
        let started: Vec<&String> = steps
            .iter()
            .filter(|step| step.starts_with("start "))
            .collect();
        assert_eq!(started.len(), 1, "{steps:#?}");
        started[0].clone()
    }

    /// A read and a cancel find a run's record in the state directory of
    /// the user the run's worker ran as, so each is started as the run
    /// was.
    #[tokio::test]
    async fn a_read_of_the_records_and_a_cancel_under_dev_for_an_entry_with_a_remote_start_the_worker_under_sudo_from_lusid_s_directory()
     {
        const LISTING: &str = "{\"runs\":[]}\n";
        let entry = web_entry(None);

        for (read, reading) in reads() {
            let job = Job {
                mode: Mode::Runs(read),
                ..job()
            };
            let session = StandIn::new(LISTING, WorkerEnd::Channel(Some(0)));
            let steps = session.steps();
            let way = DevWay {
                secrets: no_secrets_are_asked_for(),
                ..dev_way_of(session, job, &entry.machine, None)
            };
            kept_of(way, "runs web --dev").await;

            assert_eq!(
                steps.taken(),
                [
                    "run cloud-init status --wait".to_owned(),
                    bootstrap_as_debian(),
                    DEBIAN_PUTS_THE_WORKER[0].to_owned(),
                    DEBIAN_PUTS_THE_WORKER[1].to_owned(),
                    format!("start sudo -n /var/lib/lusid/lusid-apply --log info {reading}"),
                    "the worker ended".to_owned(),
                    "close".to_owned(),
                ],
                "{reading}"
            );
        }
    }

    /// A VM's host key is not the key `lusid-secrets.toml` names for the
    /// machine, and lusid holds no copy of it, so no secret is encrypted for
    /// it: the dev way uses the VM's login key, whoever the worker is.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dev_run_of_an_entry_with_a_remote_whose_plan_has_a_secret_stages_the_secrets_with_the_vm_s_own_key_and_names_that_key_to_the_worker()
     {
        let entry = web_entry(None);
        let session = clean_session(Some(0));
        let steps = session.steps();
        let secrets = VmSecrets {
            identity: "the vm's key".to_owned(),
            secrets: sealed_secret(),
        };

        let way = dev_way_of(session, job(), &entry.machine, Some(secrets));
        run_within_budget(way, "apply web --dev").await.unwrap();

        let steps = steps.taken();
        let staged: Vec<&String> = steps
            .iter()
            .filter(|step| step.contains("identity") || step.contains("secrets"))
            .collect();
        assert_eq!(
            staged,
            [
                &format!(r#"put "the vm's key" at {DEBIANS_RUN}/identity, mode 600"#),
                &format!(r#"put "sealed" at {DEBIANS_RUN}/secrets/api_token.age"#),
                &format!(
                    "start sudo -n /var/lib/lusid/lusid-apply --root {DEBIANS_RUN}/project \
                     --plan {DEBIANS_RUN}/project/plans/web.lusid --log info {SYSTEM} --set web --guest-mode \
                     --identity {DEBIANS_RUN}/identity --secrets-dir {DEBIANS_RUN}/secrets --yes \
                     --stage-of debian --staged t --carry-on"
                ),
            ],
            "{steps:#?}"
        );
    }

    /// [`run_in_dev_vm`] reads who the worker is from the machine's entry,
    /// for a run and for a read of the records alike.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_and_a_read_in_the_dev_vm_start_their_worker_as_who_the_machine_s_entry_gives() {
        let project = scratch_project(&[("plans/web.lusid", TOOLS_PLAN)]);
        let as_root = "start sudo -n /var/lib/lusid/lusid-apply ";
        let as_the_image_s_login = "start /home/debian/lusid-apply ";
        let as_the_declared_user = "start /srv/deploy/lusid-apply ";
        let entries = [
            (web_entry(None), as_root),
            (local_entry(Some("root")), as_root),
            (local_entry(Some("deploy")), as_the_declared_user),
            (local_entry(None), as_the_image_s_login),
        ];

        for (entry, start) in entries {
            for mode in [Mode::Parse, Mode::Runs(Read::List)] {
                let session = clean_session(Some(0));
                let steps = session.steps();
                let config = config_of(project.path(), entry.clone());
                // A listing is no stream, which fails the read here once
                // its worker has been started.
                let _ = in_the_dev_vm(config, session, mode.clone()).await;

                let steps = steps.taken();
                let started: Vec<&String> = steps
                    .iter()
                    .filter(|step| step.starts_with("start "))
                    .collect();
                assert_eq!(started.len(), 1, "{mode:?}: {steps:#?}");
                assert!(started[0].starts_with(start), "{mode:?}: {steps:#?}");
            }
        }
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_put_what_a_plan_reads_beside_its_directory_at_its_place_after_that_directory()
     {
        let staged = |job: Job<'static>| Job {
            beside: vec![
                Beside::File(PathBuf::from("shared/tools.lusid")),
                Beside::Directory(PathBuf::from("site")),
            ],
            mode: Mode::Parse,
            ..job
        };
        let puts = |steps: Vec<String>| -> Vec<String> {
            let of_the_project = |step: &String| step.starts_with("put the ");
            steps.into_iter().filter(of_the_project).collect()
        };

        let session = clean_session(Some(0));
        let steps = session.steps();
        let remote = remote_as("root");
        let way = remote_way(session, staged(job()), &remote, Vec::new());
        run_within_budget(way, "parse web").await.unwrap();
        assert_eq!(
            puts(steps.taken()),
            [
                format!("put the directory /project/plans at {ROOTS_RUN}/project/plans"),
                format!(
                    "put the file /project/shared/tools.lusid \
                     at {ROOTS_RUN}/project/shared/tools.lusid"
                ),
                format!("put the directory /project/site at {ROOTS_RUN}/project/site"),
            ]
        );

        let session = clean_session(Some(0));
        let steps = session.steps();
        let way = dev_way(session, staged(job()), None);
        run_within_budget(way, "parse web --dev").await.unwrap();
        assert_eq!(
            puts(steps.taken()),
            [
                format!("put the directory /project/plans at {DEV_RUN}/project/plans"),
                format!(
                    "put the file /project/shared/tools.lusid \
                     at {DEV_RUN}/project/shared/tools.lusid"
                ),
                format!("put the directory /project/site at {DEV_RUN}/project/site"),
            ]
        );
    }

    /// A project on this machine's disk that holds each file of `files`,
    /// by its place in the project and with its text.
    fn scratch_project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().expect("create the scratch project");
        for (place, text) in files {
            let path = dir.path().join(place);
            let parent = path.parent().expect("a file's place has a parent");
            std::fs::create_dir_all(parent).expect("make the file's directory");
            std::fs::write(path, text).expect("write the file");
        }
        dir
    }

    /// The entry of a machine that is not this one, reached over SSH,
    /// whose plan file is `plans/web.lusid` and whose `params` are
    /// `params`.
    fn web_entry(params: Option<toml::Value>) -> MachineConfig {
        let machine = toml::from_str(
            r#"
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
remote = { host = "web-a.invalid" }
"#,
        )
        .expect("the test's entry is one");
        MachineConfig {
            machine,
            plan: PlanId::Path(PathBuf::from("plans/web.lusid")),
            set: "web".parse().expect("the test's set is a name"),
            side: None,
            lock: None,
            list: lusid_apply::EntryList::default(),
            params,
        }
    }

    /// Hold that the plan of `entry` in `project` is sound in a check, and
    /// that a run staged by the remote way and one staged by the dev way
    /// each read it to the same: the copy of the project a way puts on its
    /// machine reads as the project does here. Each way is handed what the
    /// plan reads beside its plan file's directory, as [`run_remote`] and
    /// [`run_dev`] hand it, and its stand-in copies what it puts onto a
    /// disk of its own.
    async fn a_staged_run_reads_what_a_check_calls_sound(project: &Path, entry: MachineConfig) {
        let read_at = async |root: &Path| {
            let options = check::check_options(root, &entry, &root.join("secrets")).unwrap();
            lusid_apply::check(options).await
        };
        let checked = read_at(project).await;
        assert!(checked.is_ok(), "a check calls the plan sound: {checked:?}");

        let remote = remote_as("root");
        let ways = [("parse web", ROOTS_RUN), ("parse web --dev", DEV_RUN)];
        for (label, run) in ways {
            let staged_project = format!("{}/project", run.trim_start_matches('/'));
            let disk = tempfile::TempDir::new().expect("create the stand-in disk");
            let session = clean_session(Some(0)).onto(disk.path());
            let beside =
                stage::read_beside(project, &entry, &project.join("secrets"), &Mode::Parse)
                    .await
                    .unwrap();
            let job = Job {
                root: project,
                plan: entry.plan.clone(),
                beside,
                params: entry.params.as_ref(),
                mode: Mode::Parse,
                ..job()
            };
            if label.ends_with("--dev") {
                run_within_budget(dev_way(session, job, None), label).await
            } else {
                run_within_budget(remote_way(session, job, &remote, Vec::new()), label).await
            }
            .unwrap();

            let staged = read_at(&disk.path().join(&staged_project)).await;
            assert_eq!(staged, checked, "what a run staged by `{label}` reads");
        }
    }

    /// A plan with one item, which a plan file in another directory calls.
    const TOOLS_PLAN: &str = r#"name: "tools"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "tools"
    params:
      state: "present"
      path: "/opt/tools"
"#;

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_nested_plan_outside_the_plan_file_s_directory_is_read_by_a_staged_run() {
        let web = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "../shared/tools.lusid"
    id: "tools"
"#;
        let project =
            scratch_project(&[("plans/web.lusid", web), ("shared/tools.lusid", TOOLS_PLAN)]);

        a_staged_run_reads_what_a_check_calls_sound(project.path(), web_entry(None)).await;
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_host_path_source_outside_the_plan_file_s_directory_is_read_by_a_staged_run() {
        let web = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: "../files/motd"
      path: "/etc/motd"
  - module: "@resource/directory"
    id: "site"
    params:
      state: "sourced"
      source: "../site"
      path: "/srv/site"
"#;
        let project = scratch_project(&[
            ("plans/web.lusid", web),
            ("files/motd", "hello\n"),
            ("site/index.html", "<p>hello</p>\n"),
        ]);

        a_staged_run_reads_what_a_check_calls_sound(project.path(), web_entry(None)).await;
    }

    /// A relative `host-path` among a machine's `params` is read against
    /// the project's directory, by a check and by a staged run alike: the
    /// file is staged at its place in the project.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_relative_host_path_among_a_machine_s_params_is_taken_alike_by_a_check_and_by_a_staged_run()
     {
        let web = r#"name: "web"
version: "0.1.0"

params:
  motd:
    type: "host-path"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: params.motd
      path: "/etc/motd"
"#;
        let project = scratch_project(&[("plans/web.lusid", web), ("files/motd", "hello\n")]);
        let params: toml::Value = toml::from_str(r#"motd = "./files/motd""#).unwrap();

        a_staged_run_reads_what_a_check_calls_sound(project.path(), web_entry(Some(params))).await;
    }

    /// A symlink at `link` in `project` that leads to `to`, a path from
    /// the symlink's own directory.
    // Rests on a symlink, as the tests that use it do.
    #[cfg(unix)]
    fn link_in(project: &Path, link: &str, to: &str) {
        std::os::unix::fs::symlink(to, project.join(link)).expect("create the symlink");
    }

    /// Two projects each name a machine `web`. Each is asked a VM of its
    /// own of `lusid-vm`, and told the id an earlier `lusid` kept the VM
    /// under and its own directory, by which a VM kept there is its own.
    /// That holds for an entry with a `remote`, which mounts nothing.
    // Rests on `lusid-vm`, which a build for macOS leaves out.
    #[cfg(target_os = "linux")]
    #[test]
    fn two_projects_with_one_machine_id_each_ask_lusid_vm_for_a_vm_of_their_own_and_name_the_machine_s_id_as_its_former_id()
     {
        let MachineConfig { machine, .. } = web_entry(None);
        let desk = Path::new("/home/mikey/repos/desk");
        let other = Path::new("/home/mikey/repos/other");
        let (desk_id, other_id) = (dev_vm_id("web", desk), dev_vm_id("web", other));

        let asked = asked_of_lusid_vm(&desk_id, desk, "web", &machine, Some(desk));
        let asked_by_other = asked_of_lusid_vm(&other_id, other, "web", &machine, None);

        assert_ne!(asked.instance_id, asked_by_other.instance_id);
        assert_eq!(asked.instance_id, "web-e8c63926");
        assert_eq!(asked.share, Some(desk));
        assert_eq!(asked_by_other.share, None);
        for (asked, project) in [(asked, desk), (asked_by_other, other)] {
            let former = asked.formerly.expect("the id of before");
            assert_eq!((former.id, former.mounts), ("web", project));
        }
    }

    /// The config of a project at `project` whose one machine, `web`, has
    /// the entry `entry`.
    fn config_of(project: &Path, entry: MachineConfig) -> Config {
        Config {
            path: project.join("lusid.toml"),
            machines: std::collections::BTreeMap::from([("web".to_owned(), entry)]),
            log: "info".to_owned(),
        }
    }

    /// The worker's own secrets are staged beside the staged project, so
    /// its `--secrets-dir` is no directory of that project. A plan file at
    /// the top of the project has the project as its directory, which is
    /// staged whole, the secrets directory in it. The worker's test
    /// `a_worker_started_as_the_dev_and_the_remote_way_start_one_with_staged_secrets_marks_a_file_sourced_from_the_staged_project_s_secrets_directory`
    /// holds that a worker started with this line marks the file.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_stage_a_file_sourced_from_the_project_s_secrets_directory_and_tell_a_worker_with_staged_secrets_where_the_staged_project_holds_that_directory()
     {
        let project = scratch_project(&[
            ("plan.lusid", &sourcing("./secrets/token")),
            ("secrets/token", "plaintext\n"),
        ]);
        let project = project.path();
        let entry = MachineConfig {
            plan: PlanId::Path(PathBuf::from("plan.lusid")),
            ..web_entry(None)
        };
        let secrets_dir = project.join("secrets");

        let remote = remote_as("root");
        let ways = [("parse web", ROOTS_RUN), ("parse web --dev", DEV_RUN)];
        for (label, run) in ways {
            let disk = tempfile::TempDir::new().expect("create the stand-in disk");
            let session = clean_session(Some(0)).onto(disk.path());
            let steps = session.steps();
            let job = Job {
                root: project,
                plan: entry.plan.clone(),
                beside: stage::read_beside(project, &entry, &secrets_dir, &Mode::Parse)
                    .await
                    .unwrap(),
                secrets_place: stage::secrets_place(project, &secrets_dir, &Mode::Parse).unwrap(),
                mode: Mode::Parse,
                ..job()
            };
            if label.ends_with("--dev") {
                let secrets = VmSecrets {
                    identity: "the vm's key".to_owned(),
                    secrets: sealed_secret(),
                };
                run_within_budget(dev_way(session, job, Some(secrets)), label).await
            } else {
                run_within_budget(remote_way(session, job, &remote, sealed_secret()), label).await
            }
            .unwrap();

            let staged = disk.path().join(run.trim_start_matches('/'));
            assert_eq!(
                std::fs::read_to_string(staged.join("project/secrets/token")).ok(),
                Some("plaintext\n".to_owned()),
                "`{label}` staged the file at its place in the project"
            );
            let steps = steps.taken();
            let line = steps
                .iter()
                .find_map(|step| step.strip_prefix("start "))
                .unwrap_or_else(|| panic!("`{label}` started its worker: {steps:#?}"));
            let told =
                format!("--secrets-dir {run}/secrets --project-secrets-dir {run}/project/secrets ");
            assert!(line.contains(&told), "`{label}` started its worker: {line}");
        }
    }

    /// A parse of the machine `web` of `config` in its dev VM, from the
    /// point where the VM is up, over `session`.
    async fn parse_in_the_dev_vm(config: Config, session: StandIn) -> Result<(), AppError> {
        in_the_dev_vm(config, session, Mode::Parse).await
    }

    /// A start of the worker in the mode `mode` for the machine `web` of
    /// `config` in its dev VM, from the point where the VM is up, over
    /// `session`.
    async fn in_the_dev_vm(config: Config, session: StandIn, mode: Mode) -> Result<(), AppError> {
        let vm = DevVm {
            session,
            user: "debian".to_owned(),
            ready_check: None,
            worker: b"worker",
            keys: VmKeys::of_a_stand_in(),
        };
        let secrets_dir = config.root().join("secrets");
        let run = run_in_dev_vm(vm, config, "web".to_owned(), secrets_dir, None, mode, PLAIN);
        tokio::time::timeout(STAND_IN_BUDGET, run)
            .await
            .expect("the run returned")
    }

    /// Hold that a check calls the plan of `entry` in `project` a mistake,
    /// and that a run in the dev VM and one over SSH each end with that
    /// mistake before they take a step on their machine: the dev way's
    /// session is asked for nothing, and the remote way opens none.
    async fn a_staged_run_ends_with_the_plan_error_a_check_gives_and_puts_nothing(
        project: &Path,
        entry: MachineConfig,
    ) -> lusid_apply_stdio::RunError {
        let secrets_dir = project.join("secrets");
        let options = check::check_options(project, &entry, &secrets_dir).unwrap();
        let checked = lusid_apply::check(options)
            .await
            .expect_err("a check calls the plan a mistake");
        assert!(
            matches!(checked.kind, lusid_apply_stdio::RunErrorKind::Plan { .. }),
            "{checked:?}"
        );

        let session = clean_session(Some(0));
        let steps = session.steps();
        let dev = parse_in_the_dev_vm(config_of(project, entry.clone()), session).await;
        match dev {
            Err(AppError::PlanRefused { error }) => assert_eq!(*error, checked),
            other => panic!("the dev way was not refused: {other:?}"),
        }
        assert_eq!(steps.taken(), [] as [String; 0], "the dev way's steps");

        // The entry's host is in a domain that names no machine, and the
        // refusal comes before the connection, so none is tried. Rests on
        // `run_remote`, which a build for macOS leaves out.
        #[cfg(target_os = "linux")]
        {
            let remote = run_remote(
                config_of(project, entry),
                "web".to_owned(),
                secrets_dir,
                None,
                Mode::Parse,
                PLAIN,
            );
            let remote = tokio::time::timeout(STAND_IN_BUDGET, remote)
                .await
                .expect("the run returned");
            match remote {
                Err(AppError::PlanRefused { error }) => assert_eq!(*error, checked),
                other => panic!("the remote way was not refused: {other:?}"),
            }
        }
        checked
    }

    #[test]
    fn a_root_is_refused_by_name_in_a_build_for_macos_or_for_windows_before_its_entry_is_read() {
        let project = tempfile::TempDir::new().unwrap();
        let config = config_of(project.path(), web_entry(None));
        let named = |id: &str| MachineArgs {
            machine_id: id.to_owned(),
            dev: false,
        };
        let root = || RootArgs {
            root: Some(PathBuf::from("/mnt/image")),
        };

        // Before the entry is looked up: a machine no entry names is
        // refused as the root's way too.
        for (built_for, id) in [
            (OsKind::Macos, "web"),
            (OsKind::Macos, "no-such-machine"),
            (OsKind::Windows, "web"),
            (OsKind::Windows, "no-such-machine"),
        ] {
            match Reached::read(built_for, &config, &named(id), root()) {
                Err(ConfigError::NotInThisBuild {
                    machine_id,
                    way,
                    os,
                }) => {
                    assert_eq!(
                        (machine_id.as_str(), way, os),
                        (id, OtherWay::Root, built_for)
                    );
                }
                other => panic!("the root was not refused: {other:?}"),
            }
        }
        // A build for Linux reads it.
        assert_eq!(
            Reached::read(OsKind::Linux, &config, &named("web"), root()).unwrap(),
            Reached::InRoot(PathBuf::from("/mnt/image"))
        );
    }

    /// A plan file that calls `module` as its one item.
    fn calling(module: &str) -> String {
        format!(
            "name: \"web\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n  \
             - module: \"{module}\"\n    id: \"tools\"\n"
        )
    }

    /// A plan file whose one item sources the file at `source`.
    fn sourcing(source: &str) -> String {
        format!(
            "name: \"web\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n  \
             - module: \"@resource/file\"\n    id: \"motd\"\n    params:\n      \
             state: \"sourced\"\n      source: \"{source}\"\n      path: \"/etc/motd\"\n"
        )
    }

    /// By its text `./linked/../tools.lusid` is `plans/tools.lusid`, which
    /// is there. On disk it is the `tools.lusid` above where the symlink
    /// leads. The copy a way stages holds no symlink, so its worker would
    /// read the first.
    // Rests on a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dot_dot_after_a_symlink_in_a_module_ends_a_dev_and_a_remote_run_with_the_plan_error_a_check_gives_and_the_way_puts_nothing()
     {
        let project = scratch_project(&[
            ("plans/web.lusid", &calling("./linked/../tools.lusid")),
            ("plans/tools.lusid", TOOLS_PLAN),
            ("shared/real/keep", ""),
        ]);
        link_in(project.path(), "plans/linked", "../shared/real");

        let refused = a_staged_run_ends_with_the_plan_error_a_check_gives_and_puts_nothing(
            project.path(),
            web_entry(None),
        )
        .await;

        let lusid_apply_stdio::RunErrorKind::Plan { file, span } = &refused.kind else {
            panic!("a plan error: {refused:?}");
        };
        assert_eq!(file, "plans/web.lusid");
        assert!(span.is_some(), "the refusal is placed: {refused:?}");
        assert!(
            refused
                .message
                .contains(r#"a ".." in it follows the symlink "plans/linked""#),
            "{}",
            refused.message
        );
    }

    // Rests on a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dot_dot_after_a_symlink_in_a_host_path_ends_a_dev_and_a_remote_run_with_the_plan_error_a_check_gives_and_the_way_puts_nothing()
     {
        let project = scratch_project(&[
            ("plans/web.lusid", &sourcing("./linked/../motd")),
            ("plans/motd", "hello\n"),
            ("shared/real/keep", ""),
        ]);
        link_in(project.path(), "plans/linked", "../shared/real");

        let refused = a_staged_run_ends_with_the_plan_error_a_check_gives_and_puts_nothing(
            project.path(),
            web_entry(None),
        )
        .await;

        let lusid_apply_stdio::RunErrorKind::Plan { file, span } = &refused.kind else {
            panic!("a plan error: {refused:?}");
        };
        assert_eq!(file, "plans/web.lusid");
        assert!(span.is_some(), "the refusal is placed: {refused:?}");
        assert!(
            refused
                .message
                .contains(r#"a ".." in it follows the symlink "linked""#),
            "{}",
            refused.message
        );
    }

    /// The steps of a parse of the machine `web`, whose entry is `entry`,
    /// in the dev VM of the project at `project`, from the point where the
    /// VM is up, with `t` for the word that names the one start.
    async fn steps_of_a_parse_in_the_dev_vm(project: &Path, entry: MachineConfig) -> Vec<String> {
        let session = clean_session(Some(0));
        let steps = session.steps();
        parse_in_the_dev_vm(config_of(project, entry), session)
            .await
            .expect("the run goes on");
        let steps = steps.taken();
        let tag = started_with(&steps, "--staged");
        steps.iter().map(|step| step.replace(&tag, "t")).collect()
    }

    /// [`run_in_dev_vm`] reads from the machine's entry where the worker
    /// reads the project, so every road that runs a plan in a dev VM takes
    /// the same project: the command line's and the MCP server's both
    /// start their worker there. An entry with a `remote` is staged a copy
    /// in the run's directory, as over SSH. An entry with none is put no
    /// file of the project, and its worker's `--root` is the project's own
    /// path on this machine, where the VM mounts it.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dev_run_of_an_entry_with_a_remote_is_staged_a_copy_and_started_over_it_and_one_of_an_entry_with_no_remote_is_put_no_file_of_the_project_and_started_over_the_mount()
     {
        let web = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "../shared/tools.lusid"
    id: "tools"
  - module: "@resource/file"
    id: "motd"
    params:
      state: "linked"
      source: "../files/motd"
      path: "/etc/motd"
"#;
        let project = scratch_project(&[
            ("plans/web.lusid", web),
            ("shared/tools.lusid", TOOLS_PLAN),
            ("files/motd", "hello\n"),
        ]);
        let project = project.path();
        let here = project.display();
        let of_the_project = |steps: &[String]| -> Vec<String> {
            let put = |step: &&String| step.starts_with("put the ");
            steps.iter().filter(put).cloned().collect()
        };

        let steps = steps_of_a_parse_in_the_dev_vm(project, web_entry(None)).await;
        assert_eq!(
            of_the_project(&steps),
            [
                format!("put the directory {here}/plans at {DEBIANS_RUN}/project/plans"),
                format!("put the file {here}/files/motd at {DEBIANS_RUN}/project/files/motd"),
                format!(
                    "put the file {here}/shared/tools.lusid \
                     at {DEBIANS_RUN}/project/shared/tools.lusid"
                ),
            ]
        );
        assert_eq!(
            started_line(&steps),
            format!(
                "start sudo -n /var/lib/lusid/lusid-apply --root {DEBIANS_RUN}/project \
                 --plan {DEBIANS_RUN}/project/plans/web.lusid --log info {SYSTEM} --set web \
                 --project-secrets-dir {DEBIANS_RUN}/project/secrets --parse-only \
                 --stage-of debian --staged t --carry-on"
            )
        );

        let steps = steps_of_a_parse_in_the_dev_vm(project, local_entry(None)).await;
        assert_eq!(of_the_project(&steps), [] as [String; 0], "{steps:#?}");
        let started = started_line(&steps);
        assert!(
            started.starts_with(&format!(
                "start /home/debian/lusid-apply --root {here} --plan {here}/plans/web.lusid "
            )),
            "{started}"
        );
        assert!(
            started.ends_with(&format!(
                " --project-secrets-dir {here}/secrets --parse-only \
                 --stage-of debian --staged t --carry-on"
            )),
            "{started}"
        );
    }

    /// The dev VM of an entry with no `remote` mounts the project and
    /// nothing else of this machine. The guest is handed a symlink of the
    /// project as its text, so a source that such a link leads to outside
    /// the project is not there in the VM. The run is refused by name
    /// before the way takes a step, and never reads the file as missing.
    /// An entry with a `remote` is staged a copy of what the link leads
    /// to, and goes on.
    // Rests on a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dev_run_of_an_entry_with_no_remote_whose_plan_reads_a_source_outside_the_project_is_refused_by_name_before_the_way_takes_a_step_and_one_of_an_entry_with_a_remote_is_staged_it()
     {
        let outside = scratch_project(&[("dotfiles/motd", "hello\n")]);
        let outside = std::fs::canonicalize(outside.path()).expect("the directory is there");
        let project = scratch_project(&[
            ("plans/web.lusid", &sourcing("../files/motd")),
            ("files/keep", ""),
        ]);
        let project = project.path();
        std::os::unix::fs::symlink(outside.join("dotfiles/motd"), project.join("files/motd"))
            .expect("create the symlink");

        let session = clean_session(Some(0));
        let steps = session.steps();
        let refused = parse_in_the_dev_vm(config_of(project, local_entry(None)), session)
            .await
            .expect_err("the source is outside the mount");

        match &refused {
            AppError::OutsideTheMount {
                read,
                leads_to,
                project: mounted,
            } => {
                assert_eq!(read, Path::new("files/motd"));
                assert_eq!(*leads_to, outside.join("dotfiles/motd"));
                assert_eq!(mounted, project);
            }
            other => panic!("the run was not refused for the source: {other:?}"),
        }
        let message = refused.to_string();
        assert!(
            message.starts_with("the plan reads files/motd of the project, which leads to ")
                && message.contains("outside the project")
                && message.contains("none was started")
                && !message.ends_with('.'),
            "{message}"
        );
        assert_eq!(steps.taken(), [] as [String; 0], "the way's steps");

        // Before the boot too, as `run_dev` and the MCP server ask it.
        let entry = local_entry(None);
        let secrets_dir = project.join("secrets");
        let before = stage::refused_before_the_reach(project, &entry, &secrets_dir, &Mode::Parse);
        let before = before.await.expect_err("the source is outside the mount");
        assert!(
            matches!(before, AppError::OutsideTheMount { .. }),
            "{before:?}"
        );
        // A read of the records and a cancel read no plan.
        for (read, reading) in reads() {
            let mode = Mode::Runs(read);
            let before = stage::refused_before_the_reach(project, &entry, &secrets_dir, &mode);
            assert!(before.await.is_ok(), "{reading}");
        }

        let steps = steps_of_a_parse_in_the_dev_vm(project, web_entry(None)).await;
        let put = format!(
            "put the file {}/files/motd at {DEBIANS_RUN}/project/files/motd",
            project.display()
        );
        assert!(steps.contains(&put), "{steps:#?}");
    }

    /// A `..` that follows a symlink is refused by the worker by every way
    /// in, so a run that reads the mount is refused for it before its VM
    /// is booted too, with the plan error a check gives.
    // Rests on a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dot_dot_after_a_symlink_ends_a_dev_run_that_reads_the_mount_with_the_plan_error_a_check_gives_and_the_way_takes_no_step()
     {
        let project = scratch_project(&[
            ("plans/web.lusid", &sourcing("./linked/../motd")),
            ("plans/motd", "hello\n"),
            ("shared/real/keep", ""),
        ]);
        link_in(project.path(), "plans/linked", "../shared/real");
        let entry = local_entry(None);
        let secrets_dir = project.path().join("secrets");
        let options = check::check_options(project.path(), &entry, &secrets_dir).unwrap();
        let checked = lusid_apply::check(options)
            .await
            .expect_err("a check calls the plan a mistake");

        let session = clean_session(Some(0));
        let steps = session.steps();
        let dev = parse_in_the_dev_vm(config_of(project.path(), entry), session).await;

        match dev {
            Err(AppError::PlanRefused { error }) => assert_eq!(*error, checked),
            other => panic!("the dev way was not refused: {other:?}"),
        }
        assert_eq!(steps.taken(), [] as [String; 0], "the dev way's steps");
    }

    /// The refusal of a path in a nested plan stops the run too, and is
    /// placed in that plan's file.
    // Rests on a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dot_dot_after_a_symlink_in_a_nested_plan_ends_a_staged_run_as_one_in_the_machine_s_plan_does()
     {
        let project = scratch_project(&[
            ("plans/web.lusid", &calling("./inner/call.lusid")),
            ("plans/inner/call.lusid", &sourcing("./linked/../motd")),
            ("plans/inner/motd", "hello\n"),
            ("shared/real/keep", ""),
        ]);
        link_in(project.path(), "plans/inner/linked", "../../shared/real");

        let refused = a_staged_run_ends_with_the_plan_error_a_check_gives_and_puts_nothing(
            project.path(),
            web_entry(None),
        )
        .await;

        let lusid_apply_stdio::RunErrorKind::Plan { file, .. } = &refused.kind else {
            panic!("a plan error: {refused:?}");
        };
        assert_eq!(file, "plans/inner/call.lusid");
    }

    /// Only a `..` that follows a symlink stops a run before it is staged.
    /// Any other mistake a check finds is the worker's to say, which reads
    /// the same plan with the same `system` and ends with it: here a read
    /// of `system.user` where the entry declares no user.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_plan_a_check_calls_a_mistake_for_another_cause_is_still_staged_and_started() {
        let web = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "home"
    params:
      state: "present"
      path: system.user.home + "/.config"
"#;
        let project = scratch_project(&[("plans/web.lusid", web)]);
        let entry = web_entry(None);
        let secrets_dir = project.path().join("secrets");
        let options = check::check_options(project.path(), &entry, &secrets_dir).unwrap();
        let checked = lusid_apply::check(options).await;
        assert!(checked.is_err(), "a check calls the plan a mistake");

        let staged_and_started = |steps: Vec<String>, label: &str| {
            let plans = project.path().join("plans");
            let put = format!("put the directory {} at ", plans.display());
            assert!(
                steps.iter().any(|step| step.starts_with(&put)),
                "`{label}` staged the plan file's directory: {steps:#?}"
            );
            assert!(
                steps.iter().any(|step| step.starts_with("start ")),
                "`{label}` started its worker: {steps:#?}"
            );
        };

        let session = clean_session(Some(0));
        let steps = session.steps();
        parse_in_the_dev_vm(config_of(project.path(), entry.clone()), session)
            .await
            .expect("the run in the dev VM went on");
        staged_and_started(steps.taken(), "parse web --dev");

        let session = clean_session(Some(0));
        let steps = session.steps();
        let beside = stage::read_beside(project.path(), &entry, &secrets_dir, &Mode::Parse)
            .await
            .expect("the read stops no run");
        let job = Job {
            root: project.path(),
            plan: entry.plan.clone(),
            beside,
            mode: Mode::Parse,
            ..job()
        };
        let remote = remote_as("root");
        run_within_budget(remote_way(session, job, &remote, Vec::new()), "parse web")
            .await
            .expect("the run over SSH went on");
        staged_and_started(steps.taken(), "parse web");
    }

    /// The copy of a directory leaves out each symlink inside it, so what
    /// a plan reads through one is staged for itself, at the place the
    /// plan's text gives it.
    // Rests on a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_nested_plan_and_a_host_path_source_reached_through_a_symlink_inside_the_plan_file_s_directory_are_read_by_a_staged_run()
     {
        let web = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "./ext/tools.lusid"
    id: "tools"
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: "./ext/motd"
      path: "/etc/motd"
  - module: "@resource/directory"
    id: "site"
    params:
      state: "sourced"
      source: "./ext/site"
      path: "/srv/site"
  - module: "@resource/file"
    id: "banner"
    params:
      state: "sourced"
      source: "./banner"
      path: "/etc/banner"
"#;
        let project = scratch_project(&[
            ("plans/web.lusid", web),
            ("shared/tools.lusid", TOOLS_PLAN),
            ("shared/motd", "hello\n"),
            ("shared/site/index.html", "<p>hello</p>\n"),
            ("shared/banner", "welcome\n"),
        ]);
        link_in(project.path(), "plans/ext", "../shared");
        // A source that is itself a symlink.
        link_in(project.path(), "plans/banner", "../shared/banner");

        a_staged_run_reads_what_a_check_calls_sound(project.path(), web_entry(None)).await;
    }

    // Rests on a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_machine_s_plan_file_that_is_a_symlink_is_read_by_a_staged_run() {
        let project = scratch_project(&[("shared/web.lusid", TOOLS_PLAN), ("plans/keep", "")]);
        link_in(project.path(), "plans/web.lusid", "../shared/web.lusid");

        a_staged_run_reads_what_a_check_calls_sound(project.path(), web_entry(None)).await;
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_start_the_worker_in_its_preview_mode_as_the_local_way_does()
    {
        let job = Job {
            mode: Mode::Preview {
                selection: Vec::new(),
                answers: false,
            },
            ..job()
        };

        // The local way hands `Job::command` the worker and the project
        // where they are, and its own arguments for the secrets, left out
        // here.
        let local = job
            .command("lusid-apply", "/project", Vec::new(), None, None)
            .unwrap();
        assert_eq!(
            local.shell_line(),
            format!(
                "lusid-apply --root /project --plan /project/plans/web.lusid --log info {SYSTEM} --set web \
                 --preview"
            )
        );

        // A preview's stream: the change set, on the line before the final
        // event.
        let change_set = serde_json::to_string(&ChangeSet::new(Vec::new(), Vec::new())).unwrap();
        let stream = format!(
            "{}\n\
             {{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"ChangeSet\":{change_set}}}}}\n\
             {{\"seq\":2,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"RunEnded\":{{\"Succeeded\":{{\"had_changes\":false}}}}}}}}\n",
            version_line(STREAM_VERSION)
        );
        let starts = [
            (
                "preview web --dev",
                format!(
                    "start /home/debian/lusid-apply --root {DEV_RUN}/project \
                     --plan {DEV_RUN}/project/plans/web.lusid --log info {SYSTEM} --set web --preview \
                     --stage-of debian --staged t --carry-on"
                ),
            ),
            (
                "preview web",
                format!(
                    "start /var/lib/lusid/lusid-apply --root {ROOTS_RUN}/project \
                     --plan {ROOTS_RUN}/project/plans/web.lusid --log info {SYSTEM} --set web --preview \
                     --stage-of root --staged t --carry-on"
                ),
            ),
        ];
        for (label, start) in starts {
            let session = StandIn::new(&stream, WorkerEnd::Channel(Some(0)));
            let steps = session.steps();
            let mut written = Vec::new();

            run_over(label, session, Renderer::Json(&mut written))
                .await
                .unwrap();

            // The worker is started once, in its preview mode, and under
            // `--json` its stream, the change set in it, is passed on as
            // it is.
            let started: Vec<String> = steps
                .taken()
                .into_iter()
                .filter(|step| step.starts_with("start "))
                .collect();
            assert_eq!(started, [start], "{label}");
            assert_eq!(String::from_utf8_lossy(&written), stream, "{label}");
        }
    }

    /// The plan file's name as a worker started by `line` works it out:
    /// its `--plan` within its `--root`.
    fn name_the_worker_is_handed(line: &str) -> String {
        let words = shell_words::split(line).expect("the line splits into words");
        let after = |flag: &str| {
            let at = words.iter().position(|word| word == flag);
            let at = at.unwrap_or_else(|| panic!("{flag} is in {line:?}"));
            PathBuf::from(&words[at + 1])
        };
        let (root, plan) = (after("--root"), after("--plan"));
        let name = plan
            .strip_prefix(&root)
            .unwrap_or_else(|_| panic!("the plan is in the root: {line:?}"));
        name.to_string_lossy().into_owned()
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_each_hand_the_worker_what_names_the_plan_file_as_the_local_way_does()
     {
        // The local way hands `Job::command` the project where it is.
        let local = job()
            .command("lusid-apply", "/project", Vec::new(), None, None)
            .unwrap();
        assert_eq!(
            name_the_worker_is_handed(&local.shell_line()),
            "plans/web.lusid"
        );

        // The dev and the remote way stage the plan's directory at its
        // place in a project directory of their machine, and hand the
        // worker that directory: the plan file has the same name there.
        let staged = [
            ("parse web --dev", format!("{DEV_RUN}/project")),
            ("parse web", format!("{ROOTS_RUN}/project")),
        ];
        for (label, project) in staged {
            let session = clean_session(Some(0));
            let steps = session.steps();
            run_over(label, session, PLAIN).await.unwrap();
            let steps = steps.taken();

            let put = format!("put the directory /project/plans at {project}/plans");
            assert!(steps.contains(&put), "{label}: {steps:?}");
            let started: Vec<&String> = steps
                .iter()
                .filter(|step| step.starts_with("start "))
                .collect();
            assert_eq!(started.len(), 1, "{label}: {steps:?}");
            assert!(
                started[0].contains(&format!("--root {project} ")),
                "{label}: {steps:?}"
            );
            assert_eq!(
                name_the_worker_is_handed(started[0]),
                "plans/web.lusid",
                "{label}"
            );
        }
    }

    /// One entry's plan reads one `system` wherever its worker runs: each
    /// way in hands the worker the same word, what the entry declares,
    /// and the plan read with what each line hands gives what a check of
    /// the entry gives. The plan sources a file named for every fact, so
    /// what it reads says what it was handed.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn one_plan_read_through_the_local_the_dev_and_the_remote_way_s_worker_line_for_one_entry_gives_one_tree()
     {
        let web = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "facts"
    params:
      state: "sourced"
      source: "./" + system.hostname + "." + system.arch + "." + system.os.linux + "." + system.user.name + "." + system.user.primary_group
      path: system.user.home + "/facts"
"#;
        let facts = "plans/web-a.x86-64.debian.deploy.www-data";
        let project = scratch_project(&[("plans/web.lusid", web), (facts, "facts\n")]);
        let project = project.path();
        let mut entry = web_entry(None);
        entry.machine.user = Some(lusid_system::User {
            name: "deploy".to_owned(),
            home: PathBuf::from("/srv/deploy"),
            primary_group: Some("www-data".to_owned()),
        });
        let secrets_dir = project.join("secrets");
        let job = || Job {
            root: project,
            system: check::declared_system(&entry.machine),
            mode: Mode::Parse,
            ..job()
        };

        // The local way hands `Job::command` the project where it is.
        let local = job()
            .command(
                "lusid-apply",
                &project.to_string_lossy(),
                Vec::new(),
                None,
                None,
            )
            .unwrap()
            .shell_line();
        let started = |steps: Vec<String>| {
            let mut started = steps.into_iter().filter(|step| step.starts_with("start "));
            started.next().expect("the way started its worker")
        };
        let session = clean_session(Some(0));
        let steps = session.steps();
        parse_in_the_dev_vm(config_of(project, entry.clone()), session)
            .await
            .expect("the run in the dev VM went on");
        let dev = started(steps.taken());
        let session = clean_session(Some(0));
        let steps = session.steps();
        let remote = remote_as("root");
        run_within_budget(remote_way(session, job(), &remote, Vec::new()), "parse web")
            .await
            .expect("the run over SSH went on");
        let remote = started(steps.taken());

        // What a worker started by `line` reads the plan to, with the
        // `system` the line hands it.
        let read_as = async |line: &str| {
            let words = shell_words::split(line).expect("the line splits into words");
            let at = words.iter().position(|word| word == "--system");
            let at = at.unwrap_or_else(|| panic!("--system is in {line:?}"));
            let system: lusid_system::System =
                serde_json::from_str(&words[at + 1]).expect("the word is a system");
            let options = || lusid_apply::CheckOptions {
                system: system.clone(),
                ..check::check_options(project, &entry, &secrets_dir).unwrap()
            };
            let sound = lusid_apply::check(options())
                .await
                .expect("the plan is sound");
            let reads = lusid_apply::reads(options())
                .await
                .expect("the plan is sound");
            (words[at + 1].clone(), sound, reads)
        };
        let by_local = read_as(&local).await;
        assert_eq!(read_as(&dev).await, by_local, "the dev way: {dev}");
        assert_eq!(read_as(&remote).await, by_local, "the remote way: {remote}");

        // And it is the entry's declared facts that were read, user
        // included, which is what a check of the entry reads.
        let (_, _, reads) = by_local;
        let sources: Vec<&Path> = reads.sources.iter().map(|source| source.path()).collect();
        assert_eq!(sources, [project.join(facts)]);
        let checked = check::check_options(project, &entry, &secrets_dir).unwrap();
        assert_eq!(lusid_apply::reads(checked).await.as_ref(), Ok(&reads));
    }

    /// A preview and an apply under `--yes` ask about no change, and may
    /// each ask for the password `sudo` wants. So their worker is told
    /// that whoever started it answers wherever the renderer does, which
    /// the terminal UI alone does, and is not told so by any other.
    #[test]
    fn a_preview_s_worker_and_an_apply_s_under_yes_are_started_with_answers_where_the_renderer_answers_and_without_it_where_it_does_not()
     {
        let line = |mode: Mode| {
            let job = Job { mode, ..job() };
            let command = job
                .command("lusid-apply", "/project", Vec::new(), None, None)
                .unwrap();
            command.shell_line()
        };
        let renderers = [
            (Renderer::pick(false, false, true), true),
            (Renderer::pick(false, false, false), false),
            (Renderer::pick(false, true, true), false),
            (Renderer::pick(true, false, true), false),
        ];
        for (renderer, answers) in renderers {
            assert_eq!(renderer.answers(), answers);

            let preview = line(preview_of(Vec::new(), renderer.answers()));
            let apply = match approval(None, true, false, renderer.answers(), Vec::new()) {
                Ok(ApplyFlow::Start(approval)) => line(Mode::Apply { approval }),
                _ => panic!("`--yes` starts an apply"),
            };
            let (preview_ends, apply_ends) = match answers {
                true => (" --preview --answers", " --yes --answers"),
                false => (" --set web --preview", " --set web --yes"),
            };
            assert!(preview.ends_with(preview_ends), "{preview}");
            assert!(apply.ends_with(apply_ends), "{apply}");
        }
    }

    // Rests on `/` between the parts of a path of the worker's machine, which
    // `lusid` joins by this build's own rule (the `Note(cc)` at
    // `Job::command`): a build for Windows joins them with `\`.
    #[cfg(unix)]
    #[test]
    fn a_job_s_mode_is_the_worker_s_flag_and_the_run_s_verb() {
        // The mode, then the worker's arguments after its log level, then
        // what a renderer calls the run.
        let apply = |approval| Mode::Apply { approval };
        let whole = Vec::new;
        let cases = [
            // An apply that is asked before each epoch is answered by
            // whoever started its worker, so the worker is told so.
            (
                apply(Approval::Asked { selection: whole() }),
                " --answers",
                "apply web",
            ),
            (
                apply(Approval::Yes {
                    selection: whole(),
                    answers: false,
                }),
                " --yes",
                "apply web",
            ),
            (Mode::Parse, " --parse-only", "parse web"),
            (
                Mode::Preview {
                    selection: Vec::new(),
                    answers: false,
                },
                " --preview",
                "preview web",
            ),
        ];
        for (mode, flag, label) in cases {
            let job = Job { mode, ..job() };
            let command = job
                .command("lusid-apply", "/project", Vec::new(), None, None)
                .unwrap();
            assert_eq!(
                command.shell_line(),
                format!(
                    "lusid-apply --root /project --plan /project/plans/web.lusid --log info {SYSTEM} --set web{flag}"
                ),
                "{:?}",
                job.mode
            );
            assert_eq!(job.label("web", false), label, "{:?}", job.mode);
            assert_eq!(
                job.label("web", true),
                format!("{label} --dev"),
                "{:?}",
                job.mode
            );
            // A run held to no change set has no file for a way to stage.
            assert_eq!(job.change_set_file().unwrap(), None, "{:?}", job.mode);
        }
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_line_each_way_in_builds_for_a_run_carries_the_set_its_entry_names() {
        // A name of the entry's own, so the line is seen to carry what the
        // entry wrote, and no name a way or a test job holds.
        let project = scratch_project(&[("plans/web.lusid", TOOLS_PLAN)]);
        let project = project.path();
        let mut entry = web_entry(None);
        entry.set = "wormfarm-nas".parse().expect("the test's set is a name");
        let job = |mode| Job {
            root: project,
            set: entry.set.clone(),
            mode,
            ..job()
        };
        // The word after `--set` on `line`, which holds it once.
        let set_of = |line: &str| {
            let words = shell_words::split(line).expect("the line splits into words");
            let at: Vec<usize> = (0..words.len())
                .filter(|&at| words[at] == "--set")
                .collect();
            assert_eq!(at.len(), 1, "--set is in {line:?} once");
            words[at[0] + 1].clone()
        };
        let started = |steps: Vec<String>| {
            let mut started = steps.into_iter().filter(|step| step.starts_with("start "));
            started.next().expect("the way started its worker")
        };

        // The local way hands `Job::command` the project where it is, for
        // a run of each mode.
        let approve = |approval| Mode::Apply { approval };
        let modes = [
            approve(Approval::Asked {
                selection: Vec::new(),
            }),
            approve(Approval::Yes {
                selection: Vec::new(),
                answers: false,
            }),
            Mode::Preview {
                selection: Vec::new(),
                answers: false,
            },
            Mode::Parse,
        ];
        for mode in modes {
            let line = job(mode)
                .command(
                    "lusid-apply",
                    &project.to_string_lossy(),
                    Vec::new(),
                    None,
                    None,
                )
                .unwrap()
                .shell_line();
            assert_eq!(set_of(&line), "wormfarm-nas", "the local way: {line}");
        }

        // The dev way builds its job from the entry in the config.
        let session = clean_session(Some(0));
        let steps = session.steps();
        parse_in_the_dev_vm(config_of(project, entry.clone()), session)
            .await
            .expect("the run in the dev VM went on");
        let dev = started(steps.taken());
        assert_eq!(set_of(&dev), "wormfarm-nas", "the dev way: {dev}");

        // The remote way.
        let session = clean_session(Some(0));
        let steps = session.steps();
        let remote = remote_as("root");
        run_within_budget(
            remote_way(session, job(Mode::Parse), &remote, Vec::new()),
            "parse web",
        )
        .await
        .expect("the run over SSH went on");
        let remote = started(steps.taken());
        assert_eq!(set_of(&remote), "wormfarm-nas", "the remote way: {remote}");

        // A read of the records is no run, and is told no set.
        let read = job(Mode::Runs(Read::List))
            .command("lusid-apply", "", Vec::new(), None, None)
            .unwrap()
            .shell_line();
        assert!(!read.contains("--set"), "{read}");
    }

    /// The worker of each way in is handed what its machine's entry says
    /// of the machine's list, by its line: that the machine is listed,
    /// and the kinds the entry takes. The way into a root is held to the
    /// same in its own module. An entry that says neither hands its
    /// worker neither word, and neither does a read of the records.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_worker_of_each_way_in_is_handed_what_the_entry_says_of_the_list_by_its_line() {
        let project = scratch_project(&[("plans/web.lusid", TOOLS_PLAN)]);
        let project = project.path();
        let kinds = r#"[{"key":"file:/etc/caddy/Caddyfile","change":"modified"}]"#;
        let mut entry = web_entry(None);
        entry.list = lusid_apply::EntryList::told(true, Some(kinds)).expect("the kinds read");
        let job = |mode| Job {
            root: project,
            list: entry.list.clone(),
            mode,
            ..job()
        };
        // What `line` says of the list: `--listed` once, and the word
        // after `--kinds`, which holds it once.
        let said = |line: &str| {
            let words = shell_words::split(line).expect("the line splits into words");
            let listed = words.iter().filter(|word| *word == "--listed").count();
            let at: Vec<usize> = (0..words.len())
                .filter(|&at| words[at] == "--kinds")
                .collect();
            assert_eq!((listed, at.len()), (1, 1), "both are in {line:?} once");
            words[at[0] + 1].clone()
        };
        let started = |steps: Vec<String>| {
            let mut started = steps.into_iter().filter(|step| step.starts_with("start "));
            started.next().expect("the way started its worker")
        };

        // The local way, for a run of each mode.
        let approve = |approval| Mode::Apply { approval };
        let modes = [
            approve(Approval::Asked {
                selection: Vec::new(),
            }),
            approve(Approval::Yes {
                selection: Vec::new(),
                answers: false,
            }),
            Mode::Preview {
                selection: Vec::new(),
                answers: false,
            },
            Mode::WriteLock { answers: false },
            Mode::Parse,
        ];
        for mode in modes {
            let line = job(mode)
                .command(
                    "lusid-apply",
                    &project.to_string_lossy(),
                    Vec::new(),
                    None,
                    None,
                )
                .unwrap()
                .shell_line();
            assert_eq!(said(&line), kinds, "the local way: {line}");
        }

        // The dev way builds its job from the entry in the config.
        let session = clean_session(Some(0));
        let steps = session.steps();
        parse_in_the_dev_vm(config_of(project, entry.clone()), session)
            .await
            .expect("the run in the dev VM went on");
        let dev = started(steps.taken());
        assert_eq!(said(&dev), kinds, "the dev way: {dev}");

        // The remote way.
        let session = clean_session(Some(0));
        let steps = session.steps();
        let remote = remote_as("root");
        run_within_budget(
            remote_way(session, job(Mode::Parse), &remote, Vec::new()),
            "parse web",
        )
        .await
        .expect("the run over SSH went on");
        let remote = started(steps.taken());
        assert_eq!(said(&remote), kinds, "the remote way: {remote}");

        // An entry that says neither hands its worker neither word, and
        // a read of the records is told nothing of a list.
        let neither = Job {
            list: lusid_apply::EntryList::default(),
            ..job(Mode::Parse)
        };
        let line = neither
            .command("lusid-apply", "/project", Vec::new(), None, None)
            .unwrap()
            .shell_line();
        assert!(!line.contains("--listed"), "{line}");
        assert!(!line.contains("--kinds"), "{line}");
        let read = job(Mode::Runs(Read::List))
            .command("lusid-apply", "", Vec::new(), None, None)
            .unwrap()
            .shell_line();
        assert!(!read.contains("--listed"), "{read}");
        assert!(!read.contains("--kinds"), "{read}");
    }

    /// A lock that holds one package, as a test's project holds it.
    const WEB_LOCK: &str = r#"version = 1

[[package]]
name = "curl"
version = "8.14.1-2"
arch = "amd64"
sha256 = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
"#;

    /// The worker of a locked machine is handed its lock by each way in:
    /// its line names the lock file at its place in the project on the
    /// worker's machine, and a way that stages the plan stages the file
    /// there. The way into a root is held to the same in its own module.
    /// A machine whose entry names no lock is told none, and neither is
    /// a read of the records.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_worker_of_each_way_in_is_handed_the_lock_by_its_line_and_what_it_stages() {
        let project = scratch_project(&[
            ("plans/web.lusid", TOOLS_PLAN),
            ("locks/web.lock", WEB_LOCK),
        ]);
        let project = project.path();
        let mut entry = web_entry(None);
        entry.lock = Some(PathBuf::from("locks/web.lock"));
        let job = |mode| Job {
            root: project,
            lock: entry.lock.clone(),
            mode,
            ..job()
        };
        // The word after `--lock` on `line`, which holds it once.
        let lock_of = |line: &str| {
            let words = shell_words::split(line).expect("the line splits into words");
            let at: Vec<usize> = (0..words.len())
                .filter(|&at| words[at] == "--lock")
                .collect();
            assert_eq!(at.len(), 1, "--lock is in {line:?} once");
            words[at[0] + 1].clone()
        };
        let started = |steps: &[String]| {
            let mut started = steps.iter().filter(|step| step.starts_with("start "));
            started.next().expect("the way started its worker").clone()
        };
        let here = project.join("locks/web.lock");
        // Where a way staged the lock file, by the step that put it.
        let staged_at = |steps: &[String]| {
            let put = format!("put the file {} at ", here.display());
            let mut staged = steps.iter().filter_map(|step| step.strip_prefix(&put));
            staged.next().map(str::to_owned)
        };

        // The local way's worker reads the project where it stands.
        let preview = Mode::Preview {
            selection: Vec::new(),
            answers: false,
        };
        for mode in [preview, Mode::Parse] {
            let line = job(mode)
                .command(
                    "lusid-apply",
                    &project.to_string_lossy(),
                    Vec::new(),
                    None,
                    None,
                )
                .unwrap()
                .shell_line();
            assert_eq!(Path::new(&lock_of(&line)), here, "the local way: {line}");
        }

        // The dev way builds its job from the entry in the config, and
        // the remote way stages the project: each puts the file where its
        // line says.
        let session = clean_session(Some(0));
        let steps = session.steps();
        parse_in_the_dev_vm(config_of(project, entry.clone()), session)
            .await
            .expect("the run in the dev VM went on");
        let dev = steps.taken();
        let told = lock_of(&started(&dev));
        assert!(told.ends_with("/locks/web.lock"), "the dev way: {dev:?}");
        assert_eq!(staged_at(&dev), Some(told), "the dev way: {dev:?}");

        let session = clean_session(Some(0));
        let steps = session.steps();
        let remote = remote_as("root");
        run_within_budget(
            remote_way(session, job(Mode::Parse), &remote, Vec::new()),
            "parse web",
        )
        .await
        .expect("the run over SSH went on");
        let remote = steps.taken();
        let told = lock_of(&started(&remote));
        assert!(
            told.ends_with("/locks/web.lock"),
            "the remote way: {remote:?}"
        );
        assert_eq!(staged_at(&remote), Some(told), "the remote way: {remote:?}");

        // A machine that floats is told no lock, and a read of the
        // records none either.
        let floats = Job {
            lock: None,
            ..job(Mode::Parse)
        };
        let line = floats
            .command("lusid-apply", "/project", Vec::new(), None, None)
            .unwrap()
            .shell_line();
        assert!(!line.contains("--lock"), "{line}");
        assert_eq!(
            floats.staged("/project").len(),
            1,
            "the plan's directory alone"
        );
        let read = job(Mode::Runs(Read::List))
            .command("lusid-apply", "", Vec::new(), None, None)
            .unwrap()
            .shell_line();
        assert!(!read.contains("--lock"), "{read}");
    }

    /// The lock a run hands its worker is read first, on the operator's
    /// machine: one that is not there, or is no lock, is refused by the
    /// file's name, and a read of the records reads none.
    #[test]
    fn a_lock_that_is_missing_or_is_no_lock_is_refused_by_name_before_a_job_is_made() {
        let project = scratch_project(&[
            ("locks/web.lock", WEB_LOCK),
            ("locks/bad.lock", "packages: [curl]"),
        ]);
        let project = project.path();
        let held =
            |lock: &str, mode: Mode| reach::held_lock(project, Some(PathBuf::from(lock)), &mode);

        assert_eq!(
            held("locks/web.lock", Mode::Parse).expect("the lock reads"),
            Some(PathBuf::from("locks/web.lock"))
        );
        assert_eq!(reach::held_lock(project, None, &Mode::Parse).unwrap(), None);
        let missing = held("locks/gone.lock", Mode::Parse).expect_err("the file is not there");
        assert!(
            missing.to_string().contains("locks/gone.lock is not there"),
            "{missing}"
        );
        let bad = held("locks/bad.lock", Mode::Parse).expect_err("the file is no lock");
        assert!(
            bad.to_string().contains("locks/bad.lock is no lock"),
            "{bad}"
        );
        let read = Mode::Runs(Read::List);
        assert_eq!(held("locks/gone.lock", read).unwrap(), None);
    }

    /// A run's name, as a `runs` is given one.
    fn run_name() -> RunName {
        "20261206-023643-123-apply"
            .parse()
            .expect("the test's name is one")
    }

    /// The reads of a machine's records, each with the worker's arguments
    /// for it after the log level: the listing, one run's record, that run
    /// followed, followed from a point, followed by a front end that
    /// answers its asks, and a part of it from a point, and a cancel of
    /// that run.
    fn reads() -> [(Read, String); 7] {
        let show = |from, follow, answers| Read::Show {
            run: run_name(),
            from,
            within: None,
            follow,
            answers,
        };
        let shown = format!("--show-run {}", run_name());
        [
            (Read::List, "--list-runs".to_owned()),
            (show(0, false, false), shown.clone()),
            (show(0, true, false), format!("{shown} --follow")),
            (show(7, true, false), format!("{shown} --follow --from 7")),
            (show(0, true, true), format!("{shown} --follow --answers")),
            (
                Read::Show {
                    run: run_name(),
                    from: 7,
                    within: Some(65536),
                    follow: false,
                    answers: false,
                },
                format!("{shown} --from 7 --within 65536"),
            ),
            (
                Read::Cancel { run: run_name() },
                format!("--cancel-run {}", run_name()),
            ),
        ]
    }

    /// The secrets of a way that must forward none: a test that awaits
    /// them fails.
    fn no_secrets_are_asked_for<'a, Secrets>() -> Forwarding<'a, Secrets> {
        Box::pin(async { panic!("the project's secrets were asked for") })
    }

    /// Start a worker by `way` and keep what it wrote, as the listing of a
    /// machine's runs is kept. Fails the test where the run hangs.
    async fn kept_of<W: Way>(way: W, label: &str) -> Vec<u8> {
        let mut kept = Vec::new();
        let renderer = Renderer::<tokio::io::Sink>::Kept(&mut kept);
        tokio::time::timeout(STAND_IN_BUDGET, run_worker(way, label, renderer, None))
            .await
            .expect("the stand-in worker ended")
            .expect("the stand-in worker ended cleanly");
        kept
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_start_the_worker_in_its_reading_mode_stage_no_plan_and_no_secrets_and_clear_nothing()
     {
        // What a worker in its reading mode writes is no stream.
        const LISTING: &str = "{\"runs\":[]}\n";
        let params: toml::Value = toml::from_str(r#"greeting = "hello""#).unwrap();

        for (read, reading) in reads() {
            let job = Job {
                mode: Mode::Runs(read),
                params: Some(&params),
                ..job()
            };
            assert_eq!(job.label("web", true), "runs web --dev");
            assert_eq!(job.change_set_file().unwrap(), None);

            // The local way hands the worker nothing of the project.
            let local = job
                .command("lusid-apply", "/project", Vec::new(), None, None)
                .unwrap();
            assert_eq!(
                local.shell_line(),
                format!("lusid-apply --log info {reading}")
            );

            // The dev way puts the worker, and stages no plan directory,
            // no key and no secrets.
            let session = StandIn::new(LISTING, WorkerEnd::Channel(Some(0)));
            let steps = session.steps();
            let way = DevWay {
                secrets: no_secrets_are_asked_for(),
                ..dev_way(session, job.clone(), None)
            };
            let kept = kept_of(way, "runs web --dev").await;
            assert_eq!(
                steps.taken(),
                [
                    "run cloud-init status --wait".to_owned(),
                    DEV_PUTS_THE_WORKER[0].to_owned(),
                    DEV_PUTS_THE_WORKER[1].to_owned(),
                    format!("start /home/debian/lusid-apply --log info {reading}"),
                    "the worker ended".to_owned(),
                    "close".to_owned(),
                ],
                "{reading}"
            );
            assert_eq!(kept, LISTING.as_bytes(), "{reading}");

            // The remote way puts the worker, as root and as another user,
            // and makes no directory of a run: a read is none.
            let ways = [
                ("root", BOOTSTRAP_AS_ROOT, ROOT_PUTS_THE_WORKER, ""),
                (
                    "deploy",
                    BOOTSTRAP_AS_DEPLOY,
                    DEPLOY_PUTS_THE_WORKER,
                    "sudo -n ",
                ),
            ];
            for (user, bootstrap, puts_the_worker, sudo) in ways {
                let session = StandIn::new(LISTING, WorkerEnd::Channel(Some(0)));
                let steps = session.steps();
                let remote = remote_as(user);
                let way = RemoteWay {
                    secrets: no_secrets_are_asked_for(),
                    ..remote_way(session, job.clone(), &remote, Vec::new())
                };
                let kept = kept_of(way, "runs web").await;
                assert_eq!(
                    steps.taken(),
                    [
                        bootstrap.to_owned(),
                        puts_the_worker[0].to_owned(),
                        puts_the_worker[1].to_owned(),
                        format!("start {sudo}/var/lib/lusid/lusid-apply --log info {reading}"),
                        "the worker ended".to_owned(),
                        "close".to_owned(),
                    ],
                    "{user}, {reading}"
                );
                assert_eq!(kept, LISTING.as_bytes(), "{user}, {reading}");
            }
        }
    }

    /// The lines a worker that follows a run from the line 3 writes: the
    /// version, then that line and each after it, to the final event.
    fn followed_from_3() -> String {
        format!(
            "{}\n\
             {{\"seq\":3,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"ResourcesStart\":{{}}}}}}\n\
             {{\"seq\":4,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"RunEnded\":{{\"Aborted\":{{\"resource_epoch\":0,\"at\":\"Ask\",\"by\":\"No\"}}}}}}}}\n",
            version_line(STREAM_VERSION)
        )
    }

    /// Follow a run by `way` under `--json` from the line 3, and return
    /// what was passed on and how the run is said to have ended. Fails the
    /// test where the follow hangs.
    async fn followed_by<W: Way>(way: W, label: &str) -> (String, Option<RunEnding>) {
        let mut written = Vec::new();
        let mut ended = None;
        let renderer = Renderer::JsonOfRecord {
            out: &mut written,
            reader: StreamReader::from_point(3),
            ended: &mut ended,
        };
        tokio::time::timeout(STAND_IN_BUDGET, run_worker(way, label, renderer, None))
            .await
            .expect("the stand-in worker ended")
            .expect("the stand-in worker ended cleanly");
        (String::from_utf8(written).unwrap(), ended)
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_follow_a_run_through_the_worker_s_reading_mode_and_stage_no_plan_directory_and_no_secrets()
     {
        let followed = followed_from_3();
        let aborted = Some(RunEnding::Aborted {
            resource_epoch: 0,
            at: AbortedAt::Ask,
            by: AbortedBy::No,
        });
        let job = Job {
            mode: Mode::Runs(Read::Show {
                run: run_name(),
                from: 3,
                within: None,
                follow: true,
                answers: false,
            }),
            ..job()
        };
        let reading = format!("--log info --show-run {} --follow --from 3", run_name());

        // The dev way puts the worker and starts it in its reading mode,
        // and puts no plan directory, no key and no secrets.
        let session = StandIn::new(&followed, WorkerEnd::Channel(Some(0)));
        let steps = session.steps();
        let way = DevWay {
            secrets: no_secrets_are_asked_for(),
            ..dev_way(session, job.clone(), None)
        };
        let (written, ended) = followed_by(way, "runs web --dev").await;
        assert_eq!(
            steps.taken(),
            [
                "run cloud-init status --wait".to_owned(),
                DEV_PUTS_THE_WORKER[0].to_owned(),
                DEV_PUTS_THE_WORKER[1].to_owned(),
                format!("start /home/debian/lusid-apply {reading}"),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
        // Every line the worker wrote is passed on, and the final event
        // says how the run ended.
        assert_eq!(written, followed);
        assert_eq!(ended, aborted);

        // So does the remote way.
        let session = StandIn::new(&followed, WorkerEnd::Channel(Some(0)));
        let steps = session.steps();
        let remote = remote_as("root");
        let way = RemoteWay {
            secrets: no_secrets_are_asked_for(),
            ..remote_way(session, job, &remote, Vec::new())
        };
        let (written, ended) = followed_by(way, "runs web").await;
        assert_eq!(
            steps.taken(),
            [
                BOOTSTRAP_AS_ROOT.to_owned(),
                ROOT_PUTS_THE_WORKER[0].to_owned(),
                ROOT_PUTS_THE_WORKER[1].to_owned(),
                format!("start /var/lib/lusid/lusid-apply {reading}"),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
        assert_eq!(written, followed);
        assert_eq!(ended, aborted);
    }

    #[test]
    fn a_run_that_is_followed_exits_as_it_ended_and_one_with_no_final_event_exits_1_as_a_run_that_did_not_end()
     {
        let followed = |ended| as_the_run_ended("web".to_owned(), run_name(), ended, Ok(()));
        let failed = |kind| RunEnding::Failed {
            error: lusid_apply_stdio::RunError {
                kind,
                message: "it broke".to_owned(),
            },
        };

        for had_changes in [true, false] {
            assert!(followed(Some(RunEnding::Succeeded { had_changes })).is_ok());
        }
        // Each ending that is no success exits as its worker did.
        let cases = [
            (failed(lusid_apply_stdio::RunErrorKind::Dependencies), 1),
            (failed(lusid_apply_stdio::RunErrorKind::Environment), 2),
            (failed(lusid_apply_stdio::RunErrorKind::ChangeSet), 3),
            (
                RunEnding::NeedsApproval {
                    resource_epoch: 0,
                    ask: EpochAsk::Unknown,
                    differences: Vec::new(),
                },
                4,
            ),
            (
                RunEnding::Aborted {
                    resource_epoch: 0,
                    at: AbortedAt::Ask,
                    by: AbortedBy::No,
                },
                130,
            ),
        ];
        for (ending, code) in cases {
            let error = followed(Some(ending.clone())).unwrap_err();
            assert!(
                matches!(&error, AppError::RunDidNotSucceed { code: said, .. } if *said == code),
                "{ending:?}: {error:?}"
            );
            assert_eq!(error.exit_code(), code, "{ending:?}");
        }

        let error = followed(None).unwrap_err();
        assert!(matches!(error, AppError::RunDidNotEnd { .. }), "{error:?}");
        assert_eq!(error.exit_code(), 1);
        assert_eq!(
            error.to_string(),
            format!(
                "the run {} of machine \"web\" did not end: its record holds no final event, \
                 and no worker holds it",
                run_name()
            )
        );
    }

    // Rests on a build for Windows, whose case of the staged file this
    // is.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_change_set_is_staged_as_a_new_file_on_windows_and_never_over_one_that_stands_there()
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("4242-1-0.change-set.json");

        write_private(&path, b"{}").await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");

        // A file that stands there keeps the list it was made with, so it
        // is refused and left as it was.
        let refused = write_private(&path, b"other").await.unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");
    }

    /// What stops a follower's watching, with the record still there to
    /// read, each as the follow's error.
    fn stops_the_watching() -> [AppError; 7] {
        let broken = || std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        [
            AppError::Tui(TuiError::Left),
            AppError::Tui(TuiError::PassStdout(broken())),
            AppError::Tui(TuiError::PassStderr(broken())),
            AppError::Tui(TuiError::Worker(WorkerFailure::NoStatus)),
            AppError::Tui(TuiError::Worker(WorkerFailure::Signaled { signal: 2 })),
            AppError::Tui(TuiError::Worker(WorkerFailure::SignaledUnknown {
                name: "SIG@openssh.com".to_owned(),
            })),
            // Windows's own: a Ctrl-C that ended the reading worker.
            AppError::Tui(TuiError::Worker(WorkerFailure::EndedFromItsConsole)),
        ]
    }

    #[test]
    fn a_follower_that_stops_watching_exits_6_and_names_the_run_whether_or_not_its_worker_was_seen_to_end_and_a_refusal_keeps_its_code()
     {
        let run = run_name();
        let watched = Watched::of("web");
        watched.said_its_name(run.clone());
        watched.started(Some(4242));

        for seen_to_end in [false, true] {
            if seen_to_end {
                watched.seen_to_end();
            }
            for stopped in stops_the_watching() {
                let why = stopped.to_string();
                let left = left_following(Err(stopped), &watched).unwrap_err();

                assert!(matches!(left, AppError::LeftRun(_)), "{why}: {left:?}");
                assert_eq!(left.exit_code(), 6, "{why}");
                let said = left.to_string();
                let names = format!("stopped following the run {run} of web (");
                assert!(said.starts_with(&names), "{why}: {said}");
                let command = format!("`lusid runs web {run}` follows it.");
                assert!(said.ends_with(&command), "{why}: {said}");
            }

            // A refusal is the command's own failure, with its own code
            // and words: a stream `lusid` refuses, and what the worker
            // that read the record refused.
            let refusals = [
                (
                    AppError::Tui(TuiError::Stream(StreamError::NoFinalEvent)),
                    1,
                ),
                (
                    AppError::Tui(TuiError::Worker(WorkerFailure::Exited { code: 2 })),
                    2,
                ),
            ];
            for (refusal, code) in refusals {
                let words = refusal.to_string();
                let refused = left_following(Err(refusal), &watched).unwrap_err();

                assert_eq!(refused.exit_code(), code, "{refused:?}");
                assert_eq!(refused.to_string(), words);
            }
            assert!(left_following(Ok(()), &watched).is_ok());
        }
    }

    #[test]
    fn a_follower_that_has_shown_how_the_run_ended_exits_as_the_run_ended_whatever_stopped_it_after()
     {
        let watched = Watched::of("web");
        watched.said_its_name(run_name());
        let aborted = RunEnding::Aborted {
            resource_epoch: 0,
            at: AbortedAt::Ask,
            by: AbortedBy::No,
        };

        for stopped in stops_the_watching() {
            let left = left_following(Err(stopped), &watched);
            let ended = as_the_run_ended("web".to_owned(), run_name(), Some(aborted.clone()), left);

            assert_eq!(ended.unwrap_err().exit_code(), 130);
        }
        let succeeded = Some(RunEnding::Succeeded { had_changes: true });
        let left = Err(AppError::LeftRun(watched.stopped_following("a signal")));
        assert!(as_the_run_ended("web".to_owned(), run_name(), succeeded, left).is_ok());
    }

    /// A follow over a session, by the dev way and by the remote: what the
    /// follow of `stream` came to where its session closed with `exit`,
    /// and how the run was shown to have ended.
    async fn followed_over_a_session(
        dev: bool,
        stream: &str,
        exit: Option<u32>,
    ) -> Result<(), AppError> {
        let job = Job {
            mode: Mode::Runs(Read::Show {
                run: run_name(),
                from: 3,
                within: None,
                follow: true,
                answers: false,
            }),
            ..job()
        };
        let session = StandIn::new(stream, WorkerEnd::Channel(exit));
        let remote = remote_as("root");
        let mut written = Vec::new();
        let mut shown = None;
        let renderer = Renderer::JsonOfRecord {
            out: &mut written,
            reader: StreamReader::from_point(3),
            ended: &mut shown,
        };
        // Joined by hand, as the tests of `left_or` are: `follow_or_leave`
        // takes the signals that end a process, and this one runs every
        // other test.
        let followed = if dev {
            let way = dev_way(session, job, None);
            let watched = way.watched.clone();
            watched.said_its_name(run_name());
            let followed = run_worker(way, "runs web --dev", renderer, None);
            let followed = tokio::time::timeout(STAND_IN_BUDGET, followed).await;
            left_following(followed.expect("the stand-in worker ended"), &watched)
        } else {
            let way = remote_way(session, job, &remote, Vec::new());
            let watched = way.watched.clone();
            watched.said_its_name(run_name());
            let followed = run_worker(way, "runs web", renderer, None);
            let followed = tokio::time::timeout(STAND_IN_BUDGET, followed).await;
            left_following(followed.expect("the stand-in worker ended"), &watched)
        };
        as_the_run_ended("web".to_owned(), run_name(), shown, followed)
    }

    /// A lost connection closes the session with no exit status of the
    /// worker that read the record. The run's end can be read by coming
    /// back, so the follower has left the run, and says so.
    #[tokio::test]
    async fn a_follow_whose_session_ends_before_a_final_event_with_no_exit_status_of_its_worker_exits_6_and_one_that_ends_after_it_exits_as_the_run_ended()
     {
        let whole = followed_from_3();
        // The same lines, short of the final event.
        let cut = whole.rsplitn(3, '\n').nth(2).unwrap().to_owned() + "\n";
        assert!(!cut.contains("RunEnded") && cut.contains("ResourcesStart"));

        for dev in [false, true] {
            let left = followed_over_a_session(dev, &cut, None).await.unwrap_err();
            assert_eq!(left.exit_code(), 6, "dev {dev}: {left:?}");
            let machine = if dev { "web --dev" } else { "web" };
            assert_eq!(
                left.to_string(),
                format!(
                    "stopped following the run {run} of {machine} (the session to its machine \
                     closed with no word of how the worker that read it ended): how the run ended \
                     was not read here. `lusid runs {machine} {run}` follows it.",
                    run = run_name()
                )
            );

            // The final event was passed on before the session closed: the
            // follower has shown how the run ended, and exits so.
            let ended = followed_over_a_session(dev, &whole, None).await;
            assert_eq!(ended.unwrap_err().exit_code(), 130, "dev {dev}");
            // A read that its worker ended cleanly, with no final event,
            // is a run that did not end, and no run that was left.
            let did_not_end = followed_over_a_session(dev, &cut, Some(0)).await;
            let did_not_end = did_not_end.unwrap_err();
            assert!(
                matches!(did_not_end, AppError::RunDidNotEnd { .. }),
                "dev {dev}: {did_not_end:?}"
            );
        }
    }

    #[test]
    fn runs_takes_a_point_only_with_a_run_and_under_json() {
        let runs =
            |words: &[&str]| Cli::try_parse_from([&["lusid", "runs", "web"], words].concat());
        let run = run_name().to_string();

        let read = runs(&[&run, "--json", "--from", "7"]).expect("the line reads");
        let Cmd::Runs { from, json, .. } = read.command else {
            panic!("a runs");
        };
        assert_eq!((from, json), (Some(7), true));

        // The plain log is made of the stream from its start, and a
        // listing has no line to start at.
        for words in [
            &[&run, "--from", "7"][..],
            &["--json", "--from", "7"],
            &["--from", "7"],
        ] {
            let refused = runs(words).expect_err("the line is refused");
            assert_eq!(
                refused.kind(),
                clap::error::ErrorKind::MissingRequiredArgument,
                "{words:?}"
            );
        }
        // A point is a number, and no other text.
        for point in ["-1", "seven", ""] {
            assert!(
                runs(&[&run, "--json", "--from", point]).is_err(),
                "{point:?}"
            );
        }
    }

    /// The path the worker of `steps` is started from: the program of its
    /// one `start` step, past the `sudo -n` a user other than root starts
    /// it under.
    fn started_from(steps: &[String]) -> String {
        let started: Vec<&str> = steps
            .iter()
            .filter_map(|step| step.strip_prefix("start "))
            .collect();
        assert_eq!(started.len(), 1, "one worker is started: {steps:?}");
        let words = shell_words::split(started[0]).expect("the line splits into words");
        let program = match &words[..] {
            [sudo, n, program, ..] if sudo == "sudo" && n == "-n" => program,
            [program, ..] => program,
            [] => panic!("the start names a program: {steps:?}"),
        };
        program.clone()
    }

    /// Whether `step` writes to `path` itself, or over it: a `put` at it
    /// or at a directory above it, or a command that names it any way but
    /// as what a file beside it is renamed to.
    fn writes_in_place(step: &str, path: &str) -> bool {
        if let Some(put) = step.strip_prefix("put ") {
            let (_, at) = put.rsplit_once(" at ").expect("a put says where");
            let at = at
                .split(", mode ")
                .next()
                .expect("a split has a first part");
            return at == path || path.starts_with(&format!("{at}/"));
        }
        let Some(command) = step.strip_prefix("run ") else {
            return false;
        };
        command.split(" && ").any(|clause| {
            let words = shell_words::split(clause).expect("the clause splits into words");
            let words: &[String] = match &words[..] {
                [sudo, n, rest @ ..] if sudo == "sudo" && n == "-n" => rest,
                words => words,
            };
            let renames_onto_it = matches!(
                words,
                [mv, f, from, to] if mv == "mv" && f == "-f" && from != path && to == path
            );
            words.iter().any(|word| word == path) && !renames_onto_it
        })
    }

    /// Every mode a way is started in: the three runs, then each read of
    /// the records.
    fn every_mode() -> Vec<Mode> {
        let mut modes = vec![
            job().mode,
            Mode::Parse,
            Mode::Preview {
                selection: Vec::new(),
                answers: false,
            },
        ];
        modes.extend(reads().into_iter().map(|(read, _)| Mode::Runs(read)));
        modes
    }

    /// The worker of a run owns it by every way in: it is told to carry
    /// on, as the local way tells its own, and what was staged for it. A
    /// read of the records is no run, and is told neither.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_start_the_worker_of_a_run_to_own_it_as_the_local_way_does_and_the_worker_of_a_read_not()
     {
        // How the local way starts the worker of a run: the job's command,
        // told to carry on.
        let local = job()
            .command("lusid-apply", "/project", Vec::new(), None, None)
            .unwrap()
            .carrying_on();
        assert!(local.shell_line().ends_with(" --yes --carry-on"));
        let entry = web_entry(None);

        for user in ["the dev VM's user", "root in the dev VM", "root", "deploy"] {
            for mode in every_mode() {
                let case = format!("{user}, {mode:?}");
                let reads = mode.reads_the_records();
                let job = Job { mode, ..job() };
                let session = clean_session(Some(0));
                let steps = session.steps();
                let run = if user == "the dev VM's user" {
                    kept_of(dev_way(session, job, None), "web --dev").await;
                    DEV_RUN
                } else if user == "root in the dev VM" {
                    kept_of(dev_way_of(session, job, &entry.machine, None), "web --dev").await;
                    DEBIANS_RUN
                } else {
                    let remote = remote_as(user);
                    kept_of(remote_way(session, job, &remote, sealed_secret()), "web").await;
                    if user == "root" {
                        ROOTS_RUN
                    } else {
                        DEPLOYS_RUN
                    }
                };
                let steps = steps.taken();
                let line = steps.iter().find_map(|step| step.strip_prefix("start "));
                let line = line.unwrap_or_else(|| panic!("{case}: {steps:?}"));

                let holds = steps.iter().filter(|step| step.starts_with("hold "));
                if reads {
                    assert!(!line.contains("--carry-on"), "{case}: {line}");
                    assert!(!line.contains("--staged"), "{case}: {line}");
                    assert!(!steps.iter().any(|step| step.contains(run)), "{case}");
                    assert_eq!(holds.count(), 0, "{case}: {steps:?}");
                } else {
                    // The worker is told the directory's name, and reads
                    // the project under the path that name gives.
                    assert!(line.ends_with(" --staged t --carry-on"), "{case}: {line}");
                    assert!(line.contains(&format!(" --root {run}/project ")), "{case}");
                    assert_eq!(holds.count(), 1, "{case}: {steps:?}");
                }
            }
        }
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn no_start_of_the_dev_or_the_remote_way_writes_in_place_to_the_path_its_worker_is_started_from()
     {
        let entry = web_entry(None);
        for user in ["the dev VM's user", "root in the dev VM", "root", "deploy"] {
            for mode in every_mode() {
                let case = format!("{user}, {mode:?}");
                let job = Job { mode, ..job() };
                let session = clean_session(Some(0));
                let steps = session.steps();
                if user == "the dev VM's user" {
                    kept_of(dev_way(session, job, None), "web --dev").await;
                } else if user == "root in the dev VM" {
                    kept_of(dev_way_of(session, job, &entry.machine, None), "web --dev").await;
                } else {
                    let remote = remote_as(user);
                    kept_of(remote_way(session, job, &remote, sealed_secret()), "web").await;
                }
                let steps = steps.taken();
                let path = started_from(&steps);

                let in_place: Vec<&String> = steps
                    .iter()
                    .filter(|step| writes_in_place(step, &path))
                    .collect();
                assert!(in_place.is_empty(), "{case}: {in_place:?}");
                // The worker was put all the same: a file beside the path
                // was renamed over it, before the start.
                let renamed = steps
                    .iter()
                    .position(|step| step.contains(&format!(".t.new {path}")));
                let started = steps.iter().position(|step| step.starts_with("start "));
                assert!(renamed.is_some() && renamed < started, "{case}: {steps:?}");
            }
        }

        // The check itself: a put at the path and at a directory above it
        // each write in place. An install onto the path is held to be one
        // too: GNU's removes what is there first, and the path then holds
        // no worker, or half of one, until the copy ends.
        let path = "/var/lib/lusid/lusid-apply";
        for step in [
            r#"put "worker" at /var/lib/lusid/lusid-apply, mode 755"#,
            "put the directory /project at /var/lib/lusid",
            "run sudo -n install -m 0755 /stage/upload /var/lib/lusid/lusid-apply && rm -f /stage/upload",
            "run mv -f /var/lib/lusid/lusid-apply /var/lib/lusid/lusid-apply",
        ] {
            assert!(writes_in_place(step, path), "{step}");
        }
    }

    #[tokio::test]
    async fn a_worker_that_cannot_be_renamed_into_place_fails_the_start_and_no_worker_starts() {
        let remote = remote_as("root");
        let ways = ["apply web --dev", "apply web"];
        for label in ways {
            let session = clean_session(Some(0)).refusing("mv -f");
            let steps = session.steps();

            let error = if label.ends_with("--dev") {
                run_within_budget(dev_way(session, job(), None), label).await
            } else {
                run_within_budget(remote_way(session, job(), &remote, Vec::new()), label).await
            }
            .unwrap_err();

            assert!(
                matches!(
                    &error,
                    AppError::InstallApplyBinary { exit: Some(1), stderr } if stderr == "refused"
                ),
                "{label}: {error:?}"
            );
            let steps = steps.taken();
            assert!(
                !steps.iter().any(|step| step.starts_with("start ")),
                "{label}: {steps:?}"
            );
        }
    }

    /// The terminal UI is a front end that answers, and the plain log,
    /// `--json` and each reader that shows no ask are not: the renderer a
    /// command line picks says which, and so does each other one.
    #[test]
    fn the_terminal_ui_attaches_as_a_front_end_that_answers_and_the_plain_log_and_json_as_ones_that_do_not()
     {
        // (--json, --no-tui, stdout is a terminal), then whether it answers.
        let cases = [
            ((false, false, true), "tui", true),
            ((false, false, false), "plain", false),
            ((false, true, true), "plain", false),
            ((true, false, true), "json", false),
            ((true, false, false), "json", false),
        ];
        for ((json, no_tui, stdout_is_tty), name, answers) in cases {
            let picked = Renderer::pick(json, no_tui, stdout_is_tty);
            assert_eq!(name_of(&picked), name);
            assert_eq!(picked.answers(), answers, "{name}");
        }
        let mut ended = None;
        let mut events = Vec::new();
        let mut kept = Vec::new();
        // The reader of the run an MCP tool applies is among them: a run
        // nobody watches is answered by nobody.
        let (pass, _passed) = tokio::sync::mpsc::unbounded_channel();
        let others: [Renderer<tokio::io::Sink>; 5] = [
            Renderer::Passed(pass),
            Renderer::PlainOfRecord(&mut ended),
            Renderer::JsonOfRecord {
                out: tokio::io::sink(),
                reader: StreamReader::from_point(0),
                ended: &mut None,
            },
            Renderer::Events(&mut events),
            Renderer::Kept(&mut kept),
        ];
        for other in &others {
            assert!(!other.answers(), "{}", name_of(other));
        }
    }

    /// The worker cannot tell for itself whether whoever started it can
    /// answer an ask, so a job held to a change set tells it.
    // Rests on `/` between the parts of a path of the worker's machine, which
    // `lusid` joins by this build's own rule (the `Note(cc)` at
    // `Job::command`): a build for Windows joins them with `\`.
    #[cfg(unix)]
    #[test]
    fn a_job_held_to_a_change_set_starts_its_worker_as_one_whose_starter_answers_only_where_it_does()
     {
        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        // The worker reads the copy a way staged, and is told the file
        // that was handed over, which is what it names in a refusal.
        let named = " --change-set /staged/change-set.json --change-set-name 'my preview.jsonl'";
        for (answers, flags) in [
            (false, named.to_owned()),
            (true, format!("{named} --answers")),
        ] {
            let approval = Approval::ChangeSet {
                change_set: change_set.clone(),
                answers,
                name: "my preview.jsonl".to_owned(),
            };
            let job = Job {
                mode: Mode::Apply { approval },
                ..job()
            };
            let staged = Some("/staged/change-set.json");
            let command = job
                .command("lusid-apply", "/project", Vec::new(), staged, None)
                .unwrap();
            assert_eq!(
                command.shell_line(),
                format!(
                    "lusid-apply --root /project --plan /project/plans/web.lusid --log info {SYSTEM} --set web{flags}"
                ),
                "answers: {answers}"
            );
        }
    }

    // Rests on `/` between the parts of a path of the worker's machine, which
    // `lusid` joins by this build's own rule (the `Note(cc)` at
    // `Job::command`): a build for Windows joins them with `\`.
    #[cfg(unix)]
    #[test]
    fn a_job_hands_its_worker_each_name_of_its_selection_as_one_word() {
        let selection: Vec<SelectionName> = ["web/nginx", "file:/etc/my motd"]
            .iter()
            .map(|name| name.parse().expect("the test's name is one"))
            .collect();
        let cases = [
            (
                Mode::Apply {
                    approval: Approval::Yes {
                        selection: selection.clone(),
                        answers: false,
                    },
                },
                " --yes",
            ),
            (
                Mode::Preview {
                    selection,
                    answers: false,
                },
                " --preview",
            ),
        ];
        for (mode, flag) in cases {
            let job = Job { mode, ..job() };
            let command = job
                .command("lusid-apply", "/project", Vec::new(), None, None)
                .unwrap();
            assert_eq!(
                command.shell_line(),
                format!(
                    "lusid-apply --root /project --plan /project/plans/web.lusid --log info {SYSTEM} --set web{flag} \
                     --select web/nginx --select 'file:/etc/my motd'"
                ),
                "{:?}",
                job.mode
            );
        }
    }

    /// A job that applies held to `change_set`.
    fn held_to(change_set: &ChangeSet) -> Job<'static> {
        Job {
            mode: Mode::Apply {
                approval: Approval::ChangeSet {
                    change_set: change_set.clone(),
                    answers: false,
                    name: "preview.jsonl".to_owned(),
                },
            },
            ..job()
        }
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_hand_the_worker_the_change_set_as_the_local_way_does() {
        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        // What the worker reads: the change set as a preview's stream
        // holds it, the digest in it.
        let json = serde_json::to_string(&change_set).unwrap();
        assert!(json.contains(change_set.digest()), "{json}");

        // The local way writes the job's file into lusid's cache, and
        // hands `Job::command` where. The worker is told that, and the
        // file that was handed over, and nothing else: no `--yes` stands
        // beside the change set.
        let job = held_to(&change_set);
        assert_eq!(
            job.change_set_file().unwrap(),
            Some(json.clone().into_bytes())
        );
        let local = job
            .command(
                "lusid-apply",
                "/project",
                Vec::new(),
                Some("/cache/7.change-set.json"),
                None,
            )
            .unwrap();
        assert_eq!(
            local.shell_line(),
            format!(
                "lusid-apply --root /project --plan /project/plans/web.lusid --log info {SYSTEM} --set web \
                 --change-set /cache/7.change-set.json --change-set-name preview.jsonl"
            )
        );

        // The dev way puts the same file in the VM, for its user alone,
        // in the directory of the run's own, which the run removes.
        let session = clean_session(Some(0));
        let steps = session.steps();
        run_within_budget(
            dev_way(session, held_to(&change_set), None),
            "apply web --dev",
        )
        .await
        .unwrap();
        assert_eq!(
            steps.taken(),
            [
                "run cloud-init status --wait".to_owned(),
                DEV_PUTS_THE_WORKER[0].to_owned(),
                DEV_PUTS_THE_WORKER[1].to_owned(),
                DEV_HOLDS_ITS_RUN.to_owned(),
                format!("put the directory /project/plans at {DEV_RUN}/project/plans"),
                format!("put {json:?} at {DEV_RUN}/change-set.json, mode 600"),
                format!(
                    "start /home/debian/lusid-apply --root {DEV_RUN}/project \
                     --plan {DEV_RUN}/project/plans/web.lusid --log info {SYSTEM} --set web \
                     --change-set {DEV_RUN}/change-set.json --change-set-name preview.jsonl \
                     --stage-of debian --staged t --carry-on"
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );

        // The remote way puts it on the target, in the directory of the
        // run's own, and clears nothing once the worker has ended: here a
        // worker that exits 3, as one does whose run stopped at an epoch
        // that is not as approved. `lusid` exits 3 too.
        let not_as_approved = format!(
            "{}\n\
             {{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"RunEnded\":{{\"Failed\":{{\"error\":{{\
             \"kind\":\"NotAsApproved\",\"resource_epoch\":0,\"differences\":[\
             {{\"atom\":\"file:/a\",\"difference\":{{\"NoChange\":{{}}}}}}],\
             \"message\":\"resource epoch 1 of 1 is not as its change set approved\"}}}}}}}}}}\n",
            version_line(STREAM_VERSION)
        );
        let session = StandIn::new(&not_as_approved, WorkerEnd::Channel(Some(3)));
        let steps = session.steps();
        let remote = remote_as("root");
        let way = remote_way(session, held_to(&change_set), &remote, Vec::new());
        let stopped = run_within_budget(way, "apply web").await.unwrap_err();
        assert_eq!(stopped.exit_code(), 3, "{stopped}");
        assert_eq!(
            steps.taken(),
            [
                BOOTSTRAP_AS_ROOT.to_owned(),
                ROOT_PUTS_THE_WORKER[0].to_owned(),
                ROOT_PUTS_THE_WORKER[1].to_owned(),
                ROOT_HOLDS_ITS_RUN.to_owned(),
                format!("put the directory /project/plans at {ROOTS_RUN}/project/plans"),
                format!("put {json:?} at {ROOTS_RUN}/change-set.json, mode 600"),
                format!(
                    "start /var/lib/lusid/lusid-apply --root {ROOTS_RUN}/project \
                     --plan {ROOTS_RUN}/project/plans/web.lusid --log info {SYSTEM} --set web \
                     --change-set {ROOTS_RUN}/change-set.json --change-set-name preview.jsonl \
                     --stage-of root --staged t --carry-on"
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
    }

    #[test]
    fn an_apply_held_to_a_change_set_that_its_way_staged_nowhere_starts_no_worker() {
        let job = held_to(&ChangeSet::new(Vec::new(), Vec::new()));

        let refused = job
            .command("lusid-apply", "/project", Vec::new(), None, None)
            .unwrap_err();

        assert!(
            matches!(refused, AppError::ChangeSetNotStaged),
            "{refused:?}"
        );
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_way_with_no_secrets_stages_no_key_and_a_word_with_a_space_stays_one_argument()
    {
        let session = clean_session(Some(0));
        let steps = session.steps();
        let job = Job {
            root: Path::new("/my project"),
            plan: PlanId::Path(PathBuf::from("web plan.lusid")),
            ..job()
        };

        run_within_budget(dev_way(session, job, None), "apply web --dev")
            .await
            .unwrap();

        assert_eq!(
            steps.taken(),
            [
                "run cloud-init status --wait".to_owned(),
                DEV_PUTS_THE_WORKER[0].to_owned(),
                DEV_PUTS_THE_WORKER[1].to_owned(),
                DEV_HOLDS_ITS_RUN.to_owned(),
                format!("put the directory /my project at {DEV_RUN}/project"),
                format!(
                    "start /home/debian/lusid-apply --root {DEV_RUN}/project \
                     --plan '{DEV_RUN}/project/web plan.lusid' --log info {SYSTEM} --set web --yes \
                     --stage-of debian --staged t --carry-on"
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
    }

    /// The steps of `steps` that name `run`, the directory staged for a
    /// run, and neither put a file into it nor start the worker.
    fn other_steps_that_name(steps: &[String], run: &str) -> Vec<String> {
        let names_it = |step: &&String| step.contains(run);
        let stages = |step: &&String| step.starts_with("put ") || step.starts_with("start ");
        let others = steps.iter().filter(names_it).filter(|step| !stages(step));
        others.cloned().collect()
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_close_their_session_however_the_run_ended_and_clear_nothing_the_run_gives_back_itself()
     {
        // A whole stream from a worker that ends each way a channel
        // reports, then a stream its reader refuses.
        let unknown_version = format!("{}\n", version_line(STREAM_VERSION + 1));
        let runs = [
            (clean_stream(), Some(0), true),
            (clean_stream(), Some(1), false),
            (clean_stream(), None, false),
            (unknown_version, Some(0), false),
        ];
        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        for (stream, exit, succeeds) in runs {
            let case = format!("a worker that writes {stream:?} and ends by {exit:?}");
            let remote = remote_as("deploy");
            let vm_secrets = VmSecrets {
                identity: "the vm's key".to_owned(),
                secrets: sealed_secret(),
            };

            let session = StandIn::new(&stream, WorkerEnd::Channel(exit));
            let steps = session.steps();
            let way = remote_way(session, held_to(&change_set), &remote, sealed_secret());
            let result = run_within_budget(way, "apply web").await;
            assert_eq!(result.is_ok(), succeeds, "remote, {case}: {result:?}");
            let remote_steps = steps.taken();

            let session = StandIn::new(&stream, WorkerEnd::Channel(exit));
            let steps = session.steps();
            let way = dev_way(session, held_to(&change_set), Some(vm_secrets));
            let result = run_within_budget(way, "apply web --dev").await;
            assert_eq!(result.is_ok(), succeeds, "dev, {case}: {result:?}");
            let dev_steps = steps.taken();

            let ways = [
                ("remote", remote_steps, DEPLOYS_RUN, DEPLOY_HOLDS_ITS_RUN),
                ("dev", dev_steps, DEV_RUN, DEV_HOLDS_ITS_RUN),
            ];
            for (way, steps, run, holds_it) in ways {
                // The session is closed once, as the one step the way
                // takes after it started the worker: it takes none of its
                // own to let the run's directory go, which the close
                // does. A stream that is refused ends the run before the
                // worker's end is read.
                let started = steps.iter().position(|step| step.starts_with("start "));
                let started = started.unwrap_or_else(|| panic!("{way}, {case}: {steps:?}"));
                let after: Vec<&String> = steps[started + 1..]
                    .iter()
                    .filter(|step| *step != "the worker ended")
                    .collect();
                assert_eq!(after, ["close"], "{way}, {case}");
                // What was staged for the run is the run's to give back:
                // no step clears it, or any part of it, before the
                // worker's end or after.
                let others = other_steps_that_name(&steps, run);
                assert!(others.is_empty(), "{way}, {case}: {others:?}");
                // The check has something to read: the directory is made
                // and held, the plan's directory, a secret and the change
                // set are put in it, and the worker is started over it.
                assert!(steps.iter().any(|step| step == holds_it), "{way}, {case}");
                let staged = steps.iter().filter(|step| step.contains(run)).count();
                assert!(staged >= 4, "{way}, {case}: {steps:?}");
            }
        }
    }

    /// The session to the run's machine can close with no word of how the
    /// worker ended, as when the connection is lost, or is given up as
    /// quiet. The run is the worker's, and may have written its final
    /// event to its record while nothing of it came through, so `lusid`
    /// has left it, and says neither that it goes on nor that it failed.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_that_closes_with_no_word_of_the_worker_s_end_has_lusid_say_neither_that_the_run_goes_on_nor_that_it_failed_and_an_end_that_was_reported_is_the_run_s_own()
     {
        let named = "20261206-023643-123-apply";
        // A stream that says the run's name and stops there.
        let cut = format!(
            "{}\n\
             {{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"RunStarted\":{{\"run\":\"{named}\",\"kind\":\"Apply\",\"plan\":\"plans/web.lusid\",\"selection\":[],\"change_set\":null}}}}}}\n",
            version_line(STREAM_VERSION)
        );
        let remote = remote_as("root");
        for dev in [false, true] {
            let ended_as = async |stream: &str, end: WorkerEnd| {
                let session = StandIn::new(stream, end);
                if dev {
                    let way = dev_way(session, job(), None);
                    let watched = way.watched.clone();
                    let ended = run_within_budget(way, "apply web --dev").await;
                    left_or(ended, &watched)
                } else {
                    let way = remote_way(session, job(), &remote, Vec::new());
                    let watched = way.watched.clone();
                    let ended = run_within_budget(way, "apply web").await;
                    left_or(ended, &watched)
                }
            };

            let ended_by = async |stream: &str, exit: Option<u32>| {
                ended_as(stream, WorkerEnd::Channel(exit)).await
            };

            let left = ended_by(&cut, None).await.unwrap_err();
            assert_eq!(left.exit_code(), 6, "dev {dev}: {left:?}");
            let machine = if dev { "web --dev" } else { "web" };
            assert_eq!(
                left.to_string(),
                format!(
                    "left the run {named} of {machine} (the session to its machine closed with \
                     no word of how its worker ended): how the run goes is not known here. \
                     `lusid runs {machine} {named}` says."
                )
            );

            // An exit that was reported is the worker's own end, and a
            // whole stream with it is a run that ended.
            let failed = ended_by(&cut, Some(2)).await.unwrap_err();
            assert_eq!(failed.exit_code(), 2, "dev {dev}: {failed:?}");
            assert!(ended_by(&clean_stream(), Some(0)).await.is_ok());

            // So is a signal the server reported: the worker has ended, and
            // no run goes on.
            let killed = WorkerEnd::ChannelSignal("KILL".to_owned());
            let failed = ended_as(&cut, killed).await.unwrap_err();
            assert!(
                matches!(
                    failed,
                    AppError::Tui(TuiError::Worker(WorkerFailure::Signaled { signal: 9 }))
                ),
                "dev {dev}: {failed:?}"
            );
            assert_eq!(failed.exit_code(), 128 + 9, "dev {dev}: {failed:?}");
        }
    }

    /// A run that named itself is read through its record. The stand-in's
    /// every worker writes the one stream, so the test holds what is
    /// started, and the test of the terminal UI whose stream it renders.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_start_a_second_worker_that_follows_the_run_their_first_named()
     {
        let named = "20261206-023643-123-apply";
        let stream = format!(
            "{}\n\
             {{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"RunStarted\":{{\"run\":\"{named}\",\"kind\":\"Apply\",\"plan\":\"plans/web.lusid\",\"selection\":[],\"change_set\":null}}}}}}\n\
             {}\n",
            version_line(STREAM_VERSION),
            crate::test_stream::succeeded_line(2)
        );
        let ways = [
            ("apply web", "/var/lib/lusid/lusid-apply"),
            ("apply web --dev", "/home/debian/lusid-apply"),
        ];
        for (label, worker) in ways {
            let session = StandIn::new(&stream, WorkerEnd::Channel(Some(0)));
            let steps = session.steps();
            let mut written = Vec::new();
            let ended = run_over(label, session, Renderer::Json(&mut written)).await;

            assert!(ended.is_ok(), "{label}: {ended:?}");
            assert_eq!(String::from_utf8(written).unwrap(), stream, "{label}");
            let steps = steps.taken();
            let started: Vec<&String> = steps
                .iter()
                .filter(|step| step.starts_with("start "))
                .collect();
            assert_eq!(started.len(), 2, "{label}: {steps:?}");
            assert!(started[0].ends_with(" --carry-on"), "{label}: {steps:?}");
            assert_eq!(
                *started[1],
                format!("start {worker} --log info --show-run {named} --follow"),
                "{label}"
            );
        }

        // A stream that names no run has no record to follow.
        let session = clean_session(Some(0));
        let steps = session.steps();
        assert!(run_over("apply web", session, PLAIN).await.is_ok());
        let steps = steps.taken();
        let started = steps.iter().filter(|step| step.starts_with("start "));
        assert_eq!(started.count(), 1, "{steps:?}");
    }

    #[tokio::test]
    async fn a_run_s_worker_that_ended_says_how_the_run_ended_and_a_reader_that_fails_while_the_run_goes_on_ends_the_watching()
     {
        let ended = |end: WorkerEnd| -> Ended { Box::pin(async move { Ok(end) }) };
        let in_flight = || -> Ended { Box::pin(std::future::pending()) };
        let exited = |code| WorkerEnd::Channel(Some(code));

        // The run's own end, whatever became of its reading worker.
        for readers in [exited(0), exited(2), WorkerEnd::Channel(None)] {
            let end = ended_with_its_reader(ended(exited(3)), ended(readers)).await;
            assert_eq!(end.unwrap(), exited(3));
        }

        // A reading worker that failed, or whose session was lost, with the run
        // in flight: at once, with no wait on the run.
        for failed in [exited(2), WorkerEnd::Channel(None)] {
            let end = ended_with_its_reader(in_flight(), ended(failed.clone()));
            let end = tokio::time::timeout(STAND_IN_BUDGET, end).await;
            assert_eq!(end.expect("no wait on the run").unwrap(), failed);
        }
    }

    /// Every put of `steps`, as where it puts: a file's path, or a
    /// directory's.
    fn puts_at(steps: &[String]) -> Vec<String> {
        let put_at = |step: &String| {
            let (_, at) = step.strip_prefix("put ")?.rsplit_once(" at ")?;
            let at = at.split(", mode ").next()?;
            Some(at.to_owned())
        };
        steps.iter().filter_map(put_at).collect()
    }

    /// The directory staged for the run of `steps`, as its worker's
    /// machine names it: `stage/<user>/runs/<name>` beside the worker's own file,
    /// for the name the worker is told.
    fn staged_dir(steps: &[String]) -> String {
        let line = steps.iter().find_map(|step| step.strip_prefix("start "));
        let words = shell_words::split(line.expect("a worker is started")).unwrap();
        // The worker's own file is the first word that is a path: `sudo`
        // and its flag come before it for a user other than root.
        let worker = words.iter().find(|word| word.starts_with('/'));
        let (user, name) = (
            started_with(steps, "--stage-of"),
            started_with(steps, "--staged"),
        );
        lusid_apply::staged_for(Path::new(worker.expect("a worker's path")), &user, &name)
            .to_string_lossy()
            .into_owned()
    }

    /// The word after `flag` on the line that starts the worker of `steps`.
    fn started_with(steps: &[String], flag: &str) -> String {
        let line = steps.iter().find_map(|step| step.strip_prefix("start "));
        let words = shell_words::split(line.expect("a worker is started")).unwrap();
        let at = words.iter().position(|word| word == flag);
        words[at.unwrap_or_else(|| panic!("{flag} is in {words:?}")) + 1].clone()
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn what_two_runs_stage_for_themselves_have_different_names() {
        // Two starts of one process never share their word.
        let (first, second) = (start_tag(), start_tag());
        assert_ne!(first, second);

        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        let remote = remote_as("deploy");
        for dev in [false, true] {
            let mut staged = Vec::new();
            for tag in [&first, &second] {
                let session = clean_session(Some(0));
                let steps = session.steps();
                if dev {
                    let secrets = VmSecrets {
                        identity: "the vm's key".to_owned(),
                        secrets: sealed_secret(),
                    };
                    let way = DevWay {
                        tag: tag.clone(),
                        ..dev_way(session, held_to(&change_set), Some(secrets))
                    };
                    run_within_budget(way, "apply web --dev").await.unwrap();
                } else {
                    let way = RemoteWay {
                        tag: tag.clone(),
                        ..remote_way(session, held_to(&change_set), &remote, sealed_secret())
                    };
                    run_within_budget(way, "apply web").await.unwrap();
                }
                let steps = steps.taken();

                // All that the run reads is in the one directory it is
                // told was staged for it, which is named for its start.
                assert_eq!(&started_with(&steps, "--staged"), tag);
                let run = staged_dir(&steps);
                let user = started_with(&steps, "--stage-of");
                assert_eq!(user, if dev { "debian" } else { "deploy" });
                assert!(run.ends_with(&format!("/stage/{user}/runs/{tag}")), "{run}");
                let in_its_run = |path: &String| path.starts_with(&format!("{run}/"));
                for flag in ["--root", "--secrets-dir", "--change-set"] {
                    let read = started_with(&steps, flag);
                    assert!(in_its_run(&read), "dev {dev}: {flag} {read}");
                }
                let puts = puts_at(&steps);
                let of_the_run = puts.iter().filter(|path| in_its_run(path)).count();
                // The secret, the plan's directory and the change set, and
                // in a dev VM the VM's key. The one other put is the worker.
                assert_eq!(of_the_run, if dev { 4 } else { 3 }, "{puts:?}");
                assert_eq!(puts.len(), of_the_run + 1, "{puts:?}");
                staged.push(puts);
            }

            // No file is put by both: not what each stages for its run,
            // and not the file each puts beside the worker's path.
            let shared: Vec<&String> = staged[0]
                .iter()
                .filter(|path| staged[1].contains(path))
                .collect();
            assert!(shared.is_empty(), "dev {dev}: {shared:?}");
        }
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_s_directory_whose_name_is_taken_fails_the_start_before_anything_is_staged_there()
    {
        let remote = remote_as("root");
        for (label, run) in [("apply web --dev", DEV_RUN), ("apply web", ROOTS_RUN)] {
            let session = clean_session(Some(0)).refusing("--hold-staged");
            let steps = session.steps();

            let error = if label.ends_with("--dev") {
                run_within_budget(dev_way(session, job(), None), label).await
            } else {
                let way = remote_way(session, job(), &remote, sealed_secret());
                run_within_budget(way, label).await
            }
            .unwrap_err();

            assert!(
                matches!(
                    &error,
                    AppError::MakeRunStage { dir, exit: Some(1), stderr }
                        if dir == run && stderr == "refused"
                ),
                "{label}: {error:?}"
            );
            let steps = steps.taken();
            let after: Vec<&String> = steps
                .iter()
                .skip_while(|step| !step.starts_with("hold "))
                .skip(1)
                .collect();
            // Nothing is staged, and the session is closed.
            assert_eq!(after, ["close"], "{label}");
        }
    }

    /// A run that begins on the machine removes each directory nobody
    /// holds, so a start has its directory held before it stages anything
    /// into it. A start that fails once the directory is held has no
    /// worker to give it back, so the way lets it go at once, and what
    /// held it removes it: the secrets a remote start had staged do not
    /// stay on the machine. It then closes its session, as every start
    /// that fails does. A start that goes on takes no step to let go,
    /// which its session's close does.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dev_and_the_remote_way_hold_their_run_s_directory_before_anything_is_staged_into_it_and_a_start_that_fails_lets_it_go()
     {
        let remote = remote_as("deploy");
        let entry = web_entry(None);
        let login = local_entry(None);
        // The dev way twice: as the VM's login, and as root.
        // The last word is a put that fails: the upload of the plan's
        // directory, after the secrets of a remote start. The login's run
        // reads the mount and is put no plan, so a secret's upload fails.
        let plans = "/project/plans";
        let ways = [
            (
                "apply web --dev",
                &login,
                DEV_RUN,
                DEV_HOLDS_ITS_RUN,
                "/secrets/",
            ),
            (
                "apply web --dev",
                &entry,
                DEBIANS_RUN,
                DEBIAN_HOLDS_ITS_RUN,
                plans,
            ),
            (
                "apply web",
                &entry,
                DEPLOYS_RUN,
                DEPLOY_HOLDS_ITS_RUN,
                plans,
            ),
        ];
        for (label, entry, run, holds_it, fails_at) in ways {
            let dev = label.ends_with("--dev");
            let start = async |session: StandIn| {
                if dev {
                    let secrets = VmSecrets {
                        identity: "the vm's key".to_owned(),
                        secrets: sealed_secret(),
                    };
                    let way = dev_way_of(session, job(), &entry.machine, Some(secrets));
                    run_within_budget(way, label).await
                } else {
                    let way = remote_way(session, job(), &remote, sealed_secret());
                    run_within_budget(way, label).await
                }
            };
            // The step that holds the directory, and each step after it
            // that names the directory or anything in it.
            let held_then = |steps: &[String]| {
                let held = steps.iter().position(|step| step == holds_it);
                let held = held.unwrap_or_else(|| panic!("{label}: {steps:?}"));
                let before = steps[..held].iter().filter(|step| step.contains(run));
                assert_eq!(before.count(), 0, "{label}: {steps:?}");
                steps[held + 1..].to_vec()
            };

            // A start that goes on: the directory is held, then staged
            // into, then the worker is started over it, and the way takes
            // no step to let it go.
            let session = clean_session(Some(0));
            let steps = session.steps();
            start(session).await.unwrap();
            let after = held_then(&steps.taken());
            let staged = after.iter().filter(|step| step.starts_with("put "));
            assert!(staged.clone().count() >= 2, "{label}: {after:?}");
            assert!(staged.clone().all(|step| step.contains(run)), "{label}");
            let last: Vec<&str> = after.iter().rev().take(3).map(String::as_str).collect();
            assert!(last[2].starts_with("start "), "{label}: {after:?}");
            assert_eq!(last[..2], ["close", "the worker ended"], "{label}");
            assert!(!after.contains(&"the holder let go".to_owned()), "{label}");

            let session = clean_session(Some(0)).failing_puts_at(fails_at);
            let steps = session.steps();
            let error = start(session).await.unwrap_err();
            assert!(
                matches!(error, AppError::PutRefused(_)),
                "{label}: {error:?}"
            );
            let after = held_then(&steps.taken());
            let failed = after
                .iter()
                .position(|step| step.starts_with("put that failed at "));
            let failed = failed.unwrap_or_else(|| panic!("{label}: {after:?}"));
            assert_eq!(
                after[failed + 1..],
                ["the holder let go", "close"],
                "{label}"
            );
            if !dev {
                let secret = format!(r#"put "sealed" at {run}/secrets/api_token.age, mode 600"#);
                assert!(after[..failed].contains(&secret), "{label}: {after:?}");
            }
        }
    }

    /// A start that fails starts no worker, and nothing else would close
    /// its session: so the way closes it, once and as its last step, and
    /// the run fails with the error of the step that failed. Here a start
    /// fails before it holds the run's directory. One that fails at the
    /// hold or after it closes its session too, which
    /// `a_run_s_directory_whose_name_is_taken_fails_the_start_before_anything_is_staged_there`
    /// and
    /// `the_dev_and_the_remote_way_hold_their_run_s_directory_before_anything_is_staged_into_it_and_a_start_that_fails_lets_it_go`
    /// hold.
    #[tokio::test]
    async fn a_start_that_fails_by_the_dev_or_the_remote_way_closes_its_session_and_fails_with_the_step_s_error()
     {
        type Failed = fn(&AppError) -> bool;
        let put: Failed = |error| matches!(error, AppError::PutRefused(_));
        let bootstrap: Failed = |error| matches!(error, AppError::BootstrapRemoteDir { .. });
        let install: Failed = |error| matches!(error, AppError::InstallApplyBinary { .. });
        let refusing = |text| clean_session(Some(0)).refusing(text);
        let failing_puts_at = |text| clean_session(Some(0)).failing_puts_at(text);
        // The start, the session that fails it, and the error the run
        // fails with.
        let cases: [(&str, StandIn, Failed); 4] = [
            ("apply web", refusing("mkdir -p /var/lib/lusid "), bootstrap),
            ("apply web", failing_puts_at("lusid-apply"), put),
            ("apply web", refusing("install -m 0755"), install),
            ("apply web --dev", failing_puts_at("lusid-apply"), put),
        ];
        let remote = remote_as("deploy");
        for (label, session, failed_with) in cases {
            let steps = session.steps();
            let error = if label.ends_with("--dev") {
                run_within_budget(dev_way(session, job(), None), label).await
            } else {
                let way = remote_way(session, job(), &remote, sealed_secret());
                run_within_budget(way, label).await
            }
            .unwrap_err();

            let steps = steps.taken();
            assert!(failed_with(&error), "{label}: {error:?}, {steps:?}");
            let started = steps.iter().any(|step| step.starts_with("start "));
            assert!(!started, "{label}: {steps:?}");
            let closes = steps.iter().filter(|step| *step == "close").count();
            assert_eq!(closes, 1, "{label}: {steps:?}");
            assert_eq!(steps.last().map(String::as_str), Some("close"), "{label}");
        }
    }

    /// Whether `step` removes or replaces something of the directory `dir`:
    /// a put at it, under it or at a directory above it, or a command that
    /// names any of those and may remove or write. A command that makes a
    /// directory, or sets whose one is or its mode, removes and replaces
    /// nothing.
    fn takes_from(step: &str, dir: &str) -> bool {
        let touches = |path: &str| {
            path == dir
                || path.starts_with(&format!("{dir}/"))
                || dir.starts_with(&format!("{}/", path.trim_end_matches('/')))
        };
        if step.starts_with("put ") {
            return puts_at(&[step.to_owned()]).iter().any(|at| touches(at));
        }
        let Some(command) = step.strip_prefix("run ") else {
            return false;
        };
        command.split(" && ").any(|clause| {
            let words = shell_words::split(clause).expect("the clause splits into words");
            let words: &[String] = match &words[..] {
                [sudo, n, rest @ ..] if sudo == "sudo" && n == "-n" => rest,
                words => words,
            };
            let harmless = matches!(
                words.first().map(String::as_str),
                Some("mkdir" | "chown" | "chmod")
            );
            !harmless
                && words
                    .iter()
                    .any(|word| word.starts_with('/') && touches(word))
        })
    }

    /// Every file under `dir`, with its text, in the order of their paths.
    fn files_under(dir: &Path) -> Vec<(PathBuf, String)> {
        let mut files = Vec::new();
        let mut dirs = vec![dir.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).expect("read a staged directory") {
                let path = entry.expect("read an entry").path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let text = std::fs::read_to_string(&path).expect("read a staged file");
                    files.push((path, text));
                }
            }
        }
        files.sort();
        files
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_start_while_a_run_is_in_flight_removes_and_replaces_nothing_that_run_reads() {
        const WEB: &str = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: "../files/motd"
      path: "/etc/motd"
"#;
        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        let remote = remote_as("deploy");
        for dev in [false, true] {
            let project = scratch_project(&[("plans/web.lusid", WEB), ("files/motd", "first\n")]);
            let disk = tempfile::TempDir::new().expect("create the stand-in disk");
            // One start by the way under test, over the project as it
            // stands, onto the one machine: the steps it took.
            let start = async |tag: &str| {
                let session = clean_session(Some(0)).onto(disk.path());
                let steps = session.steps();
                let job = Job {
                    root: project.path(),
                    beside: vec![Beside::File(PathBuf::from("files/motd"))],
                    ..held_to(&change_set)
                };
                if dev {
                    let secrets = VmSecrets {
                        identity: "the vm's key".to_owned(),
                        secrets: sealed_secret(),
                    };
                    let way = DevWay {
                        tag: tag.to_owned(),
                        ..dev_way(session, job, Some(secrets))
                    };
                    run_within_budget(way, "apply web --dev").await.unwrap();
                } else {
                    let way = RemoteWay {
                        tag: tag.to_owned(),
                        ..remote_way(session, job, &remote, sealed_secret())
                    };
                    run_within_budget(way, "apply web").await.unwrap();
                }
                steps.taken()
            };

            // The first run is staged, and stands for a run in flight:
            // its worker has not given back what was staged for it.
            let first = start("first").await;
            let run = staged_dir(&first);
            let on_disk = disk.path().join(run.trim_start_matches('/'));
            let read_by_the_first = files_under(&on_disk);
            assert_eq!(read_by_the_first.len(), 2, "{read_by_the_first:?}");
            let secrets_and_change_set: Vec<String> = puts_at(&first)
                .into_iter()
                .filter(|at| at.starts_with(&format!("{run}/")) && !at.contains("/project/"))
                .collect();
            // At least one secret and the change set, which the disk does
            // not hold: the steps are what says where they were put.
            assert!(secrets_and_change_set.len() >= 2, "{first:?}");

            // The project changes, and a second run starts on the machine.
            std::fs::write(project.path().join("files/motd"), "second\n").unwrap();
            std::fs::write(project.path().join("plans/web.lusid"), "no plan now").unwrap();
            let second = start("second").await;

            // No step of the second start takes from the first run: not
            // its secrets, not its change set, not a file of its project.
            let taking: Vec<&String> = second
                .iter()
                .filter(|step| takes_from(step, &run))
                .collect();
            assert!(taking.is_empty(), "dev {dev}: {taking:?}");
            assert_eq!(files_under(&on_disk), read_by_the_first, "dev {dev}");
            // The second run reads the project as it stood at its start.
            let run_of_the_second = staged_dir(&second);
            let its_motd = disk
                .path()
                .join(run_of_the_second.trim_start_matches('/'))
                .join("project/files/motd");
            assert_eq!(std::fs::read_to_string(its_motd).unwrap(), "second\n");
        }

        // The check itself: each of these takes from a run's directory.
        let run = "/var/lib/lusid/stage/deploy/runs/first";
        for step in [
            "run sudo -n rm -rf /var/lib/lusid/stage/deploy/runs && sudo -n mkdir -p /var/lib/lusid/stage/deploy/runs",
            "run rm -f /var/lib/lusid/stage/deploy/runs/first/change-set.json",
            "run rm -rf /var/lib/lusid/stage/deploy/runs/first/secrets",
            "put the directory /project/plans at /var/lib/lusid/stage/deploy/runs/first/project/plans",
            "put the directory /project at /var/lib/lusid/stage",
            r#"put "sealed" at /var/lib/lusid/stage/deploy/runs/first/secrets/api_token.age, mode 600"#,
        ] {
            assert!(takes_from(step, run), "{step}");
        }
        for step in [
            "hold /var/lib/lusid/lusid-apply --stage-of deploy --hold-staged second",
            "run mkdir -p /var/lib/lusid/stage/deploy/runs/second",
            "run sudo -n chown deploy /var/lib/lusid/stage/deploy",
            "put the directory /project/plans at /var/lib/lusid/stage/deploy/runs/second/project/plans",
            "run rm -f /var/lib/lusid/stage/deploy/lusid-apply.second.upload",
        ] {
            assert!(!takes_from(step, run), "{step}");
        }
    }

    /// Each `chown` and `chmod` of `steps`, as the command, what it gives
    /// and the one directory it gives it to.
    fn sets(steps: &[String]) -> Vec<(String, String, String)> {
        let commands = steps
            .iter()
            .filter_map(|step| step.strip_prefix("run "))
            .flat_map(|line| line.split(" && "));
        let mut sets = Vec::new();
        for command in commands {
            let words: Vec<&str> = command.split_whitespace().collect();
            let words = words.strip_prefix(&["sudo", "-n"]).unwrap_or(&words);
            if let [command @ ("chown" | "chmod"), gives, dirs @ ..] = words {
                for dir in dirs {
                    sets.push((command.to_string(), gives.to_string(), dir.to_string()));
                }
            }
        }
        sets
    }

    /// What the start of `steps` sets on a directory that the start of
    /// `others` stages into, on the way to a file it puts, and that the
    /// start of `others` does not set so itself: whose the directory is,
    /// or who may enter it.
    fn takes_the_stage_from(steps: &[String], others: &[String]) -> Vec<(String, String, String)> {
        let into = puts_at(others);
        let own = sets(others);
        sets(steps)
            .into_iter()
            .filter(|set| into.iter().any(|path| Path::new(path).starts_with(&set.2)))
            .filter(|set| !own.contains(set))
            .collect()
    }

    /// A machine has one stage, and each SSH user a directory of its own
    /// in it. So a start as one user leaves another user's start, which
    /// may be in the middle of its upload, every directory it stages into
    /// as it made it.
    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn no_step_of_a_start_as_one_ssh_user_changes_whose_a_directory_is_that_a_start_as_another_user_stages_into()
     {
        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        let entry = web_entry(None);
        let mut starts = Vec::new();
        for user in ["deploy", "ops", "root"] {
            let session = clean_session(Some(0));
            let steps = session.steps();
            let remote = remote_as(user);
            let way = remote_way(session, held_to(&change_set), &remote, sealed_secret());
            run_within_budget(way, "apply web").await.unwrap();
            starts.push((user, steps.taken()));
        }
        // A dev VM whose worker is root stages as a run over SSH does, as
        // the image's login.
        let session = clean_session(Some(0));
        let steps = session.steps();
        let way = dev_way_of(session, held_to(&change_set), &entry.machine, None);
        run_within_budget(way, "apply web --dev").await.unwrap();
        starts.push(("debian", steps.taken()));

        for (user, steps) in &starts {
            // Every file a start puts for its run is in its user's own
            // directory of the stage, which no other start names.
            let own = format!("{REMOTE_STAGE}/{user}");
            let staged = staged_dir(steps);
            assert!(staged.starts_with(&format!("{own}/")), "{user}: {staged}");
            for (other, others) in &starts {
                if other == user {
                    continue;
                }
                let taking = takes_the_stage_from(steps, others);
                assert!(taking.is_empty(), "{user} beside {other}: {taking:?}");
                let names_the_other_s: Vec<&String> =
                    others.iter().filter(|step| step.contains(&own)).collect();
                assert!(
                    names_the_other_s.is_empty(),
                    "{other} beside {user}: {names_the_other_s:?}"
                );
            }
        }

        // The check itself: with one stage for every user, which each
        // start gives to its own, a start as root takes it from a start as
        // `deploy` that is still staging.
        let one_stage_as = |sudo: &str, user: &str| {
            vec![
                format!(
                    "run {sudo}mkdir -p /var/lib/lusid /var/lib/lusid/stage /var/lib/lusid/stage/runs \
                     && {sudo}chown root:root /var/lib/lusid && {sudo}chmod 00755 /var/lib/lusid \
                     && {sudo}chown {user} /var/lib/lusid/stage /var/lib/lusid/stage/runs \
                     && {sudo}chmod 00700 /var/lib/lusid/stage"
                ),
                "put the directory /project/plans at /var/lib/lusid/stage/runs/t/project/plans"
                    .to_owned(),
            ]
        };
        let give = |user: &str, dir: &str| ("chown".to_owned(), user.to_owned(), dir.to_owned());
        assert_eq!(
            takes_the_stage_from(
                &one_stage_as("", "root"),
                &one_stage_as("sudo -n ", "deploy")
            ),
            [
                give("root", "/var/lib/lusid/stage"),
                give("root", "/var/lib/lusid/stage/runs"),
            ]
        );
    }

    #[tokio::test]
    async fn a_remote_step_the_target_refuses_fails_the_run_before_any_worker_starts() {
        let remote = remote_as("deploy");
        for refused in ["mkdir -p /var/lib/lusid ", "install -m 0755"] {
            let session = clean_session(Some(0)).refusing(refused);
            let steps = session.steps();
            let way = remote_way(session, job(), &remote, Vec::new());

            let error = run_within_budget(way, "apply web").await.unwrap_err();

            let (exit, stderr) = match (refused, &error) {
                ("mkdir -p /var/lib/lusid ", AppError::BootstrapRemoteDir { exit, stderr })
                | ("install -m 0755", AppError::InstallApplyBinary { exit, stderr }) => {
                    (exit, stderr)
                }
                _ => panic!("a refused `{refused}` failed with {error:?}"),
            };
            assert_eq!((*exit, stderr.as_str()), (Some(1), "refused"), "{refused}");
            let steps = steps.taken();
            assert!(
                !steps.iter().any(|step| step.starts_with("start ")),
                "a refused `{refused}`: {steps:?}"
            );
        }
    }

    // Rests on a run driven through a way's steps, which on Windows stops at
    // one or more of three things: the plain log's watch for a reader that
    // has gone, which watches no pipe there, the signals `lusid` takes while
    // it watches a run, which have no case there, and `/` in a path of the
    // worker's machine, which `lusid` joins by this build's own rule (the
    // `Note(cc)` at `Job::command`).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dev_ready_check_that_exits_non_zero_does_not_fail_the_run() {
        let session = clean_session(Some(0)).refusing("cloud-init");
        let steps = session.steps();

        run_within_budget(dev_way(session, job(), None), "apply web --dev")
            .await
            .unwrap();

        let steps = steps.taken();
        assert!(
            steps.iter().any(|step| step.starts_with("start ")),
            "{steps:?}"
        );
    }

    /// How `apply`'s flags and the terminal settle where its approval
    /// comes from, case by case.
    #[test]
    fn an_apply_is_approved_by_a_previews_one_answer_or_by_yes_or_a_change_set_or_each_epochs_prompt()
     {
        let change_set = || {
            let handed_over = PathBuf::from("preview.jsonl");
            Some((ChangeSet::new(Vec::new(), Vec::new()), handed_over))
        };
        // (a change set, --yes, --step, a terminal UI), then what approves.
        let cases = [
            // On a terminal with no flag, the flow is the preview and one
            // approval.
            ((None, false, false, true), Some("the preview's answer")),
            // `--step` on a terminal asks before each epoch.
            ((None, false, true, true), Some("asked")),
            // `--yes` approves each epoch unseen, with a terminal UI or
            // without one.
            ((None, true, false, true), Some("yes")),
            ((None, true, false, false), Some("yes")),
            // No terminal UI, as in the plain log and under `--json`, and
            // neither `--yes` nor a change set: nothing can show an ask,
            // so the apply is refused, under `--step` too.
            ((None, false, false, false), None),
            ((None, false, true, false), None),
            // A change set's file is the approval, with a terminal UI or
            // without one, and the run's starter answers where the
            // terminal UI is there.
            (
                (change_set(), false, false, true),
                Some("change set, answered"),
            ),
            ((change_set(), false, false, false), Some("change set")),
            // The command line refuses each pair of the three flags. A
            // caller that gives one gets the change set's approval and no
            // more, and `--yes` over `--step`.
            (
                (change_set(), true, false, true),
                Some("change set, answered"),
            ),
            ((change_set(), true, false, false), Some("change set")),
            (
                (change_set(), false, true, true),
                Some("change set, answered"),
            ),
            ((None, true, true, true), Some("yes")),
        ];
        for ((change_set, yes, step, use_tui), expected) in cases {
            let case = format!(
                "a change set {}, --yes {yes}, --step {step}, a terminal UI {use_tui}",
                change_set.is_some()
            );
            let approved = match approval(change_set, yes, step, use_tui, Vec::new()) {
                Ok(ApplyFlow::PreviewFirst { .. }) => Some("the preview's answer"),
                Ok(ApplyFlow::Start(Approval::Asked { .. })) => Some("asked"),
                Ok(ApplyFlow::Start(Approval::Yes { .. })) => Some("yes"),
                Ok(ApplyFlow::Start(Approval::ChangeSet { answers, name, .. })) => {
                    assert_eq!(name, "preview.jsonl", "{case}");
                    Some(if answers {
                        "change set, answered"
                    } else {
                        "change set"
                    })
                }
                Err(AppError::NoApproval) => None,
                Err(other) => panic!("{case}: {other}"),
            };
            assert_eq!(approved, expected, "{case}");
        }
    }

    #[test]
    fn an_apply_with_no_change_set_holds_the_selection_it_was_given() {
        let selection: Vec<SelectionName> = vec!["web/nginx".parse().expect("a path")];
        let settle = |yes, step| approval(None, yes, step, true, selection.clone());

        let yes = settle(true, false).expect("--yes approves");
        let asked = settle(false, true).expect("each epoch's prompt approves");
        let previewed = settle(false, false).expect("the preview's answer approves");

        assert!(
            matches!(yes, ApplyFlow::Start(Approval::Yes { selection: held, .. }) if held == selection)
        );
        assert!(
            matches!(asked, ApplyFlow::Start(Approval::Asked { selection: held }) if held == selection)
        );
        assert!(
            matches!(previewed, ApplyFlow::PreviewFirst { selection: held } if held == selection)
        );
    }

    /// `--step` asks before each epoch, so the command line refuses it
    /// beside a flag that asks nothing.
    #[test]
    fn the_command_line_refuses_step_beside_yes_and_beside_a_change_set() {
        let apply =
            |flags: &[&str]| Cli::try_parse_from([&["lusid", "apply", "web"], flags].concat());

        let Cmd::Apply { approval, .. } = apply(&["--step"]).expect("--step reads").command else {
            panic!("an apply");
        };
        assert!(approval.step && !approval.yes && approval.change_set.is_none());

        for flags in [&["--step", "--yes"][..], &["--step", "--change-set", "f"]] {
            let refused = apply(flags).expect_err("the pair is refused");
            assert_eq!(
                refused.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{flags:?}"
            );
        }
    }

    #[test]
    fn ssh_reads_the_machine_with_the_dev_vm_s_flag_and_without() {
        let cases = [
            (&["lusid", "ssh", "web"][..], false),
            (&["lusid", "ssh", "web", "--dev"][..], true),
            (&["lusid", "ssh", "--dev", "web"][..], true),
        ];
        for (args, dev) in cases {
            let cli = Cli::try_parse_from(args).unwrap_or_else(|error| panic!("{args:?}: {error}"));
            let Cmd::Ssh { machine } = cli.command else {
                panic!("{args:?} is no ssh: {:?}", cli.command);
            };
            let expected = MachineArgs {
                machine_id: "web".to_owned(),
                dev,
            };
            assert_eq!(machine, expected, "{args:?}");
        }

        // The machine is named, or there is no shell to open.
        let error = Cli::try_parse_from(["lusid", "ssh", "--dev"]).expect_err("no machine");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }
}
