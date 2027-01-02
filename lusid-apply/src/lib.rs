//! Pipeline orchestrator. Public surface: [`apply`], [`ApplyOptions`],
//! [`Mode`] and [`Approval`], and [`check`], which reads a plan with no run.
//! See the crate README for the phase-by-phase pipeline.
//!
//! Once a plan is a tree of atoms in epochs, the run is a core and a
//! driver: the core, `Run` in `run.rs`, decides each step, and the driver,
//! `drive`, does what it asks. A preview ([`Mode::Preview`]) goes the same
//! road with the writes off: the core asks for every probe and for no
//! operation, and ends by sending the plan's change set. An apply may be
//! held to such a change set ([`Approval::ChangeSet`]): it then does what
//! the change set holds or stops, and asks about one thing alone, a change
//! the preview could not know.
//!
//! An ask is answered by a front end that is attached as one that answers
//! (`answers.rs`). Whether one is there is known when the run asks, and
//! where none is the run ends as one that needs approval.
//!
//! A run in flight can be canceled: by a cancel on its road, which names
//! the run, or by `SIGTERM` or `SIGINT` to its own process. The driver
//! looks for one before each thing the run would start, and at each ask,
//! so a cancel cuts nothing in the middle: the probes or the operation
//! that is out run to their end, and nothing more is started. The run ends
//! as aborted, with its final event. A worker built for Windows takes
//! no signal: its run is canceled by its road, or by a cancel on its own
//! stdin, from whoever started it.
//!
//! An apply and a preview may be given a selection, a list of names, and
//! then cover the atoms it names and every atom those require, and probe
//! and change no other (`lusid_plan::select`).
//!
//! Stdout is reserved for the newline-delimited [`AppUpdate`] protocol;
//! human-facing output goes to stderr via `tracing`. The stream's first
//! line is its version, [`AppUpdate::StreamVersion`], the second says what
//! the run is, [`AppUpdate::RunStarted`], every line carries a sequence
//! number and the time it was written, and the last line is the final
//! event, [`AppUpdate::RunEnded`], on every ending.
//!
//! Every line is kept too, as it is written, in the run's record on this
//! machine (`record.rs`). A run whose record cannot be kept fails before
//! anything of the plan is read.
//!
//! A run that was told to carry on ([`ApplyOptions::carry_on`]) writes its
//! stream on stdout only as far as the line that names it, and the record
//! holds the rest: the worker owns its run, and whoever started it follows
//! it through its record, as any front end does.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use jiff::Timestamp;
use lusid_apply_stdio::{
    AbortedAt, AbortedBy, AppUpdate, Carried, ChangeSet, ConflictPlace, Difference, EpochAsk,
    ListCheck, OffTheList, OutputStream, PackageManager, RunEnding, RunError, RunErrorKind,
    RunKind, RunName, RunStart, STREAM_VERSION, Sequenced, SessionPart, SourcePosition, SourceSpan,
    ToldBy, Unapproved,
};
use lusid_causality::{EpochError, compute_epochs, compute_requirements};
use lusid_ctx::{Context, ContextError, Paths, PathsError};
use lusid_operation::{Operation, OperationApplyError, operations::apt_repo::AptRepoOperation};
use lusid_params::{DotDotAfterSymlink, ParamsContext, resolve_by_text};
use lusid_plan::{
    self, Atom, Described, EntryNamesNothing, ForgetNamesAnAtom, KeyConflict, MergeCycle,
    MergeError, NothingNamed, PlanError, PlanId, PlanMeta, PlanNameError, PlanNodeId, PlanPath,
    PlanTree, Selected, SelectionName, SubItemScope, check_entries, check_forget,
    map_plan_subitems, merge_atoms, plan, select,
};
pub use lusid_resource::HostSource;
use lusid_resource::{
    AtomKey, HostPathValidationError, Resource, ResourceParams, ResourceStateError, ResourceType,
    VersionsError, Wrote,
    apt::{Differs, format_ahead, installed},
    apt_repo::AptRepo,
};
use lusid_secrets::{LoadError, Redactor, Secret, Secrets};
use lusid_store::Store;
use lusid_system::{GetOsError, Os, System};
use lusid_tree::{FlatTree, FlatTreeNode, Tree};
use rimu::{SourceId, Span};
use rimu_interop::{ToRimuError, to_rimu};
use secrecy::ExposeSecret;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Mutex, watch};
use tracing::{debug, info, warn};

#[cfg(windows)]
pub use crate::alone::{HeldAlone, NotHeld, Shares};
pub use crate::alone::{NotAlone, NotKept};
pub use crate::answers::AnswersError;
use crate::answers::{
    Answered, Answers, Asked, Listener, Monotonic, Password, Road, Wants, ask_token,
};
use crate::approval::Approved;
pub use crate::approval::OtherPlan;
use crate::askpass::{Authenticating, HeldPassword, Step, no_core_dump};
pub use crate::check::{CheckOptions, Reads, Sound, Unread, check, reads};
pub use crate::gone::{Gone, reader_gone};
pub use crate::landed::{Landed, LandedError, SESSIONS_DIR, SESSIONS_VARIABLE};
pub use crate::list::{
    EntryList, HeldBy, LIST_PATH, LIST_VERSION, List, ListError, NotAList, NotKinds,
};
pub use crate::lock::{LOCK_VERSION, Lock, LockError, LockedPackage, LockedSource, NotALock};
use crate::message::message_for_stream;
use crate::offline::{Machine, format_refused_offline};
pub use crate::offline::{RefusedOffline, RefusedPart};
pub use crate::opening::{
    OpeningError, Request, RequestError, RequestedApproval, RunRequest, What, read_rest,
    read_version,
};
use crate::output::{OUTPUT_BOUND, Written, read_output};
use crate::owed::{Before, left_by_the_apply_before};
pub use crate::pinned::Unpinned;
use crate::pinned::format_not_pinned;
pub use crate::read::{Read, ReadError, read_records};
use crate::record::{Held, Record};
pub use crate::record::{RECORDS_KEPT, RecordError, hold_as_its_run, make_private_dir};
pub use crate::rights::{Rights, RightsError, RightsWordError};
pub use crate::run::{DroppedMade, KeptBy, TakenKept};
use crate::run::{Effect, Ending, Input, Planned, Probe, Run, Writes};
pub use crate::session::{OwnSessionError, never_wait_on, own_session};
pub use crate::set::{
    Entry, Keeper, Kept, KeptAsRoot, Others, SET_VERSION, SecretsWrote, Set, SetError, SetName,
    SetNameError, Sets, keep_until_let_go, machines_sets_dir, say_secrets_wrote,
    starts_as_root_for_a_worker,
};
pub use crate::side::{NeedsRoot, NeverAsRoot, Side, SideError};
use crate::side::{
    Sided, format_machines_side_not_granted, format_needs_root, format_never_as_root,
};
pub use crate::sources::{Source, SourcesError};
pub use crate::staged::{Holder, Project, Staged, StagedError, held_line, staged_for};
use crate::versions::Lists;

mod alone;
mod answers;
mod approval;
pub mod askpass;
mod check;
mod gone;
mod landed;
mod list;
mod lock;
mod message;
pub mod notices;
mod offline;
mod opening;
mod output;
mod owed;
mod pinned;
mod read;
mod record;
mod rights;
mod run;
mod session;
mod set;
mod side;
mod sources;
mod staged;
mod versions;

/// Inputs for [`apply`]. `root_path` is the project's directory as this
/// machine holds it, absolute and spelled one way; `plan_id` is the name of
/// the plan file in it, which [`plan_in_project`] gives both of;
/// `params_json` is an optional JSON object (validated against the plan's
/// params schema).
///
/// On the operator's machine the project's directory is the one that holds
/// `lusid.toml`. On a dev or a remote target it is where `lusid` staged the
/// plan's directory and what the plan reads of the project beside it, each
/// at its place in the project, so a plan file has the same name there.
///
/// Secrets: if `identity_path` is `Some`, `lusid-apply` loads that SSH
/// identity, reads `lusid-secrets.toml` from `secrets_dir` (defaulting to
/// `<root>/secrets`), matches the identity to an alias, and decrypts the
/// subset of `*.age` files declared for that alias. `None` skips secrets
/// entirely (plans that reference `@resource/secret` will fail at apply with a
/// missing-secret error), and so does a `secrets_dir` that holds no
/// `lusid-secrets.toml`, with the identity not read.
///
/// `guest_mode` changes the secrets path for a guest over SSH or in a dev VM:
/// skip the `lusid-secrets.toml` lookup and just decrypt every `*.age`
/// under `secrets_dir` with the single identity we were given. The host
/// has already re-encrypted ciphertexts per-target, so whatever landed in
/// `secrets_dir` is exactly the subset this guest is supposed to see.
/// Requires `identity_path` to be set.
///
/// A file sourced from under the project's secrets directory is marked as
/// a secret. That directory is `project_secrets_dir`, as this machine
/// holds the project, and `secrets_dir` with none given. A way that stages
/// the secrets beside the staged project gives it, so that the mark does
/// not rest on where the secrets were staged.
pub struct ApplyOptions {
    /// This user's directories on this machine, as the process read them
    /// when it started ([`Paths::create`]), or why they could not be
    /// read, which ends the run as it begins. The binary reads them
    /// before it changes its own environment, which a worker told it is
    /// offline does.
    pub paths: Result<Paths, PathsError>,
    pub root_path: PathBuf,
    /// Whether the project at `root_path` stays once the run has ended,
    /// or is a copy staged for this run alone. The binary reads it off
    /// what was staged for the run ([`Staged::project_at`]). A run of
    /// any mode over such a copy ends at a `linked` item once the plan is
    /// read, before any probe
    /// ([`HostPathValidationError::LinkedFromAStagedCopy`]).
    pub project: Project,
    pub plan_id: PlanId,
    pub params_json: Option<String>,
    pub identity_path: Option<PathBuf>,
    pub secrets_dir: Option<PathBuf>,
    pub project_secrets_dir: Option<PathBuf>,
    pub guest_mode: bool,
    /// What the plan reads as `system`: what the machine's entry in
    /// `lusid.toml` declares, which whoever starts the run hands it.
    /// Nothing of it is read off this machine. A run that probes holds
    /// its OS against this machine's, and is refused where they differ
    /// ([`ApplyError::OtherOs`]). The hostname is held against nothing:
    /// an entry may stand for many machines made from one image.
    pub system: System,
    /// Whether the worker was told that its machine is not booted: a root
    /// it was started inside. It is told, by `--offline`, and never
    /// detects it. A run that covers what cannot be applied to such a
    /// machine ends before any probe ([`ApplyError::RefusedOffline`]).
    /// What the process does with it beside that, its children's
    /// environment and `sudo`, is the binary's to set as it starts.
    pub offline: bool,
    /// Whether the run applies, previews or only parses.
    pub mode: Mode,
    /// The managed set the run keeps on this machine, by the name its
    /// entry in `lusid.toml` writes, which every way in hands the worker
    /// as `--set`.
    pub set: SetName,
    /// The directory a test handed the worker for the machine's sets, as
    /// `--sets`, which the worker reads and writes as itself. `None` for
    /// every run a way in starts: the machine's sets are then its own,
    /// where [`machines_sets_dir`] says, which are root's, and on
    /// Windows the administrators'.
    pub sets: Option<PathBuf>,
    /// The rights a test handed the worker to read itself as holding,
    /// as `--rights`, in place of the reading of its own process. `None`
    /// for every run a way in starts. Only a worker built for Windows
    /// reads its rights, which say its side there
    /// ([`RightsError`]): any other is refused them, by name.
    pub rights: Option<Rights>,
    /// The side of the description the worker was told to apply, as
    /// `--side`, which the local way hands on from the machine's entry.
    /// `None` for a run that applies both, and keeps its set among the
    /// machine's sets: on Windows, for a run that applies the side its
    /// worker's rights give, which an entry's side is held to
    /// ([`RightsError`]). A run told a side leaves each atom of the other.
    /// The machine's keeps its set among the machine's sets too. A
    /// user's keeps a set of the user's own, under the worker's state
    /// directory, starts no `sudo`, and is refused what it was asked for
    /// that needs root ([`ApplyError::NeedsRoot`]).
    pub side: Option<Side>,
    /// The machine's lock file, which every way in hands the worker of a
    /// locked machine as `--lock`. `None` for a machine that floats.
    pub lock: Option<PathBuf>,
    /// Whether the machine's entry says the machine is listed, which
    /// every way in hands the worker as `--listed`: a run that finds no
    /// list on its machine is then refused by name. Not read offline, as
    /// the list is not.
    pub listed: bool,
    /// The kinds the machine's entry takes, as the worker was handed
    /// them: the word after `--kinds`, read where the machine's list is
    /// ([`EntryList::told`]) and not offline. They narrow the list.
    pub kinds: Option<String>,
    /// Whether the run is the worker's own: stdout takes its stream only
    /// as far as the line that names the run, [`AppUpdate::RunStarted`],
    /// and the record alone holds every line after it. A stdout that fails
    /// before that line is a watcher that has gone, and no failure.
    /// Without it stdout takes every line, and the run ends at the first
    /// line stdout does not take ([`ApplyError::WriteStdout`]).
    pub carry_on: bool,
    /// Whether whoever started the worker is a front end that answers: it
    /// reads the stream from its first line, can show an ask, and writes
    /// its answer on the worker's stdin, one line of
    /// [`AskAnswer`](lusid_apply_stdio::AskAnswer) JSON for an ask. It is
    /// there until that stdin closes. Without it nothing is read from
    /// stdin.
    ///
    /// A run that asks is answered by a front end that attached later too,
    /// through the worker's reading mode ([`Read::Show`]). Where nobody is
    /// there when the run asks, the run ends as one that needs approval
    /// ([`ApplyError::NeedsApproval`]).
    pub answers: bool,
    /// Where a test holds the run, and none for every run a person starts.
    pub hold: Option<Hold>,
}

/// A hold on a run, for a test: the run stops once it has written its
/// first event of the name `event`, and writes no line after it, until the
/// test lets it go. So a test can do something while a run stands at a
/// point it knows, with no wait on a clock.
///
/// `gate` is a FIFO the test made. The run opens it to read, which waits
/// until the test opens it to write: the test's open returns once the run
/// is held. The run then reads once, for one byte, and whatever the read
/// gives lets it go: a byte the test wrote, or the gate's end, which comes
/// when the test closes its side.
///
/// A test on Unix writes the byte, and leaves nothing to the end: a
/// FIFO's reader on a Mac can miss an end that comes as it begins to
/// wait, and then waits for good. `lusid-apply/README.md`, "The hold",
/// has what was read.
///
/// On Windows, which has no FIFO, `gate` is a named pipe the test made, as
/// `\\.\pipe\lusid-test-gate`, which is an absolute path there. The run
/// does the same with it: its open is what the test's server end waits
/// for, and the server's closing is the gate's end.
///
/// The worker's binary reads a hold from the environment and from nothing
/// else ([`Hold::VARIABLE`]), so that a test reaches it through any
/// program that starts the worker on this machine. Nothing a person is
/// told of turns one on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    /// The name of the event to hold at, as the stream writes it: the one
    /// key of a line's `event`, as `OperationApplyStart`.
    pub event: String,

    /// The FIFO the run waits at, or on Windows the named pipe.
    pub gate: PathBuf,
}

/// Why the environment's hold could not be read.
#[derive(Error, Debug, PartialEq, Eq)]
#[error(
    "{} is {value:?}, which is no hold: it reads <event>=<path of a FIFO, or on Windows of a named pipe>, with an absolute path",
    Hold::VARIABLE
)]
pub struct NotAHold {
    /// The variable's value.
    pub value: String,
}

impl Hold {
    /// The environment variable the worker's binary reads a hold from, as
    /// `OperationApplyStart=/tmp/x/gate`.
    pub const VARIABLE: &'static str = "LUSID_APPLY_HOLD";

    /// The hold `value` asks for: an event's name, a `=`, and the gate's
    /// absolute path.
    pub fn parse(value: &str) -> Result<Self, NotAHold> {
        match value.split_once('=') {
            Some((event, gate)) if !event.is_empty() && Path::new(gate).is_absolute() => Ok(Hold {
                event: event.to_owned(),
                gate: PathBuf::from(gate),
            }),
            _ => Err(NotAHold {
                value: value.to_owned(),
            }),
        }
    }
}

/// Why the worker's `--root` and `--plan` name no plan file of a project.
#[derive(Error, Debug)]
pub enum PlanInProjectError {
    /// A path could not be made absolute against the working directory.
    #[error("failed to make the path {path:?} absolute: {source}")]
    Absolute {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A `..` of the root follows a symlink.
    #[error("the root cannot be spelled one way: {0}")]
    Root(#[source] DotDotAfterSymlink),

    /// The plan is outside the root or is the root itself, or a `..` of it
    /// follows a symlink.
    #[error("the plan {plan:?} is no plan file of the project at {root:?}: {source}")]
    Plan {
        plan: PathBuf,
        root: PathBuf,
        #[source]
        source: PlanNameError,
    },
}

/// The project's directory and the name of the plan file in it, from the
/// worker's `--root` and `--plan`. Each is made absolute against the
/// working directory and spelled one way by its text, and no symlink is
/// followed: the name is the plan's location relative to the root, the
/// same whatever the root is on this machine.
pub fn plan_in_project(root: &Path, plan: &Path) -> Result<(PathBuf, PlanId), PlanInProjectError> {
    let absolute = |path: &Path| {
        std::path::absolute(path).map_err(|source| PlanInProjectError::Absolute {
            path: path.to_path_buf(),
            source,
        })
    };
    let root = resolve_by_text(&absolute(root)?).map_err(PlanInProjectError::Root)?;
    let plan = absolute(plan)?;
    match PlanId::within(&root, &plan) {
        Ok(plan_id) => Ok((root, plan_id)),
        Err(source) => Err(PlanInProjectError::Plan { plan, root, source }),
    }
}

/// How far a run goes once the plan is a tree of atoms in epochs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Probe each epoch, and make the changes `approval` covers before
    /// the next epoch is probed.
    Apply { approval: Approval },

    /// Probe every atom of every epoch and change nothing: no ask and no
    /// operation. The run ends by sending [`AppUpdate::ChangeSet`], what
    /// the plan would change. An atom is probed before any change is
    /// made, so the answer for one in an epoch that follows a change is a
    /// prediction from what is there now.
    ///
    /// `selection` is the names of the part of the plan to cover, and
    /// empty for the whole plan: see [`Approval::Asked`].
    Preview { selection: Vec<SelectionName> },

    /// Read the machine's lock off the machine and send it, as
    /// [`AppUpdate::LockWritten`]: the preview that writes a lock. It
    /// reads the whole plan, fetches apt's lists, and changes nothing
    /// else. It probes no atom and sends no change set, and is held to
    /// no lock: the worker is handed none.
    WriteLock,

    /// Stop after planning and validation: parse the plan, expand resource
    /// params, validate host-paths, build the atoms tree, hold that atoms
    /// of one key agree and make one atom of them, and run
    /// `compute_epochs` to catch cyclic dependencies. No probes, no
    /// changes, no operations. Emits `ResourceParams`, `ResourcesStart`,
    /// `ResourcesNode`, `ResourcesComplete`, `PipelineInfo` and the final
    /// event.
    ParseOnly,
}

impl Mode {
    /// What the run is, as its name and its record say it.
    fn kind(&self) -> RunKind {
        match self {
            Mode::Apply { .. } => RunKind::Apply,
            Mode::Preview { .. } | Mode::WriteLock => RunKind::Preview,
            Mode::ParseOnly => RunKind::Parse,
        }
    }
}

/// What approves the changes of an apply. No operation is run that no
/// approval covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    /// An answer for each epoch as it comes. The run sends
    /// [`AppUpdate::EpochReady`] before the operations of each epoch that
    /// has any, and a front end that is attached as one that answers says
    /// yes or no: a yes approves what that event showed. Where none is
    /// attached, the run ends there as one that needs approval
    /// ([`ApplyError::NeedsApproval`]).
    ///
    /// `selection` is the names of the part of the plan to cover, and
    /// empty for the whole plan. With a name the run covers each atom a
    /// name names and every atom those require, and probes and changes no
    /// other. A name that names no atom fails the run before any probe
    /// ([`ApplyError::Selection`]).
    Asked { selection: Vec<SelectionName> },

    /// Each epoch as it comes, unseen: every ask is answered `Apply`, and
    /// no line is read. `selection` is as [`Asked`](Self::Asked) has it.
    Yes { selection: Vec<SelectionName> },

    /// The change set in this file, which a preview of the same plan gave:
    /// the value of its [`AppUpdate::ChangeSet`] event, as JSON. It
    /// approves the whole run before it begins. The run applies each
    /// epoch that it finds as the change set holds it, and stops before
    /// the first operation of one that it does not.
    ///
    /// It asks about one thing: an epoch in which an atom the preview
    /// could not probe turns out to change. The run sends
    /// [`AppUpdate::EpochReady`] for those changes alone, and is answered
    /// as [`Asked`](Self::Asked) is for an epoch, or ends there as one
    /// that needs approval.
    ///
    /// It takes no selection: the run covers what the change set does,
    /// the whole plan or the part the selection of its preview covers in
    /// the plan as it is now.
    ///
    /// `name` is what whoever handed the change set over calls it, where
    /// the file at `path` is a copy made for this run: a refusal names
    /// the change set by it ([`ApplyError::ChangeSet`]). With none, the
    /// change set is named by `path`.
    ChangeSet { path: PathBuf, name: Option<String> },
}

/// Why the change set an apply was given was refused, before any probe.
#[derive(Error, Debug)]
pub enum ChangeSetRefusal {
    /// The file the worker was given cannot be read. Check the path given
    /// as `--change-set`. The message holds that path, since the change
    /// set may be named as another file, the one it was copied from.
    #[error("the file the worker was given, {}, cannot be read: {source}", path.display())]
    Unread {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// It is no change set, or its digest is not that of what it holds.
    #[error("it does not read as a change set: {0}")]
    Unparsed(#[source] serde_json::Error),

    /// It is of another plan than the run's, or the plan was changed
    /// after the preview. Preview the plan as it is now.
    #[error("it is of another plan: {0}")]
    OtherPlan(#[source] OtherPlan),

    /// Its preview went on past a probe that failed: it answers failed
    /// for `atom`, the first such in the order of the keys, and for
    /// `more` others. Nothing says what an apply would do to such an
    /// atom, so the change set approves no run.
    #[error(
        "it answers failed for the atom {atom}, whose probe failed in the preview{}: a \
         change set approves a run only where every probe answered. Mend what failed, and \
         preview again",
        match more {
            0 => String::new(),
            more => format!(", and for {more} more"),
        }
    )]
    FailedProbe { atom: AtomKey, more: usize },
}

#[derive(Error, Debug)]
pub enum ApplyError {
    #[error(transparent)]
    Context(#[from] ContextError),

    /// The run reached a piece that no build for Windows holds yet.
    #[error(transparent)]
    NoWindowsCase(#[from] lusid_system::NoWindowsCase),

    /// The rights the worker holds give the run no side it can apply,
    /// or cannot be read. Nothing of the plan was read.
    #[error("refused on the rights its worker holds: {0}")]
    Rights(#[from] RightsError),

    /// This machine's OS could not be read, from `/etc/os-release` on
    /// Linux or from `sw_vers` on a Mac, or is one lusid does not know,
    /// so the declared OS is held against nothing and the run goes no
    /// further.
    #[error("failed to read this machine's OS, which the declared one is held against: {0}")]
    GetOs(#[from] GetOsError),

    /// The machine's entry declares another OS than the machine has. The
    /// plan was read for the declared one, so nothing of it is probed
    /// here.
    #[error(
        "this machine's OS is {machine}, and its entry declares {declared}: the plan is read \
         for the declared OS, so nothing was probed. Set the entry's `os` to this machine's, \
         or run the plan on the machine it declares"
    )]
    OtherOs { declared: Os, machine: Os },

    #[error("failed to parse JSON parameters: {0}")]
    JsonParameters(#[source] serde_json::Error),

    #[error("the secrets directory cannot be spelled one way: {0}")]
    SecretsDir(#[source] DotDotAfterSymlink),

    #[error("failed to parse parameters into rimu value: {0}")]
    RimuParameters(#[from] ToRimuError),

    #[error("failed to output JSON: {0}")]
    JsonOutput(#[source] serde_json::Error),

    #[error("failed to read operation stdio: {0}")]
    ReadOperationStdio(#[source] tokio::io::Error),

    #[error("failed to write to stdout: {0}")]
    WriteStdout(#[source] tokio::io::Error),

    #[error("failed to flush stdout: {0}")]
    FlushStdout(#[source] tokio::io::Error),

    /// The gate of a test's hold could not be opened or read: it is not
    /// there, or is no FIFO this user can read.
    #[error("the gate of the run's hold, {}, cannot be waited at: {source}", gate.display())]
    Hold {
        gate: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The run's record cannot be kept. No run goes on with no record:
    /// one that cannot be begun ends the run before anything of the plan
    /// is read, and a line that cannot be written ends it there.
    #[error("the run's record cannot be kept: {0}")]
    Record(#[from] RecordError),

    /// The run's managed set cannot be read, or an apply cannot keep it:
    /// it is not a set this run can trust, another run writes it, or this
    /// worker may not write the machine's sets. Raised once every refusal
    /// of the plan has passed, before any probe. A set that cannot be
    /// read is never read as no set.
    #[error("the run's managed set cannot be read or kept: {0}")]
    Set(#[from] SetError),

    /// The machine's lock cannot be used: its file is not there or is no
    /// lock, the plan wants a package it does not hold, or what the
    /// machine has installed could not be read to hold against it.
    /// Raised before any probe.
    #[error("{0}")]
    Lock(#[from] LockError),

    /// The machine's list is there and cannot be used: it cannot be
    /// read, or is no list. Or the machine's entry says the machine is
    /// listed and no list is there, or the kinds the entry takes do not
    /// read. Raised before anything of the plan is read, so before any
    /// probe, for every run on a machine that is booted. A file that is
    /// there is never read as no list.
    #[error("{0}")]
    List(#[from] ListError),

    /// The run is held to a list of kinds of change, the machine's, its
    /// entry's or both (`held`), and holds what that does not allow:
    /// `off`, never empty. `check` is the check that refused it, and so
    /// what the run had done by then.
    #[error("{}", format_off_the_list(*held, *check, *total, off))]
    OffTheList {
        held: HeldBy,
        check: ListCheck,
        total: usize,
        off: Vec<OffTheList>,
    },

    /// The machine is locked, and packages of it are installed at a later
    /// version than its lock holds: `ahead`, never empty. Lusid never
    /// takes a package back, so the run is refused, an apply and a
    /// preview alike. Raised as the core is handed what the machine has
    /// installed, before any probe of the plan, before anyone is asked
    /// for a password and before an apply becomes its set's writer.
    #[error("{}", format_ahead(ahead))]
    AheadOfLock { ahead: Vec<Differs> },

    /// The machine is locked, and the run covers a fetch that is not
    /// pinned, `fetches`, each with the item that declares it, or the
    /// machine holds a source of apt's that its lock does not,
    /// `sources`: one of the two is never empty. The run is refused, an
    /// apply and a preview alike. Raised as the core is handed what the
    /// machine's sources are, before any probe of the plan, before
    /// anyone is asked for a password and before an apply becomes its
    /// set's writer. An item a selection leaves out raises none.
    #[error("{}", format_not_pinned(fetches, sources))]
    NotPinned {
        fetches: Vec<Unpinned>,
        sources: Vec<Source>,
    },

    #[error(transparent)]
    Plan(#[from] PlanError),

    /// Two or more items declare one thing and want different things for
    /// it. Raised once the tree of atoms is built, before any probe.
    #[error(transparent)]
    KeyConflict(#[from] KeyConflict),

    /// Items that agree on a key cannot be one atom: the plan's order
    /// would then have a cycle. Raised as a key conflict is, before any
    /// probe.
    #[error("{0}")]
    MergeCycle(#[from] MergeCycle),

    /// An entry of an item's `requires` or `required_by` names nothing.
    /// Raised once the tree is sent, before the epochs are computed. The
    /// plan is mended at the entry the message names: an `id` of an item
    /// beside the one that holds it, or a key an atom of the plan has.
    #[error("{0}")]
    EntryNamesNothing(#[from] Box<EntryNamesNothing>),

    /// A plan file names a key to forget that an item of the plan
    /// declares. Raised where an entry that names nothing is, before any
    /// probe and whatever the machine's set holds. The plan is mended
    /// at the entry of `forget` the error points at, or at the item.
    #[error("{0}")]
    ForgetNamesAnAtom(#[from] Box<ForgetNamesAnAtom>),

    #[error(transparent)]
    Epoch(#[from] EpochError<PlanNodeId>),

    /// An atom's state could not be probed. `atom` is the key of the
    /// atom, already sent a `ResourceStatesNodeStart`.
    #[error("{error}")]
    ResourceState {
        #[source]
        error: ResourceStateError,
        atom: AtomKey,
    },

    /// A preview went on past each probe that failed: `failed`, never
    /// empty, each atom's key with its probe's message. The change set
    /// was sent, and answers failed for each.
    #[error("{}", format_probes_failed(failed))]
    ProbesFailed { failed: Vec<(AtomKey, String)> },

    /// An operation failed. `atoms` are the keys of the atoms it was run
    /// for, each already sent a `ResourceApplyFailed`.
    #[error("{error}")]
    OperationApply {
        #[source]
        error: OperationApplyError,
        atoms: Vec<AtomKey>,
    },

    #[error(transparent)]
    Secrets(#[from] LoadError),

    #[error("host-path validation failed: {0}")]
    HostPathValidation(#[from] HostPathValidationError),

    /// A name of the run's selection names no atom of the plan. Raised
    /// once the plan has its epochs, before any probe.
    #[error("{0}; nothing was probed")]
    Selection(#[from] NothingNamed),

    /// The worker was told its machine is not booted, and the run covers
    /// what cannot be applied to one: `refused`, never empty, each with
    /// the item that declares it. Raised as the core starts, before any
    /// probe. An item a selection leaves out raises none.
    #[error("{}", format_refused_offline(refused))]
    RefusedOffline { refused: Vec<RefusedOffline> },

    /// A package manager's version list could not be read just ahead of
    /// the first operation of that manager's the run was to start. The
    /// operation was not started: epochs applied before it stay applied.
    #[error(
        "{error}: no operation of {manager}'s was started, since the run's record would hold no \
         versions from before it"
    )]
    VersionListBefore {
        manager: PackageManager,
        #[source]
        error: VersionsError,
    },

    /// A package manager's version list could not be read as the run
    /// ended. What the run changed stays changed, and its record holds
    /// the list from before alone. It is the error of a run that had
    /// succeeded, and a warning in the log of one that ended otherwise,
    /// so its text holds of both.
    #[error(
        "{error}: what the run changed stays changed, and its record holds {manager}'s \
         versions from before its first package change and none from after its last"
    )]
    VersionListAfter {
        manager: PackageManager,
        #[source]
        error: VersionsError,
    },

    /// The run is a user's own ([`Side::User`]), which starts no `sudo`,
    /// and it was asked for what needs root: `needs`, never empty, each
    /// atom of the machine's side a name of its selection names, each
    /// `on_change` operation under `sudo` of an item it covers, or the
    /// removals the run's set says to make under it. An atom that needs
    /// root and that no name asks for is left, and refuses nothing.
    /// Raised before any probe, an apply and a preview alike, and before
    /// an apply becomes its set's writer: the set is as it was.
    #[error("{}", format_needs_root(needs))]
    NeedsRoot { needs: Vec<NeedsRoot> },

    /// The worker is root, and the run covers what never runs as root:
    /// `refused`, never empty, each `brew`, `brew-refresh` and
    /// `brew-upgrade` atom it covers, since Homebrew refuses root.
    /// Raised before any probe, an apply and a preview alike, and before
    /// the run's set is read: the set is as it was.
    #[error("{}", format_never_as_root(refused))]
    NeverAsRoot { refused: Vec<NeverAsRoot> },

    /// The plan names none of the keys the run's managed set records as
    /// made: `dropped`, never empty. A description emptied by mistake
    /// reads so, and a run that would remove every thing lusid made is
    /// refused, an apply and a preview alike. Raised as the core is
    /// handed the set, before any probe and before an apply becomes the
    /// set's writer: nothing is forgotten, and the set is as it was.
    #[error("{}", format_every_made_dropped(dropped))]
    EveryMadeDropped { dropped: Vec<DroppedMade> },

    /// The apply is held to a change set, and its removals are not as
    /// that approved: `differences`, never empty, each of a removal. It
    /// stopped before any removal and any operation. Where the change
    /// set holds a removal the run's set does not give, it is raised
    /// where [`Self::EveryMadeDropped`] is, and after it: nothing is
    /// probed or forgotten, and the set is as it was.
    #[error("{}", format_removals_not_as_approved(differences))]
    RemovalsNotAsApproved { differences: Vec<Unapproved> },

    /// A removal the run was to make would take a thing the run keeps:
    /// `taken`, never empty. The removal of a package takes every
    /// package that needs it, and one of those is one the plan still
    /// wants there, or one another set of the machine holds. Raised
    /// once the removal's probe is back, an apply and a preview alike:
    /// that removal is not made, and the run does nothing after it.
    #[error("{}", format_takes_kept(taken))]
    TakesKept { taken: Vec<TakenKept> },

    /// What is at a thing the run was to remove could not be read: the
    /// thing of `key`, which lusid made and the plan stopped naming.
    /// Nothing was removed, and no epoch was probed.
    #[error(
        "the run was to remove {key}, which lusid made and the plan stopped naming, and could not read what is there: {error}. Nothing was removed, and nothing of the plan was probed"
    )]
    RemovalState {
        key: AtomKey,
        #[source]
        error: ResourceStateError,
    },

    /// An operation that removes a thing failed: the thing of `key`,
    /// which lusid made and the plan stopped naming. Its entry stays in
    /// the run's set, and the removals before it stay done.
    #[error(
        "the removal of {key}, which lusid made and the plan stopped naming, failed: {error}. Its entry stays in the set, each removal before it stays done, and nothing of the plan was probed"
    )]
    RemovalApply {
        key: AtomKey,
        #[source]
        error: OperationApplyError,
    },

    /// The run was told to apply the machine's side ([`Side::Machine`]),
    /// and `sudo` did not grant it: `needs`, never empty, is each thing
    /// of that side the run covers. Nothing was probed or changed.
    #[error("{}", format_machines_side_not_granted(needs, &error.to_string()))]
    MachinesSideNotGranted {
        needs: Vec<NeedsRoot>,
        #[source]
        error: Box<ApplyError>,
    },

    /// The run's one step that needs root is a removal, and `sudo` did
    /// not grant it: `keys` are the things it was to remove under
    /// `sudo`, or as a preview to read there, as its set records that
    /// each item reached its thing. Nothing was probed, removed or
    /// changed.
    #[error(
        "nothing the plan names needs root, and the run was to remove under sudo, or as a preview to read there, what its managed set records as made under `sudo: true`: {}. {error}", keys.iter().map(AtomKey::to_string).collect::<Vec<_>>().join(", ")
    )]
    RemovalNotGrantedRoot {
        keys: Vec<AtomKey>,
        #[source]
        error: Box<ApplyError>,
    },

    /// The run was stopped at `resource_epoch`: a front end said no to
    /// its ask or wrote a line that is no answer there, or the run was
    /// canceled, by its name or by a signal to its process. `at` is where
    /// in the epoch it stood, and `by` what stopped it. Nothing was cut in
    /// the middle, and nothing is undone: earlier epochs stay applied, and
    /// so do the operations of this one that ran. The message says what
    /// a run after it does, `again`.
    #[error("{}", format_aborted(*resource_epoch, *total, *at, *by, *again))]
    Aborted {
        resource_epoch: usize,
        total: usize,
        at: AbortedAt,
        by: AbortedBy,
        again: Again,
    },

    /// The run has a privileged step, and the `sudo` it authenticates
    /// with could not be started or read: `sudo` is not on this machine as
    /// the worker finds it, or the system gave it no process. Nothing was
    /// probed and nothing changed.
    #[error(
        "the run has a step that needs root, and could not start sudo to authenticate, before anything was probed or changed: {0}"
    )]
    SudoNotStarted(#[source] lusid_cmd::CommandError),

    /// The run has a privileged step, and `sudo` did not grant it root as
    /// the run started. `passwords` is how many times `sudo` asked and was
    /// given a password, counted as it happened: `sudo` asks again after a
    /// wrong one, as often as the machine's sudoers allows, so more than
    /// none says that the password was wrong each time, or that `sudo`
    /// took the last and this user may not run a command as root. With
    /// none, `sudo` refused and asked for nothing. `said` is what `sudo`
    /// wrote, which says which. Nothing was probed and nothing changed.
    #[error("{}", format_sudo_not_granted(*passwords, said))]
    SudoNotGranted { passwords: usize, said: String },

    /// `sudo` asked the run for a password, and the worker cannot hold
    /// one for the run's later `sudo`s, or keep it out of a core dump.
    /// Nothing was probed and nothing changed.
    #[error(
        "sudo asks for a password, and the run cannot hold one, before anything was probed or changed: {0}"
    )]
    SudoPasswordNotHeld(#[from] askpass::HoldError),

    /// The worker cannot take the signals that stop a run, so the run did
    /// not go on: a signal would end it with no final event. The system
    /// refused the worker a signal's handler, which nothing of the plan or
    /// the project bears on, and nothing of the plan was read: run again,
    /// and look at the cause where it is refused again.
    #[error("the worker cannot take the signals that stop a run: {0}")]
    Signals(#[source] std::io::Error),

    /// The change set the run was to apply was refused. Raised once the
    /// tree of atoms is built, before any probe. `name` is what the change
    /// set is called by whoever handed it over, or else the file the
    /// worker read it from ([`Approval::ChangeSet`]).
    #[error(
        "the change set at {name} cannot be applied: {reason}. Preview again, and apply that change set."
    )]
    ChangeSet {
        name: String,
        #[source]
        reason: ChangeSetRefusal,
    },

    /// What the run found at `resource_epoch` is not what its change set
    /// approved, so it stopped before that epoch's first operation.
    /// `differences` are the atoms that are not as approved. Earlier epochs
    /// stay applied.
    #[error("{}", format_not_as_approved(*resource_epoch, *total, differences))]
    NotAsApproved {
        resource_epoch: usize,
        total: usize,
        differences: Vec<Unapproved>,
    },

    /// The run asked at `resource_epoch`, and nobody was there to answer,
    /// so it stopped before that epoch's first operation. `ask` is which
    /// ask it was. For an unknown's, `differences` are the atoms the
    /// preview could not probe that turn out to change, and the handlers
    /// their changes fire, and for an epoch's there are none. It is no
    /// failure: nothing is wrong, and nothing was done that was not
    /// approved. Earlier epochs stay applied.
    #[error("{}", format_needs_approval(*resource_epoch, *total, *ask, differences))]
    NeedsApproval {
        resource_epoch: usize,
        total: usize,
        ask: EpochAsk,
        differences: Vec<Unapproved>,
    },

    /// The run cannot be answered, so it did not go on: the road an answer
    /// travels could not be made, as the run began, and a front end that
    /// attached later could not answer its ask. Or an ask could not be
    /// given a token, at that ask, and no answer could name it.
    #[error("the run cannot be answered: {0}")]
    Answers(#[from] AnswersError),
}

impl From<MergeError> for ApplyError {
    fn from(error: MergeError) -> Self {
        match error {
            MergeError::KeyConflict(conflict) => conflict.into(),
            MergeError::Cycle(cycle) => cycle.into(),
        }
    }
}

/// The message of [`ApplyError::SudoNotGranted`]: `passwords` is how many
/// passwords `sudo` was given, and `said` what it wrote.
fn format_sudo_not_granted(passwords: usize, said: &str) -> String {
    let opening = "the run has a step that needs root, and sudo did not grant it, before anything was probed or changed.";
    let asked = match passwords {
        0 => String::new(),
        1 => " sudo asked for the password once and granted nothing: the password was wrong, or this user may not run a command as root.".to_owned(),
        times => format!(
            " sudo asked for the password {times} times and granted nothing: the password was wrong each time, or this user may not run a command as root."
        ),
    };
    format!("{opening}{asked} sudo said:\n{said}")
}

/// Build the operator-facing message for [`ApplyError::Aborted`]: where
/// the run stood and what stopped it, what stays applied, then what a
/// later run does with what this one left owed. The
/// "earlier epochs ran" suffix is dropped at epoch 0 so the message doesn't
/// claim work happened when none did; at epoch 1 only one prior epoch ran,
/// so we singularize to avoid the "epochs 1 through 1" awkwardness.
fn format_aborted(
    resource_epoch: usize,
    total: usize,
    at: AbortedAt,
    by: AbortedBy,
    again: Again,
) -> String {
    let one_based = resource_epoch + 1;
    let prior_summary = prior_epochs_summary(resource_epoch);
    let of_this_epoch = match at {
        AbortedAt::SudoAsk => {
            return format!(
                "aborted at the ask for the sudo password, before anything was probed: {}. \
                 Nothing was changed. Re-run to be asked again.",
                by.words(),
            );
        }
        AbortedAt::Removals => {
            return format!(
                "aborted in the removals of what the plan stopped naming, before the first \
                 resource epoch: {}. Each removal the run said it made stays made, and no other \
                 was made: the rest stay in the set. Nothing of the plan was probed. Re-run to \
                 go on from there.",
                by.words(),
            );
        }
        AbortedAt::Probes | AbortedAt::Ask => "No operation of that epoch was run",
        AbortedAt::Operation { .. } => {
            "Each operation of that epoch before it ran to its end and stays applied, and none \
             after it was started"
        }
    };
    let again = match again {
        Again::Preview => "Re-run to retry from this epoch.",
        Again::Apply => {
            "Re-run to retry from this epoch: the next apply fires what this run left owed."
        }
        Again::Build => {
            "No later run fires what this run left owed: a run told its machine is not booted \
             fires nothing that is owed. Run any handler it left owed in the root by hand, or \
             build into a fresh root."
        }
    };
    format!(
        "aborted at resource epoch {one_based} of {total}, {}: {}. {of_this_epoch}; \
         {prior_summary}. {again}",
        at.words(),
        by.words(),
    )
}

/// What a run after one that was aborted does with what it left owed, as
/// the aborted run's message says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Again {
    /// The run was a preview, which leaves nothing owed.
    Preview,

    /// The run applied to a machine that is booted: the next apply there
    /// fires what it left owed.
    Apply,

    /// The run was told its machine is not booted, as a build into a root
    /// is. No run fires what it left owed: a root's records name no root,
    /// so what one root is owed could fire in another.
    Build,
}

impl Again {
    /// What comes after a run that previews or not, `previews`, and was
    /// told its machine is not booted or not, `offline`.
    fn of(previews: bool, offline: bool) -> Self {
        match (previews, offline) {
            (true, _) => Self::Preview,
            (false, false) => Self::Apply,
            (false, true) => Self::Build,
        }
    }
}

/// What became of the epochs before `resource_epoch`, zero-based, in a
/// run that stopped there.
fn prior_epochs_summary(resource_epoch: usize) -> String {
    match resource_epoch {
        0 => "no earlier epochs ran".to_string(),
        1 => "epoch 1 has already been applied to the target".to_string(),
        prior_count => {
            format!("epochs 1 through {prior_count} have already been applied to the target")
        }
    }
}

/// Build the operator-facing message for [`ApplyError::NeedsApproval`].
/// For an unknown's ask it names the differences as [`Unapproved::named`]
/// does. It says that nothing is wrong: the run stopped for want of
/// someone to answer.
fn format_needs_approval(
    resource_epoch: usize,
    total: usize,
    ask: EpochAsk,
    differences: &[Unapproved],
) -> String {
    let one_based = resource_epoch + 1;
    let prior = prior_epochs_summary(resource_epoch);
    match ask {
        EpochAsk::Unknown => format!(
            "resource epoch {one_based} of {total} needs approval: {}. The change set approves \
             no such change, and nobody was there to answer the ask. No operation of that epoch \
             was run; {prior}. Preview again, and apply that change set.",
            Unapproved::named(differences),
        ),
        EpochAsk::Epoch => format!(
            "resource epoch {one_based} of {total} needs approval, and nobody was there to \
             answer the ask. No operation of that epoch was run; {prior}. Apply again where \
             someone can answer.",
        ),
        EpochAsk::Removals => "the run was to remove what the plan stopped naming and lusid \
             made, which needs approval, and nobody was there to answer the ask. Nothing was \
             removed, and nothing of the plan was probed. Apply again where someone can answer, \
             or with `--yes`."
            .to_owned(),
        EpochAsk::Sudo => format!(
            "the run has a step that needs root, sudo asked for a password, and nobody gave it. \
             A run waits {} at that ask for a person to give one at a terminal, counted from \
             the ask. Nothing was probed and nothing was changed. Run again and give the \
             password within that time, on a terminal, or run on a machine whose sudo asks \
             this user for none.",
            lusid_apply_stdio::ask_limit_words(),
        ),
    }
}

/// Build the operator-facing message for [`ApplyError::NotAsApproved`].
/// It says what was found, then names the differences as
/// [`Unapproved::named`] does, then what can have caused them, and claims
/// no cause the worker does not know.
///
/// - A difference is of no prediction: nothing the run did before it
///   probed that atom can have caused it, so the machine or the plan has
///   changed since the preview. The run made no change before the probe,
///   or the difference is a file's write that replaces other bytes than
///   approved after removals of files and of empty directories alone.
/// - An item's handlers are listed, and no atom they are listed on has a
///   difference of its own: see [`gained_on_change`].
/// - Neither of the two above: an earlier change of the run did other than
///   the preview predicted, or the machine or the plan has changed, and
///   the worker cannot tell which.
///
/// A change the preview could not know is no cause of its own here. Alone
/// in its epoch it ends no run this way: it is asked about, or ends the
/// run as [`ApplyError::NeedsApproval`].
fn format_not_as_approved(
    resource_epoch: usize,
    total: usize,
    differences: &[Unapproved],
) -> String {
    let one_based = resource_epoch + 1;
    let gained = gained_on_change(differences);
    let unpredicted = differences
        .iter()
        .any(|unapproved| unapproved.difference.predicted() == Some(false));

    let named = Unapproved::named(differences);
    let mut found = format!(
        "resource epoch {one_based} of {total} is not as its change set approved: {named}."
    );
    if unpredicted {
        found.push_str(
            " Where a difference is of no prediction, nothing the run did before it probed \
             that atom can have caused it, so the machine or the plan has changed since \
             the preview.",
        );
    }
    if !gained.is_empty() {
        let items: Vec<String> = gained.iter().map(ToString::to_string).collect();
        found.push_str(&format!(
            " Every atom that fires the `on_change` of {} changed as approved, so the plan \
             was edited since the preview: it gained that `on_change`.",
            items.join(", ")
        ));
    }
    if !unpredicted && gained.is_empty() {
        found.push_str(
            " An earlier change of this run did other than the preview predicted, or the \
             machine or the plan has changed since the preview; lusid cannot tell which.",
        );
    }
    format!(
        "{found} No operation of that epoch was run; {}. Preview again, and apply that change set.",
        prior_epochs_summary(resource_epoch),
    )
}

/// The items whose handlers a run stopped at can only have been given an
/// `on_change` after the preview, each once, in the order the differences
/// give them in.
///
/// A stop lists an item's handlers on an atom only where no approval
/// covers that atom's firing of them: the change set does not hold them
/// for the atom, and no yes to an ask covered the atom's change. A preview
/// holds the handlers of every item of which an atom would change, for
/// each such atom, and the change set held to the plan has no other
/// `on_change` for an item than the plan declares (`Approved::of`). So an
/// atom listed there that does not differ itself changed as approved, and
/// its item had no `on_change` at the preview.
///
/// It is read of the item, since the message says that every atom on
/// which the item's handlers are listed changed as approved. Where one of
/// them differs itself and another does not, the item has gained an
/// `on_change` all the same, but that sentence would be false, so the
/// message falls back to the causes it cannot tell apart, which include
/// an edited plan. An atom approved to change that was found not to fires
/// nothing, and is listed on no handler.
fn gained_on_change(differences: &[Unapproved]) -> Vec<&PlanPath> {
    let has_own = |atom: &AtomKey| {
        differences.iter().any(|unapproved| {
            &unapproved.atom == atom
                && !matches!(unapproved.difference, Difference::Handlers { .. })
        })
    };
    let mut items: Vec<&PlanPath> = Vec::new();
    for unapproved in differences {
        if let Difference::Handlers { item } = &unapproved.difference
            && !items.contains(&item)
        {
            items.push(item);
        }
    }
    items.retain(|item| {
        !differences.iter().any(|unapproved| {
            matches!(&unapproved.difference, Difference::Handlers { item: fired } if fired == *item)
                && has_own(&unapproved.atom)
        })
    });
    items
}

/// Run the full apply pipeline, streaming [`AppUpdate`]s to stdout as it
/// goes. The stream opens with its version, [`AppUpdate::StreamVersion`],
/// and ends with the final event, [`AppUpdate::RunEnded`], which says how
/// the run ended: succeeded, failed, aborted, or stopped for an approval
/// nobody was there to give. Returns `Ok(())` on success (including the
/// "no changes" case after every epoch is processed, a preview and a
/// [`Mode::ParseOnly`] run) or, for the first fatal error, its message and
/// the run's ending ([`RunNotSucceeded`]). On operation failure, an
/// `OperationApplyComplete { error: Some(..) }` is emitted before the error
/// propagates so the TUI can show which operation failed. A failed probe has
/// no such event: the final event's error names its atom.
///
/// The final event is written once, on every ending this function returns
/// from. A panic, or a process that is killed outright, writes none.
///
/// From this call on the process of an apply or a preview takes `SIGTERM`
/// and `SIGINT`, for the rest of its life: each tells the run to stop, as
/// a cancel on its road does, and the run ends as aborted with its final
/// event ([`stop_signalled`]). The stream says once that the run was told
/// to stop, by a signal or a cancel, as it is told
/// ([`AppUpdate::RunToldToStop`]). So this is called once in a process, by
/// the worker's binary, and never by a program that has its own use for
/// those signals. A run that only parses takes neither, and nor does any
/// run of a worker built for Windows, which has no `SIGTERM`: a Ctrl-C
/// that reaches that worker ends it as the system does, with no final
/// event. One told to carry on has left its console, and none reaches it.
///
/// The run's record is begun first, so that it holds every line. A run
/// whose record cannot be begun writes its version and its final event to
/// stdout alone, and reads nothing of the plan. One whose record was begun
/// writes [`AppUpdate::RunStarted`] second, whatever became of stdout.
///
/// An error's message goes on the stream through the run's redactor
/// ([`message_for_stream`]): the final event's here, and an operation's
/// end and an atom's failure in the core. The redactor holds nothing
/// until the run has decrypted its secrets, and an error that ends the run
/// before then holds no secret: none was read.
///
/// A run that did not succeed returns its error's message with the ending
/// the final event said ([`RunNotSucceeded`]), whose code the worker exits
/// with.
pub async fn apply(options: ApplyOptions) -> Result<(), RunNotSucceeded> {
    let root = options.root_path.clone();
    let plan_id = options.plan_id.clone();
    {
        let mut stream = STREAM.lock().await;
        stream.carry_on = options.carry_on;
        stream.hold = options.hold.clone();
    }
    // Taken before the record is begun, so that from the run's first line
    // a signal ends it with a final event. A run that only parses steps no
    // epoch, so nothing of it would look for a signal: it takes none, and
    // a signal ends it as the system does.
    let signalled = match options.mode {
        Mode::ParseOnly => Ok(None),
        Mode::Apply { .. } | Mode::Preview { .. } | Mode::WriteLock => {
            stop_signalled().map(Some).map_err(ApplyError::Signals)
        }
    };
    let begun = begin(&options).await;
    // The run's redactor, which the run fills once it has decrypted its
    // secrets, and which is read here once the run has returned, for the
    // final event.
    let mut redactor = Redactor::empty();
    // The version opens the stream, before anything of the plan is read,
    // so a reader knows what it reads however the run goes on.
    let opened = emit(AppUpdate::StreamVersion {
        version: STREAM_VERSION,
    })
    .await;
    let result = match begun {
        // What the run is goes to its record as the second line, whatever
        // became of stdout on the first, so every record says it.
        Ok(begun) => {
            let name = begun.start.run.clone();
            let started = emit(AppUpdate::RunStarted(begun.start)).await;
            match opened.and(started).and(signalled) {
                Ok(signalled) => {
                    let began = Began {
                        paths: begun.paths,
                        records: begun.records,
                        name,
                        change_set: begun.change_set,
                        before: begun.before,
                    };
                    let (cancel_read, canceled) = watch::channel(false);
                    let told = ToldToStop {
                        signalled: signalled.clone(),
                        canceled,
                    };
                    let run = run(options, began, signalled, cancel_read, &mut redactor);
                    told.through(run).await
                }
                Err(error) => Err(error),
            }
        }
        Err(error) => opened.and(Err(error)),
    };
    let ending = run_ending(&result, &root, &plan_id, read_plan_source, &redactor);
    let written = emit(AppUpdate::RunEnded(ending.clone())).await;
    match (result, written) {
        (Ok(_), Ok(())) => Ok(()),
        // The run's own error is the one to return, ahead of a final event
        // that could not be written. A run that broke on its stdout fails
        // there again.
        (Err(error), _) => Err(RunNotSucceeded {
            message: message_for_stream(&error, &redactor),
            ending,
        }),
        // The run succeeded, and nothing that reads its stdout or its
        // record was told so, or its record says so and could not be synced
        // to the disk: it ends as the error of that write ends a run.
        (Ok(_), Err(error)) => Err(RunNotSucceeded {
            message: message_for_stream(&error, &redactor),
            ending: error_ending(&error, &root, &plan_id, read_plan_source, &redactor),
        }),
    }
}

/// The line a worker started with `--session` opens its stdout with, its
/// newline included: its own version of the stream, as a stream's first
/// line says it. The worker writes it as it starts, before it has read
/// anything, so a sender reads which version the box speaks whatever
/// becomes of the session. Everything after it is what the start writes
/// with no session: a run's stream, the listing, or a record's lines.
pub fn session_version_line() -> Vec<u8> {
    let version = AppUpdate::StreamVersion {
        version: STREAM_VERSION,
    };
    let mut line = serde_json::to_vec(&Sequenced::at(0, Timestamp::now(), version))
        .expect("a version's line is JSON");
    line.push(b'\n');
    line
}

/// End a session that is refused in its opening: write the stream of a
/// run that never began, its version and its final event, to stdout
/// alone, and return what the worker exits by. The final event is a
/// failure of the kind [`RunErrorKind::Session`], which holds `part`, the
/// part that was refused, and `message`. No record is begun.
///
/// A stdout that takes neither line is a sender that has gone, and no
/// failure: the worker's log and its exit code say the same.
pub async fn refuse_session(part: SessionPart, message: String) -> RunNotSucceeded {
    let ending = RunEnding::Failed {
        error: RunError {
            kind: RunErrorKind::Session { part },
            message: message.clone(),
        },
    };
    let written = emit_together(vec![
        AppUpdate::StreamVersion {
            version: STREAM_VERSION,
        },
        AppUpdate::RunEnded(ending.clone()),
    ])
    .await;
    if let Err(error) = written {
        debug!(%error, "the sender of a refused session does not read its refusal");
    }
    RunNotSucceeded { message, ending }
}

/// A run that did not succeed: the message of the error it ended on, and
/// how it is said to have ended, which is what the final event holds.
///
/// The worker exits with [`RunEnding::exit_code`] of `ending`, the code a
/// reader of the run's record gives the final event, so one table gives a
/// run's code to its worker and to every reader. A run that succeeded
/// whose final event could not be written, or could not be synced to the
/// disk in its record, is one too: its `ending` is the one the error of
/// that write or sync makes, which no line holds.
#[derive(Debug)]
pub struct RunNotSucceeded {
    /// The message of the error the run ended on, as the stream holds
    /// one: the run's secrets are redacted in it. The worker logs it, so
    /// its log's line for the error holds what the final event does. The
    /// error itself is not handed on: its own text is not redacted.
    pub message: String,

    /// How the run is said to have ended, which the worker's exit code is
    /// read from.
    pub ending: RunEnding,
}

/// What a run has once it has begun: its record is open, and it knows what
/// to say of itself.
struct Begun {
    /// This user's directories on this machine, which the record's was
    /// read from.
    paths: Paths,

    /// The records' directory, held open since the run made sure of it:
    /// the run's record was begun through it, and its road is made
    /// through it.
    records: Held,

    /// What the run says of itself, as its second event.
    start: RunStart,

    /// The change set of an apply held to one, as it read.
    change_set: Option<Result<ChangeSet, ChangeSetRefusal>>,

    /// What the apply before left owed, as an apply or a preview on a
    /// machine that is booted read it while it began, and `None` for
    /// every other run, which reads no record.
    before: Option<Before>,
}

/// What a run that has said what it is goes on with: what [`begin`] found,
/// less what the run said of itself.
struct Began {
    /// This user's directories on this machine.
    paths: Paths,

    /// The records' directory, as the run holds it.
    records: Held,

    /// The run's name.
    name: RunName,

    /// The change set of an apply held to one, as it read.
    change_set: Option<Result<ChangeSet, ChangeSetRefusal>>,

    /// What the apply before left owed, as [`Begun::before`] has it.
    before: Option<Before>,
}

/// Begin the run: begin its record, under the name the run then has, and
/// work out what the run says of itself. Nothing of the plan is read.
///
/// An apply reads what the apply before it left owed, under the lock it
/// begins under ([`left_by_the_apply_before`]), and so does a preview,
/// which shows what an apply would fire of it. A run told its machine is
/// not booted reads no record: a build's records name no root, so what
/// one root is owed could fire in another. Neither does a parse, which
/// reads nothing of a machine.
///
/// An apply held to a change set covers the selection of that change set,
/// and names the change set by its digest, so its file is read here. One
/// that does not read fails the run once the tree of atoms is built.
async fn begin(options: &ApplyOptions) -> Result<Begun, ApplyError> {
    let paths = options.paths.clone().map_err(ContextError::from)?;
    // The run's one open of its records' directory: nothing of it is
    // opened by its path after.
    let records = Held::make(&record::records_dir(&paths))?;
    let reads_what_is_owed =
        matches!(options.mode, Mode::Apply { .. } | Mode::Preview { .. }) && !options.offline;
    let (name, record, before) = Record::begin(
        &records,
        options.mode.kind(),
        Timestamp::now(),
        RECORDS_KEPT,
        |applies| reads_what_is_owed.then(|| left_by_the_apply_before(&records, applies)),
    )
    .await?;
    STREAM.lock().await.record = Some(record);

    let plan = options.plan_id.name();
    let (start, change_set) = match &options.mode {
        Mode::Apply {
            approval: Approval::Asked { selection } | Approval::Yes { selection },
        }
        | Mode::Preview { selection } => (RunStart::new(name, plan, selection.clone()), None),
        Mode::Apply {
            approval: Approval::ChangeSet { path, .. },
        } => {
            let read = read_change_set(path).await;
            let start = match &read {
                Ok(change_set) => RunStart::held_to(name, plan, change_set),
                Err(_) => RunStart::new(name, plan, Vec::new()),
            };
            (start, Some(read))
        }
        Mode::ParseOnly | Mode::WriteLock => (RunStart::new(name, plan, Vec::new()), None),
    };
    Ok(Begun {
        paths,
        records,
        start,
        change_set,
        before,
    })
}

/// How a run that returned `result` ended, as the final event says it. An
/// `Ok` holds whether the run changed anything. Kept as an exhaustive
/// `match` so a new error variant is given its kind on purpose. The kind
/// is what gives a failed run its exit code ([`RunEnding::exit_code`]):
/// `Environment` is every error that exits 2 but a selection that names
/// nothing and an apply refused beside one in flight, which each have a
/// kind of their own. An abort is no failure, and neither is a run that
/// needs approval: each is an ending of its own.
///
/// A plan error says where it is. `root` is the project's directory,
/// `plan_id` is the plan the run was given, and `read_source` returns the
/// text of the plan file at a location, which turns a span's offsets into
/// lines and columns.
///
/// A failed run's message goes through `redactor`, the run's
/// ([`message_for_stream`]).
fn run_ending(
    result: &Result<bool, ApplyError>,
    root: &Path,
    plan_id: &PlanId,
    read_source: impl Fn(&str) -> Option<String>,
    redactor: &Redactor,
) -> RunEnding {
    match result {
        Ok(had_changes) => RunEnding::Succeeded {
            had_changes: *had_changes,
        },
        Err(error) => error_ending(error, root, plan_id, read_source, redactor),
    }
}

/// How a run that `error` ended is said to have ended, as [`run_ending`]
/// says it of a run that returned the error.
fn error_ending(
    error: &ApplyError,
    root: &Path,
    plan_id: &PlanId,
    read_source: impl Fn(&str) -> Option<String>,
    redactor: &Redactor,
) -> RunEnding {
    let kind = match error {
        ApplyError::Aborted {
            resource_epoch,
            at,
            by,
            ..
        } => {
            return RunEnding::Aborted {
                resource_epoch: *resource_epoch,
                at: *at,
                by: *by,
            };
        }
        ApplyError::NeedsApproval {
            resource_epoch,
            ask,
            differences,
            ..
        } => {
            return RunEnding::NeedsApproval {
                resource_epoch: *resource_epoch,
                ask: *ask,
                differences: differences.clone(),
            };
        }

        ApplyError::Record(RecordError::ApplyInFlight { run, .. }) => {
            RunErrorKind::ApplyInFlight { run: run.clone() }
        }
        ApplyError::Context(_)
        | ApplyError::NoWindowsCase(_)
        | ApplyError::Rights(_)
        | ApplyError::GetOs(_)
        | ApplyError::OtherOs { .. }
        | ApplyError::JsonParameters(_)
        | ApplyError::SecretsDir(_)
        | ApplyError::RimuParameters(_)
        | ApplyError::JsonOutput(_)
        | ApplyError::ReadOperationStdio(_)
        | ApplyError::WriteStdout(_)
        | ApplyError::FlushStdout(_)
        | ApplyError::Hold { .. }
        | ApplyError::Signals(_)
        | ApplyError::SudoNotStarted(_)
        | ApplyError::SudoNotGranted { .. }
        | ApplyError::RemovalNotGrantedRoot { .. }
        | ApplyError::MachinesSideNotGranted { .. }
        | ApplyError::SudoPasswordNotHeld(_)
        | ApplyError::Answers(_)
        | ApplyError::Set(_)
        | ApplyError::Lock(_)
        | ApplyError::List(_)
        | ApplyError::AheadOfLock { .. }
        | ApplyError::VersionListBefore { .. }
        | ApplyError::VersionListAfter { .. }
        | ApplyError::Record(_) => RunErrorKind::Environment,

        ApplyError::Plan(error) => plan_error_kind(error, root, plan_id, read_source),
        // The plan's where it holds a fetch that is not pinned: the
        // message names each item, and the kind the plan file of the
        // first. A source of the machine's alone is the machine's.
        ApplyError::NotPinned { fetches, .. } => match fetches.first() {
            Some(unpinned) => RunErrorKind::Plan {
                file: unpinned.item.file(),
                span: None,
            },
            None => RunErrorKind::Environment,
        },
        // A plan error that points at no span: the message names each
        // item, and the kind the plan file of the first.
        ApplyError::RefusedOffline { refused } => RunErrorKind::Plan {
            file: refused
                .first()
                .map_or_else(|| plan_id.name(), |refused| refused.item.file()),
            span: None,
        },
        // The plan's too, with no span: the message names each item, and
        // the kind the plan file of the first, or the run's own where a
        // removal is all that needs root.
        ApplyError::NeedsRoot { needs } => RunErrorKind::Plan {
            file: needs
                .iter()
                .find_map(|needs| match needs {
                    NeedsRoot::Item { item, .. } => Some(item.file()),
                    NeedsRoot::Removal { .. } => None,
                })
                .unwrap_or_else(|| plan_id.name()),
            span: None,
        },
        // The plan's, with no span: the message names each item, and the
        // kind the plan file of the first.
        ApplyError::NeverAsRoot { refused } => RunErrorKind::Plan {
            file: refused
                .first()
                .map_or_else(|| plan_id.name(), |refused| refused.item.file()),
            span: None,
        },
        // The plan's too, and it points at no span: what it stopped
        // naming is in no file. The message names each key.
        ApplyError::EveryMadeDropped { .. } => RunErrorKind::Plan {
            file: plan_id.name(),
            span: None,
        },
        // The plan's as well, with no span: the plan stopped naming a
        // package, or wants one gone, that a thing it keeps needs.
        ApplyError::TakesKept { .. } => RunErrorKind::Plan {
            file: plan_id.name(),
            span: None,
        },
        // The plan's, at the entry of `forget`.
        ApplyError::ForgetNamesAnAtom(error) => {
            match place(&error.forget.span, root, &read_source) {
                Some((file, span)) => RunErrorKind::Plan { file, span },
                None => RunErrorKind::Plan {
                    file: error.forget.plan_id.name(),
                    span: None,
                },
            }
        }
        // Of no epoch: the removals are ahead of the first, which the
        // run had not begun, and each difference says it is a removal's.
        ApplyError::RemovalsNotAsApproved { differences } => RunErrorKind::NotAsApproved {
            resource_epoch: 0,
            differences: differences.clone(),
        },
        ApplyError::RemovalState { key, .. } | ApplyError::RemovalApply { key, .. } => {
            RunErrorKind::Removal { key: key.clone() }
        }
        ApplyError::KeyConflict(conflict) => RunErrorKind::KeyConflict {
            key: conflict.key.clone(),
            places: conflict
                .places
                .iter()
                .map(|place| ConflictPlace {
                    path: place.path.clone(),
                    file: place.file(),
                })
                .collect(),
        },
        ApplyError::MergeCycle(_) | ApplyError::EntryNamesNothing(_) | ApplyError::Epoch(_) => {
            RunErrorKind::Dependencies
        }
        ApplyError::Secrets(_) => RunErrorKind::Secrets,
        ApplyError::HostPathValidation(error) => {
            let (file, span) = source_place(error.span(), root, &read_source);
            RunErrorKind::HostPath { file, span }
        }
        ApplyError::Selection(nothing_named) => RunErrorKind::Selection {
            names: nothing_named.names.clone(),
        },
        ApplyError::ResourceState { atom, .. } => RunErrorKind::Probe { atom: atom.clone() },
        ApplyError::ProbesFailed { failed } => RunErrorKind::Probes {
            atoms: failed.iter().map(|(atom, _)| atom.clone()).collect(),
        },
        ApplyError::OperationApply { atoms, .. } => RunErrorKind::Operation {
            atoms: atoms.clone(),
        },
        ApplyError::ChangeSet { .. } => RunErrorKind::ChangeSet,
        ApplyError::OffTheList { check, off, .. } => RunErrorKind::OffTheList {
            check: *check,
            off: off.clone(),
        },
        ApplyError::NotAsApproved {
            resource_epoch,
            differences,
            ..
        } => RunErrorKind::NotAsApproved {
            resource_epoch: *resource_epoch,
            differences: differences.clone(),
        },
    };
    RunEnding::Failed {
        error: RunError {
            kind,
            message: message_for_stream(error, redactor),
        },
    }
}

/// The message of a run its machine's list refused: which check refused
/// it and what the run had done by then, each thing off the list, never
/// cut, and the mend.
fn format_off_the_list(held: HeldBy, check: ListCheck, total: usize, off: &[OffTheList]) -> String {
    let named: Vec<String> = off.iter().map(|off| format!("\n  - {off}")).collect();
    let (found, done) = match check {
        ListCheck::Whole {} => (
            "the run holds".to_owned(),
            "The whole run is refused: nothing was removed and no operation was run".to_owned(),
        ),
        ListCheck::Removals {} => (
            "the run's removals, as it read them again, hold".to_owned(),
            "The run is refused: nothing was removed and no operation was run".to_owned(),
        ),
        ListCheck::Epoch { resource_epoch } => (
            format!(
                "resource epoch {} of {total}, as the run found it, holds",
                resource_epoch + 1
            ),
            format!(
                "No operation of that epoch was run; {}",
                prior_epochs_summary(resource_epoch)
            ),
        ),
    };
    // What holds the run, what does not allow the things, and what is
    // changed beside the description.
    let (holds, by, mend) = match held {
        HeldBy::Machine => (
            format!("this machine holds a list of the kinds of change it takes, {LIST_PATH}"),
            "the list does not allow",
            "or the machine's list, which no run of lusid's changes",
        ),
        HeldBy::Both => (
            format!(
                "this machine holds a list of the kinds of change it takes, {LIST_PATH}, which \
                 the `kinds` of its entry in `lusid.toml` narrow"
            ),
            "the list and the entry's `kinds` do not both allow",
            "or the entry's `kinds`, which only narrow the machine's list, or the machine's \
             list, which no run of lusid's changes",
        ),
        HeldBy::Entry => (
            format!(
                "this machine's entry in `lusid.toml` holds its runs to the `kinds` it takes, \
                 and the machine holds no list at {LIST_PATH}"
            ),
            "the entry's `kinds` do not allow",
            "or the entry's `kinds`",
        ),
    };
    format!(
        "{holds}, and {found} {} thing(s) {by}:{}\n{done}. A fresh preview mends nothing: \
         change the description so that it holds none of these, {mend}.",
        off.len(),
        named.concat(),
    )
}

/// The most failed probes the message of a preview's ending names. The
/// change set holds each.
const MOST_PROBES_NAMED: usize = 8;

/// The message of a preview that went on past the probes of `failed`:
/// how many failed, the first [`MOST_PROBES_NAMED`] with their messages,
/// what the change set holds of them, and the way through.
fn format_probes_failed(failed: &[(AtomKey, String)]) -> String {
    debug_assert!(
        !failed.is_empty(),
        "a preview ends so for a probe that failed"
    );
    let named: Vec<String> = failed
        .iter()
        .take(MOST_PROBES_NAMED)
        .map(|(atom, error)| format!("{atom}: {error}"))
        .collect();
    let more = match failed.len().saturating_sub(MOST_PROBES_NAMED) {
        0 => String::new(),
        more => format!("; and {more} more"),
    };
    format!(
        "the probe of {} atom(s) failed, and the preview went on past each: {}{more}. The \
         change set answers failed for each, unknown for each atom that requires one, and for \
         every other atom what its probe found. Nothing was changed, and no apply is held to \
         this change set. Mend what failed, and preview again.",
        failed.len(),
        named.join("; "),
    )
}

/// The message of a run refused because its plan names none of the keys
/// its managed set records as made, `dropped`: each key with where the
/// plan last declared it and the other sets that hold it, what the
/// refusal left as it was, and the two roads out.
fn format_every_made_dropped(dropped: &[DroppedMade]) -> String {
    debug_assert!(!dropped.is_empty(), "a run is refused for a key it dropped");
    let keys: Vec<String> = dropped
        .iter()
        .map(|dropped| {
            let paths: Vec<String> = dropped.paths.iter().map(PlanPath::to_string).collect();
            let held = match dropped.sets.as_slice() {
                [] => String::new(),
                [set] => format!(", held too by the set {set}"),
                sets => format!(", held too by the sets {}", sets.join(" and ")),
            };
            format!("{} ({}){held}", dropped.key, paths.join(", "))
        })
        .collect();
    format!(
        "the plan names none of the {} thing(s) that its managed set records as made by lusid \
         and that it does not name to forget, as a description emptied by mistake would: {}. A run that would remove every thing lusid \
         made is refused: nothing was probed, nothing is forgotten, and the set is as it was. \
         There are two roads out. To have a thing removed, keep its item and say so in it, as \
         a file's `state: \"absent\"` does. To have lusid leave a thing and forget it, name \
         its key in the plan file's `forget`, a list of keys beside `setup`, as `forget: \
         [\"{}\"]`",
        dropped.len(),
        keys.join("; "),
        dropped
            .first()
            .map_or_else(String::new, |dropped| dropped.key.to_string()),
    )
}

/// The message of a run refused because a removal would take a thing it
/// keeps, `taken`: each such thing with the removal that takes it and
/// what keeps it, what the refusal left undone, and the roads out.
fn format_takes_kept(taken: &[TakenKept]) -> String {
    debug_assert!(!taken.is_empty(), "a run is refused for a thing it keeps");
    let named: Vec<String> = taken
        .iter()
        .map(|TakenKept { removed, taken, by }| {
            let kept = match by {
                KeptBy::Plan { paths } => {
                    let paths: Vec<String> = paths.iter().map(PlanPath::to_string).collect();
                    format!("which the plan still names ({})", paths.join(", "))
                }
                KeptBy::Sets { sets } => match sets.as_slice() {
                    [set] => format!("which the set {set} holds"),
                    sets => format!("which the sets {} hold", sets.join(" and ")),
                },
            };
            format!("the removal of {removed} would take {taken}, {kept}")
        })
        .collect();
    format!(
        "a removal would take {} thing(s) that this machine keeps: {}. A package is removed \
         with every package that needs it, and with those its install added that nothing left \
         needs, so the run stops here: no such removal was made, and the run did nothing after \
         it found this. To have the package removed, have the plan stop wanting what needs it, \
         or want that gone as well. To keep a package the plan stopped naming, name it again, \
         or name its key in the plan file's `forget` to have lusid leave it and forget it. To \
         keep one an item wants gone, drop that item's `state: \"absent\"`.",
        taken.len(),
        named.join("; "),
    )
}

/// The message of an apply held to a change set whose removals are not
/// as that approved: the differences as [`Unapproved::named`] names them,
/// what can have caused them, what the stop left undone, and the way
/// through.
fn format_removals_not_as_approved(differences: &[Unapproved]) -> String {
    format!(
        "what the run would remove is not as its change set approved: {}. A removal is made \
         before the run's first change, so the machine, its managed set or the plan has changed \
         since the preview. Nothing was removed, and no operation was run. Preview again, and \
         apply that change set.",
        Unapproved::named(differences)
    )
}

/// The kind of a plan error, which holds where the error is: the plan file,
/// by its name, and the span in it where the error carries one. The file is
/// the one the span names, and for an error with no span the plan it arose
/// in.
///
/// A span whose file has no name in the project has offsets nothing can
/// turn into a line, so that error names the plan it arose in alone.
fn plan_error_kind(
    error: &PlanError,
    root: &Path,
    plan_id: &PlanId,
    read_source: impl Fn(&str) -> Option<String>,
) -> RunErrorKind {
    match error
        .span()
        .and_then(|span| place(&span, root, &read_source))
    {
        Some((file, span)) => RunErrorKind::Plan { file, span },
        None => RunErrorKind::Plan {
            file: error.plan_id(plan_id).name(),
            span: None,
        },
    }
}

/// Where the plan writes a source an error names, as a plan error's kind
/// holds where the error is: the plan file, by its name, and the place in
/// it, from the error's `span`. A source written in no file is placed
/// nowhere, and so is an error that reached no source. A host-path error
/// is placed so.
fn source_place(
    span: Option<Span>,
    root: &Path,
    read_source: &impl Fn(&str) -> Option<String>,
) -> (Option<String>, Option<SourceSpan>) {
    match span.and_then(|span| place(&span, root, read_source)) {
        Some((file, span)) => (Some(file), span),
        None => (None, None),
    }
}

/// Where `span` is: the plan file it is in, by its name, and the span as
/// lines and columns where the file reads again. `None` for a span in a
/// file with no name in the project. A span in no file is the caller's to
/// drop first, as `PlanError::span` and `HostPathValidationError::span` do.
///
/// A span names its file by where the file is, in the project at `root`,
/// and `read_source` reads it there.
fn place(
    span: &Span,
    root: &Path,
    read_source: &impl Fn(&str) -> Option<String>,
) -> Option<(String, Option<SourceSpan>)> {
    let source = span.source();
    let file = match PlanId::of_source(root, &source) {
        Ok(plan_id) => plan_id.name(),
        // Every plan file is read from under the root, so no span is in a
        // file outside it. Were one, where the file is stays off the wire.
        Err(name_error) => {
            debug_assert!(false, "a span's source {source} has no name: {name_error}");
            warn!(%source, error = %name_error, "an error's file has no name in the project: the final event gives the error no place");
            return None;
        }
    };
    let span = read_source(source.as_str()).map(|text| source_span(&text, span));
    Some((file, span))
}

/// `span` in `source`, as lines and columns.
///
/// A rimu span is a byte range of its source, and its end of input is the
/// empty span at the source's byte length (rimu-parse 487bacc, `src/lib.rs`,
/// `parse_block`, and `src/lexer/line.rs`, `spanned_chars`).
fn source_span(source: &str, span: &Span) -> SourceSpan {
    SourceSpan {
        start: source_position(source, span.start()),
        end: source_position(source, span.end()),
    }
}

/// The text of the plan file at `file`, read again to place an error in it.
/// The run has ended by now, so one blocking read holds nothing up.
fn read_plan_source(file: &str) -> Option<String> {
    std::fs::read_to_string(file)
        .inspect_err(|error| {
            warn!(
                file,
                %error,
                "could not read the plan file again to place its error: the final event names the file alone"
            );
        })
        .ok()
}

/// The line and column of the byte `offset` in `source`, each counted from
/// 1, the column in characters.
///
/// The column is one more than the count of the line's characters that end
/// at or before the offset. So an offset inside a character is that
/// character's place, and one at or past the line's end, or past the
/// source's, is one past the line's last character. Neither slices off a character's
/// boundary: the worker places an error after its run has failed, and must
/// not panic there.
fn source_position(source: &str, offset: usize) -> SourcePosition {
    let mut line = 1;
    let mut line_start = 0;
    for (index, _) in source.match_indices('\n') {
        if index >= offset {
            break;
        }
        line += 1;
        line_start = index + 1;
    }
    let text = source[line_start..].lines().next().unwrap_or_default();
    let into_line = offset - line_start;
    let before = text
        .char_indices()
        .take_while(|(index, character)| index + character.len_utf8() <= into_line)
        .count();
    SourcePosition {
        line,
        column: before + 1,
    }
}

/// The pipeline itself, without the final event. `Ok` holds whether the run
/// changed anything, which a preview and a [`Mode::ParseOnly`] run never
/// do. `began` is what [`begin`] found. `signalled` says once a signal has told the worker to stop
/// ([`stop_signalled`]), for a run that steps its epochs, and `cancel_read`
/// is what the run's listener tells once it has read a cancel.
///
/// `redactor` is the caller's, to make the final event with: it is filled
/// here once the run's secrets are decrypted, so it holds them however the
/// run then ends.
async fn run(
    options: ApplyOptions,
    began: Began,
    signalled: Option<watch::Receiver<bool>>,
    cancel_read: watch::Sender<bool>,
    redactor: &mut Redactor,
) -> Result<bool, ApplyError> {
    let Began {
        paths,
        records,
        name,
        change_set,
        before,
    } = began;
    info!("starting");
    let ApplyOptions {
        paths: _,
        root_path,
        project,
        plan_id,
        params_json,
        identity_path,
        secrets_dir,
        project_secrets_dir,
        guest_mode,
        system,
        offline,
        mode,
        set,
        sets,
        rights,
        side,
        lock,
        listed,
        kinds,
        carry_on: _,
        answers,
        hold: _,
    } = options;

    // What a set says of the plan file that last wrote it, and what a
    // handler that is owed is matched to its plan by.
    let plan_name = plan_id.name();
    // What an apply carries in, ahead of anything it reads of the plan:
    // so the record of an apply that stops anywhere after this line holds
    // everything owed on the machine. The core is handed the items of the
    // run's own plan file. A preview is handed the same, to show what an
    // apply would fire, and carries nothing: it writes no such line, so
    // no later run reads anything of what is owed from its record.
    let owed = match before {
        Some(before) => {
            let (event, owed) = before.carried_into(&plan_name);
            if matches!(mode, Mode::Apply { .. }) {
                emit(event).await?;
            }
            owed
        }
        None => Vec::new(),
    };

    // Before anything of the plan is read: a plan read for another OS
    // than this machine's is probed nowhere. A run that only parses
    // probes nothing: like a check, it reads nothing of this machine, so
    // it holds the declared OS against none.
    //
    // The rights the worker holds are read here too, where its system's
    // worker reads them, and say the run's side there: a run they give
    // no side is refused before anything of the plan is read.
    let (rights, side) = match mode {
        Mode::ParseOnly => (None, side),
        Mode::Apply { .. } | Mode::Preview { .. } | Mode::WriteLock => {
            let machine = Os::get().await?;
            if machine != system.os {
                return Err(ApplyError::OtherOs {
                    declared: system.os,
                    machine,
                });
            }
            if matches!(mode, Mode::WriteLock) {
                lock::is_read_off_a_machine_by_a_worker_for(lusid_system::OsKind::BUILT_FOR)?;
            }
            let held = rights::held_on(lusid_system::OsKind::BUILT_FOR, rights, rights::read)?;
            // An administrator's worker has the rights from its start:
            // what a worker for Unix starts under `sudo`, it starts
            // itself.
            if held == Some(Rights::Administrator) {
                lusid_cmd::holds_an_administrator_s_rights();
            }
            (held, rights::side_by(side, held)?)
        }
    };

    // A locked machine runs only against its lock: a file that is not
    // there, or is no lock, ends the run before anything of the plan is
    // read.
    let lock = lock.as_deref().map(Lock::read).transpose()?;

    // A machine that holds a list is held to it, and the worker reads
    // the one file, whatever it was told: no argument names another. A
    // file that is there and is no list ends the run here, before
    // anything of the plan is read, a run that only parses among them.
    // A build into a root reads none: it applies the whole description.
    //
    // What the machine's entry says of the list is read here too, and
    // only here: the entry's kinds narrow the list, and an entry that
    // says the machine is listed refuses a machine with no file. A
    // build reads neither, as it reads no list.
    let held = match offline {
        true => None,
        false => EntryList::told(listed, kinds.as_deref())?
            .held_on(lusid_system::OsKind::BUILT_FOR, List::of_the_machine)?,
    };
    let (list, held_by) = match held {
        Some((list, held_by)) => (Some(list), held_by),
        None => (None, HeldBy::Machine),
    };
    if let Some(list) = &list {
        info!(
            kinds = list.len(),
            by = ?held_by,
            "the run is held to a list of kinds: {LIST_PATH}, the `kinds` of the machine's entry, or both"
        );
    }

    // Who this run hears from: whoever answers its asks, and whoever
    // cancels it. The road is made before anything of the plan is read, so
    // a front end that attaches while the plan is read finds it, and a
    // cancel written then is read as the first epoch begins. It is
    // listened on to the end of the run, and removed with it. A run that
    // only parses steps no epoch, and has none.
    //
    // Whoever started the worker with `--answers` answers on its stdin,
    // in every run that may ask: an apply's asks about a change, and the
    // password's ask of an apply and of a preview, which `--yes` answers
    // not.
    let road = || Road::open(records, &name).map(Some);
    let stdin = || answers.then(Answers::stdin).transpose();
    let heard = match &mode {
        Mode::ParseOnly => None,
        Mode::Apply {
            approval: Approval::Yes { .. },
        } => Some(Answers::yes(stdin()?, road()?)),
        Mode::Preview { .. }
        | Mode::WriteLock
        | Mode::Apply {
            approval: Approval::Asked { .. } | Approval::ChangeSet { .. },
        } => Some(Answers::of(stdin()?, road()?, Monotonic::start())),
    };
    let listener = heard
        .map(|heard| Listener::start(heard, cancel_read))
        .transpose()?;

    let mut ctx = Context::with_paths(&root_path, paths);
    let mut store = Store::new(ctx.paths().cache_dir());
    // Resolve secrets_dir to <root>/secrets by default. Only consulted when
    // an identity is supplied - without one, there's no key to decrypt with
    // so the directory's existence is irrelevant.
    let secrets_dir = secrets_dir.unwrap_or_else(|| root_path.join("secrets"));
    let secrets_dir_for_mark =
        secrets_dir_for_mark(project_secrets_dir.as_deref().unwrap_or(&secrets_dir))
            .map_err(ApplyError::SecretsDir)?;
    // The redactor is built alongside `Secrets`, for an operation's output
    // and every error's message from here on. It holds `Arc` clones of the
    // plaintexts, so moving `secrets` into `ctx` after is safe.
    let secrets = Secrets::load(&secrets_dir, identity_path.as_deref(), guest_mode).await?;
    *redactor = secrets.redactor();
    ctx.set_secrets(secrets);
    // A locked machine's install holds each file it downloads to the
    // lock, so the operations are handed what the lock holds.
    if let Some(lock) = &lock {
        ctx.set_locked(lock.locked());
    }

    let PlanRead {
        atoms,
        requires,
        atom_epochs,
        sources: _,
        linked,
        forget,
    } = read_plan(
        PlanSource {
            root_path: &root_path,
            plan_id,
            params_json,
            secrets_dir: &secrets_dir_for_mark,
            system: &system,
            lock: lock.as_ref(),
        },
        &mut store,
        emit,
    )
    .await?;
    // Before any probe, and for a parse too: a link into a project this
    // run removes as it ends would lead to nothing.
    holds_in(project, linked)?;
    // What the machine is held to: the packages its atoms hold to the
    // lock, and none on a machine that floats. A package an item wants
    // gone is held to no version.
    let held_to_the_lock = lock::held_in(&atoms);
    let epochs_count = atom_epochs.len();
    let atom_epochs: Vec<Vec<(usize, Resource)>> = atom_epochs
        .into_iter()
        .map(|atoms| {
            atoms
                .into_iter()
                .map(|(index, atom)| (index, atom.resource))
                .collect()
        })
        .collect();

    // A preview that writes the lock holds every package the plan wants
    // installed, whatever part of the plan a later run covers.
    let wanted_in_the_lock = matches!(mode, Mode::WriteLock).then(|| lock::wanted_in(&atoms));
    // A listed machine's apply with no change set is held whole by a
    // first pass, a preview of what it covers, which is handed the plan
    // as the apply is.
    // A run told a side leaves each atom of the other, whatever its
    // selection covers.
    let sided = side.map(|side| Sided::of(side, &atom_epochs));
    let first_pass_of = |cover: &Option<Selected>| {
        list.as_ref().map(|_| FirstPass {
            planned: Planned {
                tree: atoms.clone(),
                epochs: atom_epochs.clone(),
                requires: requires.clone(),
                forget: forget.clone(),
            },
            cover: cover.clone(),
            sided: sided.clone(),
            owed: owed.clone(),
        })
    };
    // The change set an apply was handed, kept for the machine's list.
    let mut handed: Option<ChangeSet> = None;
    let mut first_pass: Option<FirstPass> = None;
    // `cover` is the part of the plan the run covers: what its selection
    // covers, or its change set's.
    let (writes, cover) = match mode {
        Mode::ParseOnly => {
            info!("parse-only: skipping per-epoch apply loop");
            return Ok(false);
        }
        Mode::Apply {
            approval: Approval::Asked { selection } | Approval::Yes { selection },
        } => {
            let cover = covered(&atoms, &requires, &selection)?;
            first_pass = first_pass_of(&cover);
            (Writes::Asked, cover)
        }
        Mode::Apply {
            approval: Approval::ChangeSet { path, name },
        } => {
            let read = change_set.expect("an apply held to a change set read it as it began");
            let approved = read.and_then(|change_set| {
                let approved = approved_by(&change_set, &atoms, &requires, sided.as_ref())?;
                Ok((approved, change_set))
            });
            match approved {
                Ok(((approved, cover), change_set)) => {
                    handed = list.is_some().then_some(change_set);
                    (Writes::Approved { approved }, cover)
                }
                Err(reason) => {
                    let name = name.unwrap_or_else(|| path.display().to_string());
                    return Err(ApplyError::ChangeSet { name, reason });
                }
            }
        }
        Mode::Preview { selection } => (Writes::Off, covered(&atoms, &requires, &selection)?),
        Mode::WriteLock => (Writes::Off, None),
    };
    let previews = matches!(writes, Writes::Off);
    if let Some(cover) = &cover {
        info!(
            named = cover.named().len(),
            pulled_in = cover.pulled_in().len(),
            "covering the atoms the selection names and those they require, and no other"
        );
    }

    // From here the core decides and the driver does. The plan is loaded
    // and planned, so nothing below reads a plan file.
    let (mut run, mut opening) = Run::start(
        Planned {
            tree: atoms,
            epochs: atom_epochs,
            requires,
            forget,
        },
        cover,
        sided,
        writes,
        owed,
        redactor.clone(),
        match offline {
            true => Machine::Offline,
            false => Machine::Live,
        },
    );
    // A worker that is root goes no further with what never runs as
    // root, before any probe and before its set is read. On a machine
    // that is not booted the worker is root by design, and such an atom
    // is refused there as what cannot be applied offline.
    //
    // Root is uid 0 where a worker reads no rights. Where it reads
    // them it has no uid, and an administrator's rights stand for root.
    let is_root = match rights {
        Some(held) => held == Rights::Administrator,
        None => lusid_fs::effective_uid()? == 0,
    };
    let refused = never_as_root(!offline && is_root, &run);
    if !refused.is_empty() {
        return Err(ApplyError::NeverAsRoot { refused });
    }
    // What a run of the machine's side names where `sudo` grants it
    // nothing, read before the run takes its first epoch, and nothing
    // for any other run.
    let of_the_machine_s_side = match side {
        Some(Side::Machine) => run.covers_what_needs_root(),
        Some(Side::User) | None => Vec::new(),
    };
    // A run that only parses has returned above, and every other run was
    // given both as it began.
    let listener = listener.expect("a run that steps its epochs listens on its road");
    let signalled = signalled.expect("a run that steps its epochs takes the signals");
    let mut stops = Stops {
        listener: &listener,
        signalled,
    };
    // A run the core ended as it started was refused, and keeps no set.
    let refused_as_it_started = opening
        .iter()
        .any(|effect| matches!(effect, Effect::End(Ending::RefusedOffline { .. })));
    // A run told it is a user's own keeps a set of that user's, under
    // the worker's state directory, and one told nothing the machine's.
    let sets = Sets::of_a_run(side, sets, ctx.paths().state_dir(), is_root, offline)?;
    // A user's run starts no `sudo`: the core refuses one that was asked
    // for what needs root, before its lock, its list and its set are
    // read.
    if side == Some(Side::User) && !refused_as_it_started {
        opening.extend(run.of_a_user());
    }
    let refused_as_it_started = refused_as_it_started
        || opening
            .iter()
            .any(|effect| matches!(effect, Effect::End(Ending::NeedsRoot { .. })));
    let keeps = !previews && !refused_as_it_started;
    // The machine's sets are root's. An apply by a worker that is not
    // root keeps its set as root, under `sudo`: a privileged step of the
    // run, whatever its plan holds. On a machine that is not booted
    // nothing runs under `sudo`, and such a worker writes as itself, or
    // not at all.
    let as_root = keeps && !offline && sets.need_root();
    // Before anyone is asked for a password: an apply by a worker that
    // may not write its machine's sets goes no further.
    if keeps && !as_root {
        sets.may_be_kept()?;
    }
    // What an aborted run's message says comes after it.
    let again = Again::of(previews, offline);
    // A preview that writes the lock ends here: it reads the lock off
    // the machine and sends it, and steps no epoch. The fetch of apt's
    // lists is its one step under `sudo`, so it authenticates first, as
    // a run with such a step does, and holds the password it was given
    // until the lock is read. A worker told it is offline is root in a
    // root, and starts no `sudo`.
    if let Some(wanted) = wanted_in_the_lock {
        let mut held = None;
        if !offline {
            let took = authenticate(&mut stops, epochs_count, again, redactor).await?;
            held = took
                .map(|password| {
                    HeldPassword::hold(ctx.paths().runtime_dir(), password.expose_secret())
                })
                .transpose()?;
        }
        info!(
            packages_wanted = wanted.len(),
            "reading the machine's lock off the machine: fetching apt's lists first"
        );
        let written = lock::read_off_the_machine(&wanted).await;
        drop(held);
        let written = written?;
        info!(
            sources_at_no_instant = written.no_instant.len(),
            packages_not_held = written.in_no_index.len(),
            "the machine's lock was read off the machine: nothing a plan manages was changed"
        );
        emit(AppUpdate::LockWritten(written)).await?;
        return Ok(false);
    }
    // A locked machine is held to its lock before the run begins, in
    // two steps of the core, each of which may refuse the run. A run
    // refused so reads no set.
    let ended_on_its_lock = |opening: &[Effect<_>]| {
        let mut effects = opening.iter();
        effects.any(|effect| {
            matches!(
                effect,
                Effect::End(Ending::NotPinned { .. } | Ending::AheadOfLock { .. })
            )
        })
    };
    if let Some(lock) = lock.as_ref().filter(|_| !refused_as_it_started) {
        // The sources of apt's the machine holds are read here, from
        // apt's own files, and the core refuses the run where the lock
        // does not hold one, or where the run covers a fetch that is not
        // pinned.
        let sources = sources::of_the_machine()
            .await
            .map_err(LockError::Sources)?;
        opening.extend(run.pinned_to(lock.not_held(&sources)));
        // What dpkg holds as installed is read here, a read of dpkg's
        // own database that fetches nothing, and the core refuses the
        // run where a package is ahead of the lock.
        if !ended_on_its_lock(&opening) {
            let installed = installed().await.map_err(LockError::Installed)?;
            opening.extend(run.held_to(&held_to_the_lock, &installed));
        }
    }
    let refused_by_its_lock = ended_on_its_lock(&opening);
    // A listed machine's run is held to its list before it begins: the
    // core refuses a run that covers a `command` atom, and an apply
    // whose change set holds what the list does not allow, before any
    // probe. A run refused so reads no set.
    if let Some(list) = list.as_ref().filter(|_| !refused_as_it_started)
        && !refused_by_its_lock
    {
        opening.extend(run.listed(list.clone(), handed.as_ref()));
    }
    let refused_by_its_list = opening
        .iter()
        .any(|effect| matches!(effect, Effect::End(Ending::OffTheList { .. })));
    // The run's set is read once the plan is read, and before anyone is
    // asked for a password: what the set holds may refuse the run, and
    // may give it a step under `sudo`, a removal. A read makes nothing,
    // so a run that is refused after it leaves the machine, and a root,
    // as it was. Every run reads the set itself.
    if !refused_as_it_started && !refused_by_its_lock && !refused_by_its_list {
        let found = sets.read(&set)?;
        // The core is handed the set's entries before it asks for its
        // first probe, and says what the plan stopped naming. This read
        // holds no lock: an apply that forgets an entry names it whole,
        // and its writer forgets only a set that still holds it so. An
        // apply that removes reads the sets again once it is their
        // writer.
        let entries = found.as_ref().map(|found| found.entries.clone());
        // The machine's other sets, read here too and as lock-free: a
        // key one of them holds is never this run's to remove, and one
        // that cannot be read refuses the run as its own would.
        let others = sets.others(&set)?;
        // Before the apply writes its own plan file's name over it: the
        // one tell of a name two descriptions were given alike. It
        // refuses nothing.
        if let Some(another) = found.and_then(|found| found.names_another(&plan_name)) {
            emit(AppUpdate::SetNamesAnotherPlan(another)).await?;
        }
        opening.extend(run.begin(entries, &others));
    }
    // A run the core ended on what its set holds was refused, and leaves
    // the set as it was: to become its writer is to write it. Two
    // endings of `Run::begin` are read so: a plan that names nothing its
    // set records as made, and an apply held to a change set that holds
    // a removal its set does not give. A user's run whose set says to
    // remove a thing under `sudo` is a third. No other of that call is: a run
    // of no epochs ends there too, and keeps its set.
    //
    // A run the core ended on what its lock holds (`Run::pinned_to` and
    // `Run::held_to`) was never handed its set, and is read here with them: it keeps no set
    // and starts no `sudo` either.
    let refused_by_its_set = opening.iter().any(|effect| {
        matches!(
            effect,
            Effect::End(
                Ending::EveryMadeDropped { .. }
                    | Ending::RemovalsNotAsApproved { .. }
                    | Ending::NeedsRoot { .. }
                    | Ending::AheadOfLock { .. }
                    | Ending::NotPinned { .. }
                    | Ending::OffTheList { .. }
            )
        )
    });
    if refused_by_its_set {
        // `Run::start` dropped what is owed for an item the plan stopped
        // naming, ahead of the set. The run is refused for that plan, so
        // it says no such thing: that line of an apply's record would
        // drop those handlers for good.
        let drops =
            |effect: &Effect<_>| matches!(effect, Effect::Emit(AppUpdate::HandlersDropped { .. }));
        opening.retain(|effect| !drops(effect));
    }
    // A run that was refused keeps no set, and starts no `sudo`.
    let keeps = keeps && !refused_by_its_set;
    let as_root = as_root && !refused_by_its_set;
    // Before the run's first effect, so before any probe, any change and
    // any ask about a change: a run that may start `sudo` authenticates
    // to it once, and a password it is given joins the redactor for the
    // rest of the run. The core has been handed the set by now, so a
    // removal under `sudo` counts among its privileged steps.
    let for_the_set_alone = as_root && !run.has_privileged_step();
    // One thing more takes root of a worker that is not root, a preview
    // too: what lusid wrote of a secret's file the plan stopped naming
    // is in a file only root reads, and the removal's probe holds the
    // secret's file against it.
    let reads_as_root = !offline && sets.need_root() && !run.removals_of_secrets().is_empty();
    let for_the_secrets_alone = reads_as_root && !as_root && !run.has_privileged_step();
    // The password the run holds for its later `sudo`s, where it was
    // asked for one, from here to the end of its effects.
    let mut held = None;
    debug_assert!(
        side != Some(Side::User)
            || refused_by_its_set
            || !(run.has_privileged_step() || as_root || reads_as_root),
        "a user's own run starts no sudo: the core refused what needs root, and its sets are its own",
    );
    // A worker for Windows starts no `sudo`, so it authenticates to
    // none: the rights it was started with are what its run has, and
    // they gave the run its side.
    let starts_sudo = askpass::starts_sudo(lusid_system::OsKind::BUILT_FOR);
    if starts_sudo && !refused_by_its_set && (run.has_privileged_step() || as_root || reads_as_root)
    {
        let took = match authenticate(&mut stops, epochs_count, again, redactor).await {
            // An apply whose set cannot be kept does not go on. Where the
            // set is all the run wanted root for, the refusal says so, by
            // the directory: nothing of the plan says why `sudo` was
            // started.
            Err(error @ (ApplyError::SudoNotStarted(_) | ApplyError::SudoNotGranted { .. }))
                if for_the_set_alone =>
            {
                return Err(sets.not_kept_as_root(&set, error.to_string()).into());
            }
            // Nor does the plan say it where the read of what lusid wrote
            // of a dropped secret's file is: the refusal names the file
            // that holds it, and each secret's file.
            Err(error @ (ApplyError::SudoNotStarted(_) | ApplyError::SudoNotGranted { .. }))
                if for_the_secrets_alone =>
            {
                let keys = run.removals_of_secrets();
                return Err(sets
                    .secrets_not_read_as_root(&set, keys, error.to_string())
                    .into());
            }
            // Nor does the plan say it where a removal is the run's one
            // step under `sudo`: the refusal names what was to be
            // removed.
            Err(error @ (ApplyError::SudoNotStarted(_) | ApplyError::SudoNotGranted { .. }))
                if !run.privileged_by_removals_alone().is_empty() =>
            {
                return Err(ApplyError::RemovalNotGrantedRoot {
                    keys: run.privileged_by_removals_alone().to_vec(),
                    error: Box::new(error),
                });
            }
            // A run told to apply the machine's side names what it has
            // no rights for: each thing of that side it covers.
            Err(error @ (ApplyError::SudoNotStarted(_) | ApplyError::SudoNotGranted { .. }))
                if !of_the_machine_s_side.is_empty() =>
            {
                return Err(ApplyError::MachinesSideNotGranted {
                    needs: of_the_machine_s_side,
                    error: Box::new(error),
                });
            }
            authenticated => authenticated?,
        };
        run.redact_with(redactor.clone());
        // What `sudo` granted runs out, and a `sudo` that a program of the
        // run starts itself was granted nothing: the run answers each of
        // those from the password `sudo` took, and asks nobody again.
        held = took
            .map(|password| HeldPassword::hold(ctx.paths().runtime_dir(), password.expose_secret()))
            .transpose()?;
    }
    // A listed machine's apply with no change set makes its whole change
    // set first: a preview of what it covers, none of whose events are
    // sent, which the core holds to the list. Where that run does not end
    // well its ending is the apply's, which then never becomes its sets'
    // writer: no set is written, nobody is asked about a change and no
    // operation is asked for. A run the core has ended already has no
    // first pass.
    let has_ended = opening
        .iter()
        .any(|effect| matches!(effect, Effect::End(_)));
    let mut ended_in_its_first_pass = None;
    if let (Some(first), Some(list), false) = (first_pass, &list, has_ended) {
        info!("this machine is listed: probing every atom the run covers before its first change");
        let (mut pass, mut opening) = Run::start(
            first.planned,
            first.cover,
            first.sided,
            Writes::Off,
            first.owed,
            redactor.clone(),
            Machine::Live,
        );
        opening.extend(pass.listed(list.clone(), None));
        pass.first_pass();
        let entries = sets.read(&set)?.map(|found| found.entries);
        opening.extend(pass.begin(entries, &sets.others(&set)?));
        let driven = Driven {
            epochs_count,
            ctx: &mut ctx,
            redactor,
            keeper: None,
            sets: &sets,
            set: &set,
            offline,
            sends: false,
            // A first pass starts no operation, so it takes no list.
            lists: &mut Lists::default(),
        };
        match drive(pass, opening, driven, &mut stops).await? {
            Ending::Succeeded { .. } => {
                info!("the whole change set is on the machine's list: the run goes on")
            }
            ending => ended_in_its_first_pass = Some(ending),
        }
    }
    let keeps = keeps && ended_in_its_first_pass.is_none();
    // The version lists the run takes: none until it starts an
    // operation of a package manager's.
    let mut lists = Lists::default();
    // An apply is the one writer of the machine's sets from here to the
    // end of the run: itself, or the start of itself as root that it
    // holds.
    let mut keeper = match (keeps, as_root) {
        (false, _) => None,
        (true, false) => Some(Keeper::Itself(sets.keep(&set, &plan_name)?)),
        (true, true) => Some(Keeper::AsRoot(sets.keep_as_root(&set, &plan_name).await?)),
    };
    let driven = Driven {
        epochs_count,
        ctx: &mut ctx,
        redactor,
        keeper: keeper.as_mut(),
        sets: &sets,
        set: &set,
        offline,
        sends: true,
        lists: &mut lists,
    };
    let ending = match ended_in_its_first_pass {
        Some(ending) => Ok(ending),
        None => drive(run, opening, driven, &mut stops).await,
    };
    // The run starts nothing more, however it ended: the versions from
    // after its last package change go into its record, ahead of the
    // final event. A list that cannot be taken fails a run that had
    // succeeded, and leaves any other ending as it is.
    let succeeded = matches!(ending, Ok(Ending::Succeeded { .. }));
    let ending = match lists.take_after(succeeded).await {
        Ok(()) => ending,
        Err(error) => Err(error),
    };
    // Whatever ended the run, its set takes a writer again before the
    // final event is written: the start that held it as root has ended.
    if let Some(keeper) = keeper {
        keeper.let_go().await;
    }
    // Nothing of the run starts `sudo` from here on.
    drop(held);
    let ending = ending?;
    // The road is removed before the final event is written.
    drop(listener);

    match ending {
        Ending::Succeeded { had_changes } => {
            match (previews, had_changes) {
                (true, _) => info!("Preview completed: nothing was changed"),
                (false, false) => info!("No changes to apply"),
                (false, true) => info!("Apply completed"),
            }
            Ok(had_changes)
        }
        Ending::Aborted {
            resource_epoch,
            at,
            by,
        } => {
            info!(epoch = resource_epoch, ?at, ?by, "aborted");
            Err(ApplyError::Aborted {
                resource_epoch,
                total: epochs_count,
                at,
                by,
                again,
            })
        }
        Ending::ProbeFailed { atom, error } => Err(ApplyError::ResourceState { error, atom }),
        Ending::ProbesFailed { failed } => {
            info!(
                probes = failed.len(),
                "the preview went on past each probe that failed, and its change set is not whole"
            );
            Err(ApplyError::ProbesFailed { failed })
        }
        Ending::OperationFailed { atoms, failure } => Err(match failure {
            OperationFailure::Operation(error) => ApplyError::OperationApply { error, atoms },
            OperationFailure::Output(error) => error,
        }),
        Ending::Unordered(error) => Err(ApplyError::Epoch(error)),
        Ending::RefusedOffline { refused } => {
            info!(
                items = refused.len(),
                "refused: the machine is not booted, and the run covers what cannot be applied to one"
            );
            Err(ApplyError::RefusedOffline { refused })
        }
        Ending::NeedsRoot { needs } => {
            info!(
                things = needs.len(),
                "refused: the run is the user's side, and it was asked for what needs root"
            );
            Err(ApplyError::NeedsRoot { needs })
        }
        Ending::EveryMadeDropped { dropped } => {
            info!(
                keys = dropped.len(),
                "refused: the plan names none of the keys its set records as made"
            );
            Err(ApplyError::EveryMadeDropped { dropped })
        }
        Ending::NotPinned { fetches, sources } => {
            info!(
                fetches = fetches.len(),
                sources = sources.len(),
                "refused: the machine is locked, and a fetch or a source of it is not pinned"
            );
            Err(ApplyError::NotPinned { fetches, sources })
        }
        Ending::AheadOfLock { ahead } => {
            info!(
                packages = ahead.len(),
                "refused: packages of the machine are ahead of its lock"
            );
            Err(ApplyError::AheadOfLock { ahead })
        }
        Ending::RemovalsNotAsApproved { differences } => {
            info!(
                differences = differences.len(),
                "stopped: the run's removals are not as its change set approved"
            );
            Err(ApplyError::RemovalsNotAsApproved { differences })
        }
        Ending::TakesKept { taken } => {
            info!(
                taken = taken.len(),
                "refused: a removal would take a thing the run keeps"
            );
            Err(ApplyError::TakesKept { taken })
        }
        Ending::RemovalProbeFailed { key, error } => Err(ApplyError::RemovalState { key, error }),
        Ending::RemovalFailed { key, failure } => Err(match failure {
            OperationFailure::Operation(error) => ApplyError::RemovalApply { key, error },
            OperationFailure::Output(error) => error,
        }),
        Ending::NotAsApproved {
            resource_epoch,
            differences,
        } => {
            info!(
                epoch = resource_epoch,
                "stopped: the epoch is not as the change set approved"
            );
            Err(ApplyError::NotAsApproved {
                resource_epoch,
                total: epochs_count,
                differences,
            })
        }
        Ending::OffTheList { check, off } => {
            info!(
                ?check,
                off = off.len(),
                "refused: the run holds what its list of kinds does not allow"
            );
            Err(ApplyError::OffTheList {
                held: held_by,
                check,
                total: epochs_count,
                off,
            })
        }
        Ending::NeedsApproval {
            resource_epoch,
            ask,
            differences,
        } => {
            info!(
                epoch = resource_epoch,
                "stopped: the epoch needs an approval, and nobody was there to answer"
            );
            Err(ApplyError::NeedsApproval {
                resource_epoch,
                total: epochs_count,
                ask,
                differences,
            })
        }
    }
}

/// The directory a file's secret mark is compared with, from the secrets
/// directory a run was given.
///
/// The is_secret tag on file resources compares against this dir by
/// lexical prefix, so both sides must be spelled by one rule: absolute,
/// and by the text alone, as a file's source is. Following a symlink
/// here would spell the two apart for a project reached through one,
/// and void redaction with no word of it. A path that cannot be made
/// absolute is an empty one, which holds no file.
pub fn secrets_dir_for_mark(secrets_dir: &Path) -> Result<PathBuf, DotDotAfterSymlink> {
    match std::path::absolute(secrets_dir) {
        Ok(dir) => resolve_by_text(&dir),
        Err(_) => Ok(secrets_dir.to_path_buf()),
    }
}

/// What a plan is read from.
struct PlanSource<'a> {
    /// The project's directory as this machine holds it.
    root_path: &'a Path,

    /// The plan file, by its name in the project.
    plan_id: PlanId,

    params_json: Option<String>,

    /// The secrets directory, spelled as [`secrets_dir_for_mark`] spells
    /// it. No secret is read: a file sourced from under it is marked.
    secrets_dir: &'a Path,

    /// What the plan is given as `system`.
    system: &'a System,

    /// The machine's lock, which the plan's atoms are held to
    /// ([`lock::hold`]), and `None` for a machine that floats and for a
    /// check, which reads a plan for no machine.
    lock: Option<&'a Lock>,
}

/// A plan as far as reading it goes: its tree of atoms, each key one atom,
/// what each atom requires directly, and the atoms in their epochs. An
/// atom is held with its index in the tree, as [`enumerate_atoms`] numbers
/// it.
struct PlanRead {
    atoms: PlanTree<Atom>,
    requires: HashMap<usize, BTreeSet<usize>>,
    atom_epochs: Vec<Vec<(usize, Atom)>>,

    /// Each `host-path` source the plan's items read, in the order of the
    /// items, once for each that names it.
    sources: Vec<HostSource>,

    /// What a run that was staged a copy of the project refuses the plan
    /// for: its first `linked` item, in the order of the items. Reading a
    /// plan takes no word of how its worker was reached, so the read
    /// holds it for whoever knows ([`holds_in`]).
    linked: Option<HostPathValidationError>,

    /// The keys the plan names to forget, none of them an atom's.
    forget: BTreeSet<AtomKey>,
}

/// Hold a plan that was read to what becomes of its project: one read in
/// a copy that was staged for one run alone ends at `linked`, its first
/// `linked` item ([`PlanRead::linked`]), and one read in a project that
/// stays takes every item. A run and a check both ask here.
fn holds_in(
    project: Project,
    linked: Option<HostPathValidationError>,
) -> Result<(), HostPathValidationError> {
    match (project, linked) {
        (Project::StagedForOneRun, Some(linked)) => Err(linked),
        (Project::StagedForOneRun, None) | (Project::Stays, _) => Ok(()),
    }
}

/// Read a plan as far as a parse goes: load and evaluate it, validate its
/// params and its `host-path` sources, expand its items to atoms, hold
/// that atoms of one key agree and make one atom of them, and order the
/// epochs. No machine is probed, and nothing is read of the machine this
/// runs on but the files the plan names, the project's and a `host-path`
/// source wherever its path leads: `system` is the caller's to give.
///
/// `send` is handed each event of it as it is ready: `ResourceParams`,
/// `ResourcesStart`, `ResourcesNode`, `ResourcesComplete` and
/// `PipelineInfo`. A run sends them on its stream ([`emit`]), and a check
/// drops them.
async fn read_plan(
    source: PlanSource<'_>,
    store: &mut Store,
    mut send: impl AsyncFnMut(AppUpdate) -> Result<(), ApplyError>,
) -> Result<PlanRead, ApplyError> {
    let PlanSource {
        root_path,
        plan_id,
        params_json,
        secrets_dir,
        system,
        lock,
    } = source;

    info!(plan = %plan_id, "using plan");

    let param_values = match params_json {
        None => {
            info!("no parameters provided");
            None
        }
        Some(json) => {
            let value: serde_json::Value =
                serde_json::from_str(&json).map_err(ApplyError::JsonParameters)?;
            let value = to_rimu(value, SourceId::empty())?;
            Some(value)
        }
    };

    // Fallback root path for resolving relative `host-path` strings that
    // arrive without a real source span - i.e. CLI-supplied `--params`.
    // Anchoring on the project root means a `--params '{"src": "./foo"}'`
    // invocation resolves "./foo" relative to the directory the user thinks of
    // as their project root, not the CWD lusid-apply happens to run from.
    // A run in a dev VM or over SSH resolves it the same way, against the
    // project's directory as its machine holds it: `lusid` stages the file
    // there, at its place in the project, or the dev VM mounts the project.
    let params_ctx = ParamsContext::new(root_path, system.os.kind());

    // Parse + evaluate to a tree of resource params.
    let Described {
        tree: resource_params,
        forget,
    } = plan(plan_id, param_values, &params_ctx, store, system).await?;
    debug!("Resource params: {resource_params:?}");
    send(AppUpdate::ResourceParams {
        resource_params: resource_params.clone(),
    })
    .await?;
    let resource_params_flat = FlatTree::from(resource_params);

    // Validate `host-path` sources up front so a typo doesn't surface as a
    // confusing apply-time symlink/copy failure. The probes are independent
    // `lstat`/`stat` calls, so we fan them out - on a network filesystem a
    // serial walk would multiply round-trips by the leaf count.
    let items: Vec<&ResourceParams> = resource_params_flat
        .nodes_indexed()
        .filter_map(|(_, node)| match node {
            FlatTreeNode::Leaf { node, .. } => Some(node),
            FlatTreeNode::Branch { .. } => None,
        })
        .collect();
    let validations = items
        .iter()
        .map(|params| params.validate_host_paths(root_path, system.os.kind()));
    futures_util::future::try_join_all(validations).await?;
    let secret_source = items
        .iter()
        .find_map(|params| params.secret_source_not_for(root_path, secrets_dir, system.os.kind()));
    if let Some(refused) = secret_source {
        return Err(refused.into());
    }
    let sources = items
        .iter()
        .flat_map(|params| params.host_sources(root_path))
        .collect();
    let linked = items
        .iter()
        .find_map(|params| params.linked_from_a_staged_copy());

    // Expand each ResourceParams into a tree of Resource atoms. Hand the
    // resolved secrets dir down so file sources rooted under it are tagged
    // `is_secret` and downstream state/change ship redacted Content. An
    // atom holds a source by its name, and the root says where it is.
    let resources = resource_params_flat
        .map_tree(
            |node, meta| {
                let path = meta
                    .item_path()
                    .expect("every leaf of a planned tree is a plan item")
                    .clone();
                let atoms = map_plan_subitems(SubItemScope::Atoms(path), node, |n| {
                    n.resources(root_path, secrets_dir)
                });
                PlanTree::branch(meta, atoms)
            },
            |_index, _tree| async { Ok::<(), ApplyError>(()) },
        )
        .await?;
    let atoms_nested: PlanTree<Resource> = resources.into();
    debug!("Atoms tree: {atoms_nested:?}");

    // Two items that manage one thing must agree on it, and what they
    // agree on is one atom, probed once and changed once. Merged before
    // the tree is sent and the epochs are computed, so before any probe.
    // From here on a key names one atom, and an arena index is one of the
    // merged tree.
    let atoms: PlanTree<Atom> = merge_atoms(&atoms_nested)?;
    // On a locked machine each package's atom is told what the lock
    // holds for it, and the lock's own atom joins the tree: before the
    // tree is sent, so every reader of the run sees the atoms it runs.
    let atoms = match lock {
        Some(lock) => lock::hold(atoms, lock, lock::dpkg_arch(system.arch))?,
        None => atoms,
    };

    send(AppUpdate::ResourcesStart {}).await?;
    send(AppUpdate::ResourcesNode {
        tree: atoms.clone(),
    })
    .await?;
    send(AppUpdate::ResourcesComplete {}).await?;

    // An entry that names nothing is refused here, where the item that
    // holds it is known, and not by the epochs, which know a leaf alone.
    check_entries(&atoms)?;
    // A key the plan names to forget and an item declares is refused
    // here too, for a check and a run alike, whatever the machine's set
    // holds.
    check_forget(&atoms, &forget)?;
    let forget = forget.into_iter().map(|forget| forget.key).collect();

    // Tag each leaf with its arena index, so that an epoch holds
    // `(arena_index, atom)` pairs. `enumerate_atoms` numbers the leaves as
    // `FlatTree::from` does, which is how the core holds the tree. The
    // index is the core's address for an atom and goes on no event: the
    // stream names an atom by its key.
    let indexed_atoms: PlanTree<(usize, Atom)> = enumerate_atoms(atoms.clone());
    // What each atom requires directly, by the same edges as the epochs.
    // A preview reads it to tell an atom that cannot be probed yet from
    // one whose probe has failed.
    let requires: HashMap<usize, BTreeSet<usize>> = compute_requirements(
        indexed_atoms
            .clone()
            .map(|(index, _)| index)
            .map_meta(PlanMeta::to_causality),
    )?
    .into_iter()
    .map(|(atom, required)| (atom, required.into_iter().collect()))
    .collect();
    let atom_epochs = compute_epochs(indexed_atoms.map(Some).map_meta(PlanMeta::to_causality))?;
    info!(epochs = atom_epochs.len(), "scheduled resource epochs");

    send(AppUpdate::PipelineInfo {
        resource_epochs_total: atom_epochs.len(),
        atom_epoch: build_atom_epoch_map(&atom_epochs),
    })
    .await?;
    Ok(PlanRead {
        atoms,
        requires,
        atom_epochs,
        sources,
        linked,
        forget,
    })
}

/// The part of `atoms` that the names of `selection` cover, by the edges
/// `requires` holds, and `None` for no name, which is the whole plan.
fn covered(
    atoms: &PlanTree<Atom>,
    requires: &HashMap<usize, BTreeSet<usize>>,
    selection: &[SelectionName],
) -> Result<Option<Selected>, NothingNamed> {
    if selection.is_empty() {
        return Ok(None);
    }
    select(atoms, requires, selection).map(Some)
}

/// Read the change set at `path`. A change set reads only where its digest
/// is that of what it holds.
async fn read_change_set(path: &Path) -> Result<ChangeSet, ChangeSetRefusal> {
    let written = tokio::fs::read(path)
        .await
        .map_err(|source| ChangeSetRefusal::Unread {
            path: path.to_owned(),
            source,
        })?;
    let change_set: ChangeSet =
        serde_json::from_slice(&written).map_err(ChangeSetRefusal::Unparsed)?;
    info!(digest = change_set.digest(), "applying a change set");
    Ok(change_set)
}

/// What `change_set` approves of a run of `atoms`, whose edges `requires`
/// holds, told the side `sided` holds. A change set approves only the
/// plan it was made of, by a run told the side its preview was, and none
/// where its preview went on past a probe that failed. The approval
/// is returned with the part of the plan it covers: what the change set's
/// selection covers in `atoms`, and `None` for a change set of the whole
/// plan.
fn approved_by(
    change_set: &ChangeSet,
    atoms: &PlanTree<Atom>,
    requires: &HashMap<usize, BTreeSet<usize>>,
    sided: Option<&Sided>,
) -> Result<(Approved, Option<Selected>), ChangeSetRefusal> {
    let side = sided.map(Sided::side);
    if change_set.side() != side {
        return Err(ChangeSetRefusal::OtherPlan(OtherPlan::OtherSide {
            change_set: change_set.side(),
            run: side,
        }));
    }
    let mut failed = change_set
        .answers()
        .iter()
        .filter(|answer| answer.is_failed());
    if let Some(first) = failed.next() {
        return Err(ChangeSetRefusal::FailedProbe {
            atom: first.atom.clone(),
            more: failed.count(),
        });
    }
    let cover = covered(atoms, requires, change_set.selection()).map_err(|nothing_named| {
        ChangeSetRefusal::OtherPlan(OtherPlan::NothingNamed(nothing_named))
    })?;
    let approved = Approved::of(change_set, atoms, cover.as_ref(), sided)
        .map_err(ChangeSetRefusal::OtherPlan)?;
    Ok((approved, cover))
}

/// Why an operation did not run to a good end, as the driver tells the
/// core. Which atoms the operation ran for is the core's to say, so the
/// error the run returns is made from this once the core has ended the run.
#[derive(Error, Debug)]
enum OperationFailure {
    /// The operation failed, or could not be started.
    #[error("{0}")]
    Operation(#[source] OperationApplyError),

    /// The operation's output could not be read, or a chunk of it could
    /// not be written to the stream.
    #[error("{0}")]
    Output(#[source] ApplyError),
}

/// What can stop a run in flight, as the driver looks for it: a cancel on
/// the run's road, which its listener reads, and a signal to the worker's
/// process.
struct Stops<'run> {
    listener: &'run Listener,
    signalled: watch::Receiver<bool>,
}

impl Stops<'_> {
    /// What has asked the run to stop, if anything has: a signal that was
    /// taken, or a cancel that was written before this look.
    async fn asked(&self) -> Option<AbortedBy> {
        if *self.signalled.borrow() {
            return Some(AbortedBy::Signal);
        }
        self.listener.canceled().await.then_some(AbortedBy::Cancel)
    }
}

/// What tells a run to stop, as the one who writes that it was told waits
/// for it: a signal that was taken ([`stop_signalled`]), in a run that
/// takes them, and a cancel its listener has read ([`Listener`]).
///
/// The driver looks for both itself, where it would start something
/// ([`Stops`]), and that look decides what the run does. This only says
/// on the stream that the run was told, as soon as it was.
struct ToldToStop {
    signalled: Option<watch::Receiver<bool>>,
    canceled: watch::Receiver<bool>,
}

impl ToldToStop {
    /// What has told the run to stop by now, if anything has: a signal
    /// ahead of a cancel, as the driver's look has them.
    fn by_now(&self) -> Option<ToldBy> {
        if self.signalled.as_ref().is_some_and(|said| *said.borrow()) {
            return Some(ToldBy::Signal);
        }
        self.canceled.borrow().then_some(ToldBy::Cancel)
    }

    /// Wait for the first thing that tells the run to stop. It never
    /// returns for a run nothing tells.
    async fn comes(&mut self) -> ToldBy {
        /// Wait until `says` holds true, and for good where it never
        /// will.
        async fn said(says: Option<&mut watch::Receiver<bool>>) {
            if let Some(says) = says {
                let said = says.wait_for(|said| *said).await.is_ok();
                if said {
                    return;
                }
            }
            std::future::pending().await
        }
        tokio::select! {
            biased;
            () = said(self.signalled.as_mut()) => ToldBy::Signal,
            () = said(Some(&mut self.canceled)) => ToldBy::Cancel,
        }
    }

    /// Drive `run` to its end, and write [`AppUpdate::RunToldToStop`]
    /// once, as the first thing that tells the run to stop comes: while
    /// the run waits on what it has out, since the event is written
    /// beside the run and not by its driver. Nothing of `run` is cut for
    /// it, and the event is whole before this returns, so it stands
    /// before the final event.
    ///
    /// A run that ends in the same turn as it was told has the event
    /// written after its end, so every run that was told while it ran
    /// says so, however it ended. A run whose event could not be written
    /// ends as it did where that was an error, and else with the event's
    /// error.
    async fn through<T>(
        mut self,
        run: impl Future<Output = Result<T, ApplyError>>,
    ) -> Result<T, ApplyError> {
        let told = |by| emit(AppUpdate::RunToldToStop { by });
        tokio::pin!(run);
        let first = tokio::select! {
            biased;
            ended = &mut run => Err(ended),
            by = self.comes() => Ok(by),
        };
        let (ended, written) = match first {
            Ok(by) => tokio::join!(run, told(by)),
            Err(ended) => match self.by_now() {
                Some(by) => (ended, told(by).await),
                None => (ended, Ok(())),
            },
        };
        let ended = ended?;
        written?;
        Ok(ended)
    }
}

/// Take the signals that stop a run, `SIGTERM` and `SIGINT`, for the rest
/// of the process's life, and return what says once one has come.
///
/// The signal ends nothing by itself: the driver reads it where it looks
/// for a cancel, and the run ends as aborted with its final event. A
/// worker killed outright, by `SIGKILL`, writes none.
///
/// Must be called on the runtime.
#[cfg(unix)]
fn stop_signalled() -> std::io::Result<watch::Receiver<bool>> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (says, signalled) = watch::channel(false);
    tokio::spawn(async move {
        // The system keeps both taken once the first has come, so a
        // second ends nothing either.
        // unbiased: the first signal that comes says the same, whichever
        // it is.
        let name = tokio::select! {
            _ = terminate.recv() => "SIGTERM",
            _ = interrupt.recv() => "SIGINT",
        };
        says.send_replace(true);
        info!(
            signal = name,
            "a signal told the worker to stop: the run stops before the next thing it would start"
        );
    });
    Ok(signalled)
}

/// Windows's case: no signal is taken, so what this returns never says
/// that one came. Windows has no `SIGTERM`, and a Ctrl-C or a closed
/// console ends a worker on that console as the system does, with no
/// final event: its record then reads as a run that did not end. A worker
/// told to carry on has left its console, so neither reaches it.
#[cfg(windows)]
fn stop_signalled() -> std::io::Result<watch::Receiver<bool>> {
    let (_never_says, signalled) = watch::channel(false);
    Ok(signalled)
}

/// Authenticate the run to `sudo`, once, before its first effect: start
/// the one `sudo` a run authenticates with ([`Authenticating`]) and read
/// it to its end.
///
/// - `sudo` that wants no password asks nothing, and neither does the run:
///   no event is written.
/// - `sudo` that wants one has its helper ask the run. The run writes the
///   password's ask, [`AppUpdate::SudoAsks`], with a token of its own, and
///   a front end that answers gives the password by a line that holds the
///   token. `--yes` is no answer to it. The password joins `redactor`
///   before it is handed over, so nothing that prints it later reaches
///   the stream.
/// - The password `sudo` then grants on is returned, for the run to hold
///   until it ends ([`HeldPassword`]): `None` where `sudo` asked nothing.
///   A password `sudo` did not take is never returned.
/// - A refusal ends the run as aborted, as at an ask about a change. A
///   cancel and a signal are heard while the ask stands.
/// - Where nobody is there, the run waits for a person to attach with a
///   front end that answers, by its road: a run that nobody can type
///   into, as one under the plain log, `--json` or an MCP tool, has
///   nobody there as it asks. Once the ask has stood for
///   [`lusid_apply_stdio::ASK_LIMIT`], the run ends as one that needs
///   approval ([`ended_with_no_password`]).
/// - In each of these the helper is given nothing, and `sudo` ends by
///   itself, having run nothing.
/// - `sudo` asks again where the password was wrong, as often as its own
///   `passwd_tries` allows, and says nothing of it to its helper: the
///   second ask of the one `sudo` is the sign. Each is a new ask of the
///   run, with a token of its own, whose event says that it follows a
///   wrong password. A wrong password joins the redactor as the right
///   one does: it is often a letter from it. Once `sudo` has had enough,
///   it ends having granted nothing, and the run ends as failed, with how
///   many passwords `sudo` was given, as counted here, and what it said.
///
/// `total` is how many epochs the run has, and `again` what a run after
/// it does, for an ending's message.
async fn authenticate(
    stops: &mut Stops<'_>,
    total: usize,
    again: Again,
    redactor: &mut Redactor,
) -> Result<Option<Secret>, ApplyError> {
    let aborted = |by| ApplyError::Aborted {
        resource_epoch: 0,
        total,
        at: AbortedAt::SudoAsk,
        by,
        again,
    };
    if let Some(by) = stops.asked().await {
        return Err(aborted(by));
    }
    let mut sudo = Authenticating::start()
        .await
        .map_err(ApplyError::SudoNotStarted)?;
    // How the ask ended, where it got no password.
    let mut unanswered = None;
    // How many passwords `sudo` was given: each ask after the first
    // follows one that `sudo` did not take.
    let mut passwords = 0;
    // The password `sudo` was given last: the one it took, where it then
    // grants, since it asked again after every other.
    let mut last = None;
    loop {
        match sudo.next().await.map_err(ApplyError::SudoNotStarted)? {
            Step::Ended { granted, said } => {
                return match (unanswered, granted) {
                    (Some(ended), _) => Err(ended),
                    (None, true) => Ok(last),
                    (None, false) => Err(ApplyError::SudoNotGranted { passwords, said }),
                };
            }
            Step::Asks { .. } if !sudo.can_be_answered() => {
                debug!("sudo asks again, and the run has given what it gives: nothing more");
            }
            Step::Asks { prompt } => {
                let after_wrong_password = passwords > 0;
                if after_wrong_password {
                    info!(
                        passwords,
                        "sudo asks again, so the password it was given was wrong: asking again"
                    );
                } else {
                    info!("sudo wants a password: asking whoever is there to answer");
                }
                // Before a password can be in the worker's memory.
                no_core_dump()?;
                let token = ask_token()?;
                stops.listener.stand().await;
                emit(AppUpdate::SudoAsks {
                    token: token.clone(),
                    prompt,
                    after_wrong_password,
                })
                .await?;
                let asked = tokio::select! {
                    biased;
                    Ok(_) = stops.signalled.wait_for(|signalled| *signalled) => None,
                    asked = stops.listener.ask(token, Wants::Password) => Some(asked),
                };
                let asked = match asked {
                    Some(Asked::Password(Password(password))) => {
                        redactor.hold(password.clone());
                        sudo.give(password.expose_secret()).await;
                        passwords += 1;
                        last = Some(password);
                        continue;
                    }
                    asked => asked,
                };
                sudo.give_nothing();
                unanswered = Some(ended_with_no_password(asked.as_ref(), total, again));
            }
        }
    }
}

/// How a run ends whose ask for the password got none. `asked` is what
/// became of the ask, and `None` where a signal told the worker to stop
/// while it stood. `total` and `again` are as [`authenticate`] takes them.
///
/// The run waited at the ask for as long as the listener let it stand
/// ([`Answers::attend`](crate::answers::Answers::attend)): for
/// [`lusid_apply_stdio::ASK_LIMIT`], but where no person could come,
/// as to a run with no road. An ask nobody answered ends the run as one
/// that needs approval, before its first probe, and the message says how
/// long a run waits, never that this one did.
fn ended_with_no_password(asked: Option<&Asked>, total: usize, again: Again) -> ApplyError {
    let aborted = |by| ApplyError::Aborted {
        resource_epoch: 0,
        total,
        at: AbortedAt::SudoAsk,
        by,
        again,
    };
    match asked {
        None => aborted(AbortedBy::Signal),
        Some(Asked::Cancel) => aborted(AbortedBy::Cancel),
        Some(Asked::Answered(Answered::No)) => aborted(AbortedBy::No),
        // A yes is no password: the listener reads one as no answer, and
        // gives none to this ask. Neither is a password that reaches
        // here, which [`authenticate`] hands to `sudo`.
        Some(Asked::Answered(Answered::NotAnAnswer | Answered::Yes) | Asked::Password(_)) => {
            aborted(AbortedBy::NotAnAnswer)
        }
        Some(Asked::Answered(Answered::Nobody | Answered::TimedOut)) => {
            info!(
                waits = ?lusid_apply_stdio::ASK_LIMIT,
                "stopped: sudo wants a password, and nobody gave it. A run waits that long at the ask for a person to attach"
            );
            ApplyError::NeedsApproval {
                resource_epoch: 0,
                total,
                ask: EpochAsk::Sudo,
                differences: Vec::new(),
            }
        }
    }
}

/// The driver of a run. It does each effect the core asks for, in order,
/// and feeds the core what came of it, until the run ends. `Ok` holds how
/// the core ended the run. `Err` is an event that could not be written,
/// or an ask whose token could not be made, which is the driver's own
/// failure and ends the run at once.
///
/// What it does for each effect:
///
/// - An event is written through [`emit`].
/// - An epoch's probes are made together, through `Resource::state`, each
///   after its start event is written.
/// - An ask is written as [`AppUpdate::EpochReady`], with a token made up
///   for it alone ([`ask_token`]), which nothing held before. The listener
///   is told to stand first, so an answer written from then on is kept
///   for that ask. It is answered by whoever is there once it is written,
///   with a line that holds its token: a yes is an approval, and a no, or
///   a line that is no answer, is a cancel. Where nobody is there, or
///   everyone who was leaves with no answer, the ask is unanswered, which
///   the core ends as a run that needs approval.
/// - An operation is run to its end, its output streamed as it comes,
///   after its start event is written.
/// - A run's removals are probed together as an epoch's atoms are, with
///   no start event, once the sets were read again: the run's own set
///   held to the entries it is to remove the things of, and the other
///   sets as they are now that the run is their one writer
///   ([`Sets::read_again`]). A set that no longer holds one of those
///   entries as read ends the run at once, as [`ApplyError::Set`]. The
///   removal of a secret's file is probed against what lusid wrote of it,
///   read from the file beside the set ([`held_against_secrets`]).
/// - An epoch's entries are recorded in the run's set through its keeper,
///   with what lusid wrote of each secret's file among them, which the
///   driver made as it probed the atom and the core never held
///   ([`SecretsWrote`]). They are on disk before the next effect is
///   done. A set that cannot be written ends the run at once, as
///   [`ApplyError::Set`]: no operation starts that the set does not name.
///
/// A cancel is looked for through `stops` before an epoch's probes are
/// made and before an operation is started, and is fed in place of each.
/// At an ask it is fed in place of the answer. So a cancel cuts nothing in
/// the middle: probes and an operation that are out run to their end, the
/// core is fed that end, and the run stops before the next thing it would
/// start. A run that ends before it next looks ends as it would have.
/// That the run was told to stop is written to the stream beside this, as
/// it is told and with no look ([`ToldToStop::through`]).
///
/// A preview's core asks for no approval and no operation, so its driver
/// makes probes and writes events, and nothing else. The first pass of a
/// listed machine's apply is such a run that `sends` nothing: its events
/// are dropped, and it writes no start event of a probe.
async fn drive(
    mut run: Run,
    opening: Vec<Effect<OperationFailure>>,
    driven: Driven<'_>,
    stops: &mut Stops<'_>,
) -> Result<Ending<OperationFailure>, ApplyError> {
    let Driven {
        epochs_count,
        ctx,
        redactor,
        mut keeper,
        sets,
        set,
        offline,
        sends,
        lists,
    } = driven;
    // What lusid wrote of each secret's file this apply probed and has
    // not recorded yet: made as the atom is probed, and handed to the
    // set's keeper with the atom's entry. Nothing else holds it.
    let mut secrets = SecretsWrote::default();
    // The entry of each apt repository this apply has recorded, as the
    // set holds it: the one a key file's digest is recorded into once the
    // key's download has ended.
    let mut repos: HashMap<AtomKey, Entry> = HashMap::new();
    let mut effects: VecDeque<Effect<OperationFailure>> = opening.into();
    loop {
        let effect = effects
            .pop_front()
            .expect("a run that has not ended has asked for something");
        match effect {
            Effect::Emit(update) if sends => emit(update).await?,
            Effect::Emit(_) => {}

            Effect::Probe {
                resource_epoch,
                mut probes,
            } => {
                if !sends {
                    probes.iter_mut().for_each(|probe| probe.started = None);
                }
                if let Some(by) = stops.asked().await {
                    effects.extend(run.step(Input::Canceled { by }));
                    continue;
                }
                info!(
                    epoch = resource_epoch,
                    total = epochs_count,
                    "processing resource epoch"
                );
                // A preview records nothing, so it makes no digest.
                let records = keeper.is_some();
                let (inputs, wrote) = probe_together(probes, ctx, records).await?;
                for (key, wrote) in wrote {
                    secrets.hold(key, wrote);
                }
                for input in inputs {
                    effects.extend(run.step(input));
                }
            }

            Effect::ProbeRemovals { probes } => {
                if let Some(by) = stops.asked().await {
                    effects.extend(run.step(Input::Canceled { by }));
                    continue;
                }
                debug!(
                    removals = probes.len(),
                    "reading what is at each thing to remove"
                );
                let probes = held_against_secrets(probes, sets, set, offline).await?;
                let (inputs, _) = probe_together(probes, ctx, false).await?;
                for input in inputs {
                    effects.extend(run.step(input));
                }
            }

            Effect::Reread { entries } => {
                // A removal deletes on this reading, which is made under
                // the lock or not at all.
                assert!(
                    keeper.is_some(),
                    "the core removes for an apply alone, which is its sets' writer by now",
                );
                debug!(
                    entries = entries.len(),
                    "reading the sets again, as their writer"
                );
                let others = sets.read_again(set, &entries)?;
                effects.extend(run.step(Input::Reread { others }));
            }

            Effect::AskApproval {
                resource_epoch,
                summary,
            } => {
                let token = ask_token()?;
                // The ask stands before it is written, so that no answer
                // of a front end that read it is dropped.
                stops.listener.stand().await;
                emit(AppUpdate::EpochReady {
                    resource_epoch,
                    token: token.clone(),
                    summary,
                })
                .await?;
                // A signal that was taken, or comes while the ask waits,
                // ends the wait: a run at an ask that nobody answers is
                // stopped by one too.
                let asked = tokio::select! {
                    biased;
                    Ok(_) = stops.signalled.wait_for(|signalled| *signalled) => None,
                    asked = stops.listener.ask(token, Wants::Approval) => Some(asked),
                };
                let input = match asked {
                    None => Input::Canceled {
                        by: AbortedBy::Signal,
                    },
                    Some(Asked::Cancel) => Input::Canceled {
                        by: AbortedBy::Cancel,
                    },
                    Some(Asked::Answered(Answered::Yes)) => Input::Approved,
                    Some(Asked::Answered(Answered::No)) => Input::Canceled { by: AbortedBy::No },
                    // A password is no answer to an ask about a change,
                    // and the listener gives none to one.
                    Some(Asked::Answered(Answered::NotAnAnswer) | Asked::Password(_)) => {
                        Input::Canceled {
                            by: AbortedBy::NotAnAnswer,
                        }
                    }
                    // An ask whose time ran out ends as one
                    // nobody was there for: the listener's log says which.
                    Some(Asked::Answered(Answered::Nobody | Answered::TimedOut)) => {
                        Input::Unanswered
                    }
                };
                effects.extend(run.step(input));
            }

            Effect::RunOperation {
                index,
                atoms,
                operation,
                started,
            } => {
                // The versions from before the run's first package
                // change are in its record ahead of that change. The
                // list is read ahead of the look for a cancel, so that
                // nothing stands between that look and the operation's
                // start but the start event.
                lists.take_before(&operation).await?;
                if let Some(by) = stops.asked().await {
                    effects.extend(run.step(Input::Canceled { by }));
                    continue;
                }
                emit(started).await?;
                debug!(?index, ?atoms, "running an operation");
                let done = run_operation(index, &operation, ctx, redactor).await;
                // The set holds the key file lusid wrote before the run
                // goes on: nothing knows a download's bytes sooner.
                if done.is_ok()
                    && let Some(keeper) = keeper.as_mut()
                    && let Some((key, wrote)) = key_file_wrote(&operation).await
                    && let Some(entry) = repos.get(&key)
                {
                    let entry = Entry {
                        key_file: Some(wrote),
                        ..entry.clone()
                    };
                    keeper.record(vec![entry], SecretsWrote::default()).await?;
                }
                effects.extend(run.step(Input::OperationDone(done)));
            }

            Effect::Record {
                resource_epoch,
                entries,
            } => {
                debug!(
                    epoch = resource_epoch,
                    entries = entries.len(),
                    "recording in the set"
                );
                let keeper = keeper
                    .as_mut()
                    .expect("the core records for an apply alone, which keeps its set");
                let mut of_these = SecretsWrote::default();
                for entry in &entries {
                    if let Some(wrote) = secrets.take(&entry.key) {
                        of_these.hold(entry.key.clone(), wrote);
                    }
                    if entry.key.resource_type() == AptRepo::ID {
                        repos.insert(entry.key.clone(), entry.clone());
                    }
                }
                keeper.record(entries, of_these).await?;
            }

            Effect::Forget { entries } => {
                debug!(entries = entries.len(), "forgetting in the set");
                let keeper = keeper
                    .as_mut()
                    .expect("the core forgets for an apply alone, which keeps its set");
                keeper.forget(entries).await?;
            }

            Effect::End(ending) => return Ok(ending),
        }
    }
}

/// Where `operation` is the download of an apt repository's key, which
/// has ended well: the repository's key and the key file lusid wrote, read
/// from the machine as the operation left it, for the repository's entry
/// to hold ([`Entry::key_file`]). `None` for any other operation.
///
/// A key file that cannot be read gives `None` too, and a warning: the
/// entry then holds what it held, so a removal finds the key file other
/// than as recorded, or nothing recorded of it, and leaves both files.
//
// Note(cc): the file is read whole, as the download that made it was, and
// neither is bounded. Trigger: a bound on `download_file`.
//
// Note(cc): the one operation whose end the driver reads the machine
// after. Trigger: a second one, which makes this a method of the
// operation's type that says what it left.
async fn key_file_wrote(operation: &Operation) -> Option<(AtomKey, Wrote)> {
    let Operation::AptRepo(AptRepoOperation::DownloadKey { name, path, .. }) = operation else {
        return None;
    };
    match tokio::fs::read(path.as_path()).await {
        Ok(bytes) => Some((AtomKey::new(AptRepo::ID, name), Wrote::bytes(&bytes))),
        Err(error) => {
            warn!(
                %path,
                %error,
                "the key file lusid just wrote cannot be read, so the set holds no digest of these bytes: a removal of its repository leaves both its files, unless they are the bytes of an earlier download the set holds"
            );
            None
        }
    }
}

/// What the driver of a run does its effects with.
struct Driven<'a> {
    /// How many resource epochs the plan has, for a log line.
    epochs_count: usize,
    ctx: &'a mut Context,
    /// What an operation's output goes through.
    redactor: &'a Redactor,
    /// The run's set as its writer holds it, and `None` for a preview.
    keeper: Option<&'a mut Keeper>,
    /// The machine's sets, and the name of the run's own, for the read
    /// an apply makes of them once it is their writer.
    sets: &'a Sets,
    set: &'a SetName,
    /// Whether the machine is not booted, where nothing runs under
    /// `sudo`.
    offline: bool,
    /// Whether the run's events are written to the stream. Not those of
    /// the first pass of a listed machine's apply, which asks for probes
    /// alone: the apply's own run sends each atom's events as it probes
    /// the atom again.
    sends: bool,
    /// The version lists the run has taken, which the driver takes
    /// ahead of an operation.
    lists: &'a mut Lists,
}

/// What the first pass of a listed machine's apply with no change set
/// is started with: the plan, what the apply covers, the side it was
/// told, and what it carries in, each as the apply's own run is handed it.
struct FirstPass {
    planned: Planned,
    cover: Option<Selected>,
    sided: Option<Sided>,
    owed: Vec<Carried>,
}

/// The probes of a run's removals, each of a secret's file holding the
/// file against what lusid wrote of it: the digest in the file beside the
/// run's set that only the set's owner reads, which is read once, and
/// only where a removal is of a secret's file. The core's own atom holds
/// no digest, and neither does anything the run sends or writes.
///
/// A secret's file the set names with no digest beside it is probed as
/// it is, and so left, with nothing of it read: nothing says that it is
/// as lusid wrote it.
async fn held_against_secrets(
    mut probes: Vec<Probe>,
    sets: &Sets,
    set: &SetName,
    offline: bool,
) -> Result<Vec<Probe>, SetError> {
    let keys: Vec<AtomKey> = probes
        .iter()
        .filter_map(|probe| probe.resource.undoes_a_secret())
        .collect();
    if keys.is_empty() {
        return Ok(probes);
    }
    let wrote = sets.read_secrets_wrote(set, offline, &keys).await?;
    for probe in &mut probes {
        let Some(key) = probe.resource.undoes_a_secret() else {
            continue;
        };
        match wrote.of(&key) {
            Some(wrote) => probe.resource = probe.resource.clone().held_against(wrote.clone()),
            None => warn!(
                %key,
                "the set names a secret's file, and the file beside it holds nothing of what lusid wrote there: the file is left"
            ),
        }
    }
    Ok(probes)
}

/// Make the probes of one epoch together, and return what to feed the
/// core: every atom's answer, or one failure alone. Each probe's start
/// event is written as that probe starts. `Err` is a start event that could
/// not be written.
///
/// Every probe is run to its end, after one of them has failed too: a
/// probe that is dropped leaves its command running, past the worker's
/// exit, and ending it takes a signal that does not reach what a command
/// under `sudo` started. So the join returns as late as its slowest probe.
/// Where a probe of an apply failed, the core is fed that failure, the
/// first in the epoch's order where several did, and hears of no other
/// probe, whatever it answered.
///
/// A preview's failure is an answer, fed back with the rest: that of a
/// probe the core marked [`Probe::goes_on_past_a_failure`]. The core
/// makes the atom unknown or marks its probe as failed, and goes on.
///
/// Where the run `records`, each atom that writes a secret's file gives
/// what lusid wrote of it beside its answer, by the file's key
/// ([`Resource::wrote_of_a_secret`]): the plaintext is at hand here and
/// in no state, and the digest goes to the set's keeper alone. An atom
/// whose digest cannot be made has failed its probe.
async fn probe_together<F>(
    probes: Vec<Probe>,
    ctx: &Context,
    records: bool,
) -> Result<(Vec<Input<F>>, Vec<(AtomKey, Wrote)>), ApplyError> {
    /// Why a probe gave no answer.
    enum NoAnswer {
        /// Its start event could not be written.
        Unsent(ApplyError),

        /// It could not read its atom's state. It carries its atom, since
        /// it is fed to the core alone.
        Failed {
            atom: usize,
            error: ResourceStateError,
        },
    }

    let probing = probes.into_iter().map(|probe| {
        let mut ctx = ctx.clone();
        async move {
            let Probe {
                atom,
                resource,
                goes_on_past_a_failure,
                started,
            } = probe;
            if let Some(started) = started {
                emit(started).await.map_err(NoAnswer::Unsent)?;
            }
            let failed = |error| NoAnswer::Failed { atom, error };
            match resource.state(&mut ctx).await {
                Ok(state) if records => {
                    let wrote = resource.wrote_of_a_secret(&ctx).await.map_err(failed)?;
                    Ok((atom, Ok(state), wrote))
                }
                Ok(state) => Ok((atom, Ok(state), None)),
                Err(error) if goes_on_past_a_failure => {
                    debug!(%resource, %error, "a preview goes on past a probe that failed");
                    Ok((atom, Err(error), None))
                }
                Err(error) => Err(failed(error)),
            }
        }
    });
    let ended = futures_util::future::join_all(probing).await;
    match ended.into_iter().collect::<Result<Vec<_>, NoAnswer>>() {
        Ok(probed) => {
            let mut wrote = Vec::new();
            let inputs: Vec<Input<F>> = probed
                .into_iter()
                .map(|(atom, found, of_a_secret)| {
                    wrote.extend(of_a_secret);
                    Input::Probed { atom, found }
                })
                .collect();
            Ok((inputs, wrote))
        }
        Err(NoAnswer::Failed { atom, error }) => Ok((
            vec![Input::Probed {
                atom,
                found: Err(error),
            }],
            Vec::new(),
        )),
        Err(NoAnswer::Unsent(error)) => Err(error),
    }
}

/// Run one operation to its end, streaming what the stream holds of its
/// output (`output.rs`), each event under the operation's `index`. An
/// operation that cannot be started, such as a program that is not there,
/// fails the same way as one that starts and then fails.
async fn run_operation(
    index: (usize, usize),
    operation: &Operation,
    ctx: &mut Context,
    redactor: &Redactor,
) -> Result<(), OperationFailure> {
    let (output, stdout, stderr) = operation
        .apply(ctx)
        .await
        .map_err(OperationFailure::Operation)?;

    let output_task = async { output.await.map_err(OperationFailure::Operation) };

    let streamed = |stream: OutputStream| {
        async move |written: Vec<Written>| {
            let events = written
                .into_iter()
                .map(|written| output_event(index, stream, written));
            emit_together(events.collect()).await
        }
    };
    let stdout_task = async {
        read_output(
            stdout,
            redactor,
            OUTPUT_BOUND,
            streamed(OutputStream::Stdout),
        )
        .await
        .map_err(OperationFailure::Output)
    };
    let stderr_task = async {
        read_output(
            stderr,
            redactor,
            OUTPUT_BOUND,
            streamed(OutputStream::Stderr),
        )
        .await
        .map_err(OperationFailure::Output)
    };

    drive_operation(output_task, stdout_task, stderr_task).await
}

/// Drive an operation and both of its output streams to their ends, then
/// return the first error, the operation's own ahead of a stream's. A
/// failing command's last lines, such as apt's `E:` line, are often still
/// in its pipes when it exits, so the streams finish before any error
/// returns. A stream that fails drops its pipe, so the command cannot block
/// on a full one while the operation is awaited.
//
// Note(cc): a command that leaves a background child holding its stdout or
// stderr open keeps a stream from ending, so the apply waits on that child,
// on success as on failure.
async fn drive_operation<E>(
    output: impl Future<Output = Result<(), E>>,
    stdout: impl Future<Output = Result<(), E>>,
    stderr: impl Future<Output = Result<(), E>>,
) -> Result<(), E> {
    let (output, stdout, stderr) = tokio::join!(output, stdout, stderr);
    output.and(stdout).and(stderr)
}

/// The event that tells the stream one thing of an operation's output:
/// a chunk of it, or what the stream leaves out.
fn output_event(index: (usize, usize), stream: OutputStream, written: Written) -> AppUpdate {
    match (written, stream) {
        (Written::Chunk(stdout), OutputStream::Stdout) => {
            AppUpdate::OperationApplyStdout { index, stdout }
        }
        (Written::Chunk(stderr), OutputStream::Stderr) => {
            AppUpdate::OperationApplyStderr { index, stderr }
        }
        (Written::Cut, stream) => AppUpdate::OperationApplyOutputCut { index, stream },
        (Written::LeftOut { chunks, bytes }, stream) => AppUpdate::OperationApplyOutputLeftOut {
            index,
            stream,
            chunks,
            bytes,
        },
    }
}

/// Flatten `compute_epochs` output to a map from each atom's key to its
/// resource epoch, for the wire's `PipelineInfo` payload. Every atom of the
/// tree appears exactly once, since `compute_epochs` partitions the leaves
/// across epochs and a key names one atom. A `BTreeMap`, so that two runs
/// of one plan write the same line.
fn build_atom_epoch_map(epochs: &[Vec<(usize, Atom)>]) -> BTreeMap<AtomKey, usize> {
    epochs
        .iter()
        .enumerate()
        .flat_map(|(epoch_idx, atoms)| {
            atoms
                .iter()
                .map(move |(_, atom)| (atom.key.clone(), epoch_idx))
        })
        .collect()
}

/// Tag each leaf with the arena index it would have under
/// `lusid_tree::FlatTree::from` (pre-order, branches and leaves both
/// consuming a slot). Branch positions are still counted; only the leaf
/// indices are kept.
fn enumerate_atoms<T>(tree: PlanTree<T>) -> PlanTree<(usize, T)> {
    fn walk<T>(tree: PlanTree<T>, counter: &mut usize) -> PlanTree<(usize, T)> {
        match tree {
            Tree::Leaf { meta, node } => {
                let idx = *counter;
                *counter += 1;
                Tree::Leaf {
                    meta,
                    node: (idx, node),
                }
            }
            Tree::Branch { meta, children } => {
                *counter += 1;
                Tree::Branch {
                    meta,
                    children: children.into_iter().map(|c| walk(c, counter)).collect(),
                }
            }
        }
    }
    walk(tree, &mut 0)
}

/// Where the run's stream stands: the sequence number of its next line,
/// the record its lines are kept in, and whether stdout still takes them.
struct Stream {
    next_seq: u64,

    /// `None` until the run's record is begun, and for good where it
    /// could not be: that run writes its version and its final event,
    /// which says so, to stdout alone.
    record: Option<Record>,

    /// Whether the run is the worker's own ([`ApplyOptions::carry_on`]).
    carry_on: bool,

    /// Whether stdout takes no more lines, in a run that carries on: the
    /// run has named itself there, or stdout failed before that.
    stdout_over: bool,

    /// The hold a test asked for, until the run has been held at it.
    hold: Option<Hold>,
}

/// The run's stream, behind the lock that serializes access to stdout and
/// to the record across the apply. Operation stdout/stderr are drained
/// concurrently via `tokio::try_join!`, so without a mutex two `emit()`
/// calls can interleave - one task's JSON can land between another's JSON
/// and its trailing newline, which the TUI reads as a single line with
/// trailing characters. Pipe writes are only atomic up to `PIPE_BUF` (4 KiB
/// on Linux, 512 bytes on macOS);
/// AppUpdates with large trees exceed that easily.
///
/// The stream is the process's, as stdout is: one process writes one stream.
static STREAM: LazyLock<Mutex<Stream>> = LazyLock::new(|| {
    Mutex::new(Stream {
        next_seq: 0,
        record: None,
        carry_on: false,
        stdout_over: false,
        hold: None,
    })
});

/// Write `update` as the next line of the stream, by itself: one call of
/// [`write_next`], under the stream's lock.
async fn emit(update: AppUpdate) -> Result<(), ApplyError> {
    emit_together(vec![update]).await
}

/// Write each of `updates` as the next lines of the stream, in order and
/// under one hold of the stream's lock, so that no other line of the
/// stream stands between them. It stops at the first that fails.
async fn emit_together(updates: Vec<AppUpdate>) -> Result<(), ApplyError> {
    let mut stream = STREAM.lock().await;
    for update in updates {
        write_next(&mut stream, update).await?;
    }
    Ok(())
}

/// Write `update` as the next line of `stream`: one JSON line, numbered
/// and timed, in the run's record and on stdout, then a flush. It is the
/// one place a line is written, so the record's lines are stdout's, for
/// as far as stdout takes the stream.
///
/// The line is numbered and timed under the lock it is written under, so
/// the numbers rise in the order of the lines. A line whose write fails has
/// used its number, since how much of it reached the reader is not known.
///
/// Each of the two is written whatever became of the other, so the final
/// event of a run that failed on one reaches the other. The record's
/// failure is returned ahead of stdout's. A record whose write failed takes
/// no later line ([`Record::write_line`]), so the lines after it, the final
/// event among them, go to stdout alone. In a run that carries on and has
/// named itself they go nowhere: stdout takes no line by then, so such a
/// run's record ends with no final event, and the worker's log and its
/// exit code say why.
///
/// A run that carries on ([`ApplyOptions::carry_on`]) writes no line on
/// stdout after the one that names it: whoever started it reads the name
/// there, and follows the run through its record. So no line of a run in
/// flight waits on a reader. A stdout that fails before that line is the
/// run's watcher gone, and no failure: the run says so once in its log.
/// A run whose record could not be begun names no run, and both of its
/// lines go to stdout.
///
/// The flush is load-bearing: the TUI reads line-by-line with
/// `AsyncBufRead::lines()`, so buffering would make progress updates
/// invisible to the reader even though the work completed long before.
///
/// The record is synced to the disk once the final event is written to it
/// ([`Record::write_final_line`]), so a run that said how it ended keeps
/// that through a machine that goes down after.
///
/// A test's hold is waited at here, once the line of its event is written
/// and under the stream's lock, so the held run writes no line after it.
//
// Note(cc): no line before the final event is synced as it is written, so
// a machine that goes down mid-run may lose the last lines of the run in
// flight. A lost `HandlersOwed` leaves a handler that was owed unfired by
// the next apply, and a lost `HandlersSettled` has it fire again. The
// trigger to sync each line is a record read to see what a run in flight
// did before its machine went down.
async fn write_next(stream: &mut Stream, update: AppUpdate) -> Result<(), ApplyError> {
    let sequenced = Sequenced::at(stream.next_seq, Timestamp::now(), update);
    let held_here = stream
        .hold
        .as_ref()
        .is_some_and(|hold| hold.event == event_name(&sequenced.event));
    let mut line = serde_json::to_vec(&sequenced).map_err(ApplyError::JsonOutput)?;
    line.push(b'\n');
    stream.next_seq += 1;

    let recorded = match &mut stream.record {
        Some(record) if matches!(sequenced.event, AppUpdate::RunEnded(_)) => {
            record.write_final_line(&line).await
        }
        Some(record) => record.write_line(&line).await,
        None => Ok(()),
    };
    let written = if stream.stdout_over {
        Ok(())
    } else {
        let written = write_stdout(&line).await;
        if stream.carry_on {
            if let Err(error) = &written {
                info!(%error, "stdout does not take the stream: the run's watcher has gone, and the run carries on with its record alone");
            }
            stream.stdout_over =
                written.is_err() || matches!(sequenced.event, AppUpdate::RunStarted(_));
            Ok(())
        } else {
            written
        }
    };
    let held = match stream.hold.take_if(|_| held_here) {
        Some(hold) => wait_at(&hold).await,
        None => Ok(()),
    };
    recorded.map_err(ApplyError::from).and(written).and(held)
}

/// The name of `update` as a line of the stream writes it: the one key of
/// the line's `event`.
fn event_name(update: &AppUpdate) -> String {
    match serde_json::to_value(update) {
        Ok(serde_json::Value::Object(event)) => event.keys().next().cloned().unwrap_or_default(),
        _ => String::new(),
    }
}

/// Wait at the gate of `hold` until the test that made it lets the run go:
/// open the FIFO to read, which waits for the test to open it to write,
/// then read once, for one byte. A byte the test wrote lets the run go,
/// and so does the gate's end.
///
/// One read, and never a read to the gate's end: a run that was given its
/// byte waits for nothing more, so it never rests on an end that a
/// FIFO's reader on a Mac can miss ([`Hold`]).
async fn wait_at(hold: &Hold) -> Result<(), ApplyError> {
    let unwaited = |source| ApplyError::Hold {
        gate: hold.gate.clone(),
        source,
    };
    info!(event = %hold.event, gate = %hold.gate.display(), "held at a test's gate");
    let mut gate = tokio::fs::File::open(&hold.gate).await.map_err(unwaited)?;
    let mut let_go = [0; 1];
    // A byte and the end each let the run go, so how much came is not
    // looked at.
    let _ = gate.read(&mut let_go).await.map_err(unwaited)?;
    info!(event = %hold.event, "let go");
    Ok(())
}

/// Write `line` to stdout, and flush it.
async fn write_stdout(line: &[u8]) -> Result<(), ApplyError> {
    let mut stdout = tokio::io::stdout();
    stdout
        .write_all(line)
        .await
        .map_err(ApplyError::WriteStdout)?;
    stdout.flush().await.map_err(ApplyError::FlushStdout)
}

/// What a run by a worker that is root is refused: each atom it covers
/// that never runs as root, a `brew`, a `brew-refresh` or a
/// `brew-upgrade` atom, since Homebrew refuses root and the atom's probe
/// or its change would fail there. Empty for a worker that is not root,
/// and for a run that covers no such atom.
fn never_as_root(worker_is_root: bool, run: &Run) -> Vec<NeverAsRoot> {
    match worker_is_root {
        true => run.covers_what_never_runs_as_root(),
        false => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lusid_operation::operations::file::FilePath;
    use lusid_params::SourceName;
    use lusid_resource::file::FileResource;
    use lusid_system::{Arch, Hostname, Linux, Os, User};

    use crate::message::redactor_of;

    /// An operation that fails at once still has the rest of its output
    /// streamed, so the line a failing command ends on reaches the stream.
    #[tokio::test]
    async fn a_failed_operation_drains_its_output_first() {
        let streamed = std::sync::atomic::AtomicBool::new(false);
        let output = async {
            Err(ApplyError::ReadOperationStdio(std::io::Error::other(
                "failed",
            )))
        };
        let stdout = async {
            tokio::task::yield_now().await;
            streamed.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        };

        let result = drive_operation(output, stdout, async { Ok(()) }).await;

        assert!(matches!(result, Err(ApplyError::ReadOperationStdio(_))));
        assert!(streamed.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// The download of an apt repository's key gives the repository's key
    /// and the digest of the key file as the operation left it. No other
    /// operation gives one, and neither does a key file that is not there.
    #[tokio::test]
    async fn the_download_of_a_key_gives_the_digest_of_the_key_file_it_left() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("docker.asc");
        std::fs::write(&path, "a key\n").unwrap();
        let download = |path: &Path| {
            Operation::AptRepo(AptRepoOperation::DownloadKey {
                name: "docker".into(),
                url: "https://example.com/key.asc".into(),
                path: FilePath::new(path.to_string_lossy().into_owned()),
                fingerprints: None,
            })
        };

        assert_eq!(
            key_file_wrote(&download(&path)).await,
            Some(("apt-repo:docker".parse().unwrap(), Wrote::bytes(b"a key\n")))
        );
        assert_eq!(
            key_file_wrote(&download(&dir.path().join("gone.asc"))).await,
            None
        );
        let other = Operation::AptRepo(AptRepoOperation::WriteSources {
            name: "docker".into(),
            path: FilePath::new(path.to_string_lossy().into_owned()),
            content: "a key\n".into(),
        });
        assert_eq!(key_file_wrote(&other).await, None);
    }

    /// The operation's own error is the one reported, ahead of a stream's.
    #[tokio::test]
    async fn the_operation_error_comes_before_a_stream_error() {
        let output = async { Err(ApplyError::ReadOperationStdio(std::io::Error::other("op"))) };
        let stderr = async { Err(ApplyError::WriteStdout(std::io::Error::other("stream"))) };

        let result = drive_operation(output, async { Ok(()) }, stderr).await;

        assert!(matches!(result, Err(ApplyError::ReadOperationStdio(_))));
    }

    /// Each kind of error a run can end on maps to its kind in the final
    /// event, with the error's own message: none holds a secret of the
    /// run, so each is as the error wrote it. An abort, a run that needs
    /// approval and a clean end are no failure.
    #[test]
    fn run_ending_gives_each_error_its_kind() {
        use lusid_operation::operations::file::FileApplyError;
        use lusid_plan::ItemPlace;
        use lusid_resource::file::FileStateError;

        let span = || Span::new(SourceId::empty(), 0, 0);
        let io_error = || std::io::Error::other("pipe closed");
        let twice = || VersionsError::Twice {
            manager: PackageManager::Apt,
            package: "curl:amd64".to_owned(),
        };
        let root = Path::new("/project");
        let plan_id = PlanId::Path(PathBuf::from("plan.lusid"));
        let redactor = &redactor_of(&["hunter2hunter2"]);
        let not_as_approved = vec![
            unapproved("/b", Difference::Change { predicted: false }),
            unapproved("/a", Difference::WasUnknown {}),
            unapproved("/b", handlers("web/conf")),
        ];
        let cases: Vec<(ApplyError, RunErrorKind)> = vec![
            (
                PlanError::InvalidUtf8(String::from_utf8(vec![0xff]).unwrap_err()).into(),
                RunErrorKind::Plan {
                    file: "plan.lusid".into(),
                    span: None,
                },
            ),
            (
                KeyConflict {
                    key: "file:/etc/motd".parse().unwrap(),
                    places: vec![
                        ItemPlace {
                            path: "motd".parse().unwrap(),
                            plan_id: plan_id.clone(),
                        },
                        ItemPlace {
                            path: "web/motd".parse().unwrap(),
                            plan_id: PlanId::Path(PathBuf::from("plans/web.lusid")),
                        },
                    ],
                }
                .into(),
                RunErrorKind::KeyConflict {
                    key: "file:/etc/motd".parse().unwrap(),
                    places: vec![
                        ConflictPlace {
                            path: "motd".parse().unwrap(),
                            file: "plan.lusid".into(),
                        },
                        ConflictPlace {
                            path: "web/motd".parse().unwrap(),
                            file: "plans/web.lusid".into(),
                        },
                    ],
                },
            ),
            (
                EpochError::CycleDetected {
                    remaining: 2,
                    on_cycle: vec![0, 1],
                }
                .into(),
                RunErrorKind::Dependencies,
            ),
            (
                Box::new(EntryNamesNothing {
                    field: lusid_plan::EntryField::Requires,
                    entry: lusid_plan::Requirement::Key("apt:ngnix".parse().unwrap()),
                    place: ItemPlace {
                        path: "web".parse().unwrap(),
                        plan_id: plan_id.clone(),
                    },
                    types: vec!["file".into()],
                })
                .into(),
                RunErrorKind::Dependencies,
            ),
            (
                MergeCycle {
                    atoms: vec![(
                        "file:/etc/motd".parse().unwrap(),
                        vec!["motd".parse().unwrap(), "web/motd".parse().unwrap()],
                    )],
                }
                .into(),
                RunErrorKind::Dependencies,
            ),
            (LoadError::NoAliasForIdentity.into(), RunErrorKind::Secrets),
            (
                HostPathValidationError::FileSourceMissing {
                    path: SourceName::InProject("missing".into()),
                    span: span(),
                }
                .into(),
                // A source written in no file.
                RunErrorKind::HostPath {
                    file: None,
                    span: None,
                },
            ),
            (
                ApplyError::ResourceState {
                    error: ResourceStateError::File(FileStateError::MissingSecret {
                        name: "key".into(),
                    }),
                    atom: AtomKey::new("file", "/etc/motd"),
                },
                RunErrorKind::Probe {
                    atom: AtomKey::new("file", "/etc/motd"),
                },
            ),
            (
                ApplyError::OperationApply {
                    error: OperationApplyError::File(FileApplyError::MissingSecret {
                        name: "key".into(),
                    }),
                    atoms: vec![AtomKey::new("apt", "curl"), AtomKey::new("apt", "vim")],
                },
                RunErrorKind::Operation {
                    atoms: vec![AtomKey::new("apt", "curl"), AtomKey::new("apt", "vim")],
                },
            ),
            (
                NothingNamed {
                    names: vec!["web/nginx".parse().expect("a path")],
                    types: vec!["apt".into()],
                }
                .into(),
                RunErrorKind::Selection {
                    names: vec!["web/nginx".parse().expect("a path")],
                },
            ),
            (
                ApplyError::ChangeSet {
                    name: "/tmp/change-set.json".to_owned(),
                    reason: ChangeSetRefusal::Unread {
                        path: PathBuf::from("/tmp/change-set.json"),
                        source: io_error(),
                    },
                },
                RunErrorKind::ChangeSet,
            ),
            (
                // Each difference is held as the core gave it, in its
                // order: an atom that is there for its own change and for
                // a handler it fires is there twice.
                ApplyError::NotAsApproved {
                    resource_epoch: 1,
                    total: 3,
                    differences: not_as_approved.clone(),
                },
                RunErrorKind::NotAsApproved {
                    resource_epoch: 1,
                    differences: not_as_approved,
                },
            ),
            (
                ApplyError::ReadOperationStdio(io_error()),
                RunErrorKind::Environment,
            ),
            (
                ApplyError::VersionListBefore {
                    manager: PackageManager::Apt,
                    error: twice(),
                },
                RunErrorKind::Environment,
            ),
            (
                ApplyError::VersionListAfter {
                    manager: PackageManager::Apt,
                    error: twice(),
                },
                RunErrorKind::Environment,
            ),
            (
                ApplyError::WriteStdout(io_error()),
                RunErrorKind::Environment,
            ),
            (
                ApplyError::JsonParameters(serde_json::from_str::<()>("{").unwrap_err()),
                RunErrorKind::Environment,
            ),
            (
                ApplyError::JsonOutput(serde_json::from_str::<()>("{").unwrap_err()),
                RunErrorKind::Environment,
            ),
            (
                ApplyError::FlushStdout(io_error()),
                RunErrorKind::Environment,
            ),
            (
                ApplyError::Hold {
                    gate: PathBuf::from("/tmp/gate"),
                    source: io_error(),
                },
                RunErrorKind::Environment,
            ),
            (
                RecordError::MakeDir {
                    dir: PathBuf::from("/var/lib/lusid/runs"),
                    source: io_error(),
                }
                .into(),
                RunErrorKind::Environment,
            ),
            (
                SetError::NotRoot {
                    dir: PathBuf::from("/var/lib/lusid/sets"),
                    uid: 1000,
                }
                .into(),
                RunErrorKind::Environment,
            ),
            (
                RecordError::ApplyInFlight {
                    run: "20261206-023643-123-apply".parse().expect("a run's name"),
                    path: PathBuf::from("/var/lib/lusid/runs/20261206-023643-123-apply.jsonl"),
                }
                .into(),
                RunErrorKind::ApplyInFlight {
                    run: "20261206-023643-123-apply".parse().expect("a run's name"),
                },
            ),
        ];
        for (error, kind) in cases {
            let message = error.to_string();
            assert!(!message.is_empty());
            let ending = run_ending(&Err(error), root, &plan_id, no_source, redactor);
            assert_eq!(
                ending,
                RunEnding::Failed {
                    error: RunError { kind, message }
                },
            );
        }

        assert_eq!(
            run_ending(
                &Err(ApplyError::Aborted {
                    resource_epoch: 1,
                    total: 3,
                    at: AbortedAt::Operation { index: (2, 1) },
                    by: AbortedBy::Cancel,
                    again: Again::Apply,
                }),
                root,
                &plan_id,
                no_source,
                redactor,
            ),
            RunEnding::Aborted {
                resource_epoch: 1,
                at: AbortedAt::Operation { index: (2, 1) },
                by: AbortedBy::Cancel,
            },
        );
        let needs_approval = vec![
            unapproved("/a", Difference::WasUnknown {}),
            unapproved("/a", handlers("web/conf")),
        ];
        assert_eq!(
            run_ending(
                &Err(ApplyError::NeedsApproval {
                    resource_epoch: 1,
                    total: 3,
                    ask: EpochAsk::Unknown,
                    differences: needs_approval.clone(),
                }),
                root,
                &plan_id,
                no_source,
                redactor,
            ),
            RunEnding::NeedsApproval {
                resource_epoch: 1,
                ask: EpochAsk::Unknown,
                differences: needs_approval,
            },
        );
        assert_eq!(
            run_ending(&Ok(true), root, &plan_id, no_source, redactor),
            RunEnding::Succeeded { had_changes: true },
        );
        assert_eq!(
            run_ending(&Ok(false), root, &plan_id, no_source, redactor),
            RunEnding::Succeeded { had_changes: false },
        );
    }

    /// A probe that fails by a command it captured holds the whole of what
    /// that command wrote on its stderr.
    #[test]
    fn the_final_event_s_message_holds_redacted_in_the_place_of_a_staged_secret_in_a_failed_probe_s_stderr()
     {
        use lusid_resource::file::FileStateError;

        let failure = lusid_cmd::CommandError::Failure {
            command: "sudo -A stat /etc/motd".to_owned(),
            stderr: "sudo: unable to read /run/hunter2hunter2\n".to_owned(),
        };
        let atom = AtomKey::new("file", "/etc/motd");
        let error = ApplyError::ResourceState {
            error: ResourceStateError::File(FileStateError::Probe(failure.into())),
            atom: atom.clone(),
        };

        let ending = run_ending(
            &Err(error),
            Path::new("/project"),
            &PlanId::Path(PathBuf::from("plan.lusid")),
            no_source,
            &redactor_of(&["hunter2hunter2"]),
        );

        let message = "file state error: command failed: sudo -A stat /etc/motd\n\
                       sudo: unable to read /run/<redacted>\n";
        assert_eq!(
            ending,
            RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::Probe { atom },
                    message: message.to_owned(),
                },
            },
        );
    }

    fn unapproved(path: &str, difference: Difference) -> Unapproved {
        Unapproved {
            atom: AtomKey::new("file", path),
            difference,
        }
    }

    fn handlers(item: &str) -> Difference {
        Difference::Handlers {
            item: item.parse().expect("the test's path is one"),
        }
    }

    /// The refusal's message names each key with where the plan last
    /// declared it, each other set that holds one, and both roads out.
    #[test]
    fn format_every_made_dropped_names_each_key_the_sets_that_hold_one_and_both_roads_out() {
        let dropped = |key: &str, paths: &[&str], sets: &[&str]| DroppedMade {
            key: key.parse().expect("the test's key is one"),
            paths: paths
                .iter()
                .map(|path| path.parse().expect("the test's path is one"))
                .collect(),
            sets: sets.iter().map(|set| (*set).to_owned()).collect(),
        };
        let message = format_every_made_dropped(&[
            dropped("file:/etc/motd", &["web/motd", "base/motd"], &[]),
            dropped("apt:curl", &["tools"], &["infra"]),
            dropped("file:/etc/issue", &["web/issue"], &["infra", "nas"]),
        ]);
        for named in [
            "none of the 3 thing(s)",
            "file:/etc/motd (web/motd, base/motd); apt:curl (tools), held too by the set infra; \
             file:/etc/issue (web/issue), held too by the sets infra and nas. A run",
            "nothing was probed, nothing is forgotten, and the set is as it was",
            "say so in it, as a file's `state: \"absent\"` does",
            "To have lusid leave a thing and forget it, name its key in the plan file's \
             `forget`, a list of keys beside `setup`, as `forget: [\"file:/etc/motd\"]`",
        ] {
            assert!(message.contains(named), "{named:?} is named: {message}");
        }
        for unsaid in ["yet", "no plan can"] {
            assert!(
                !message.contains(unsaid),
                "the second road is there: {message}"
            );
        }
    }

    /// The message says what was found and names each atom with how it
    /// differs and its mark. Every answer was a prediction, so it says the
    /// run's own earlier change may be the cause, beside a machine or a
    /// plan that changed, and claims neither. It never says the machine
    /// moved.
    #[test]
    fn format_not_as_approved_of_predictions_alone_says_an_earlier_change_may_have_missed() {
        let differences = [
            unapproved("/a", Difference::OtherChange { predicted: true }),
            unapproved("/b", Difference::Change { predicted: true }),
        ];
        assert_eq!(
            format_not_as_approved(1, 3, &differences),
            "resource epoch 2 of 3 is not as its change set approved: \
             file:/a would change another way than was approved \
             (a prediction, made ahead of an earlier change); \
             file:/b would change, where no change was approved \
             (a prediction, made ahead of an earlier change). \
             An earlier change of this run did other than the preview predicted, \
             or the machine or the plan has changed since the preview; \
             lusid cannot tell which. \
             No operation of that epoch was run; \
             epoch 1 has already been applied to the target. \
             Preview again, and apply that change set.",
        );
    }

    /// An answer that was no prediction was probed before the run changed
    /// anything, so the machine or the plan has changed since the preview,
    /// and the message says so beside any prediction.
    #[test]
    fn format_not_as_approved_of_an_answer_that_was_no_prediction_says_the_machine_or_the_plan_changed()
     {
        let differences = [
            unapproved("/a", Difference::NoChange {}),
            unapproved("/b", Difference::OtherChange { predicted: true }),
        ];
        let message = format_not_as_approved(0, 2, &differences);
        assert_eq!(
            message,
            "resource epoch 1 of 2 is not as its change set approved: \
             file:/a would not change, where a change was approved; \
             file:/b would change another way than was approved \
             (a prediction, made ahead of an earlier change). \
             Where a difference is of no prediction, nothing the run did before it probed \
             that atom can have caused it, so the machine or the plan has changed since \
             the preview. \
             No operation of that epoch was run; no earlier epochs ran. \
             Preview again, and apply that change set.",
        );
        assert!(!message.contains("did other than"), "{message}");
    }

    /// Handlers listed on no atom with a difference of its own come of an
    /// item that gained an `on_change`, so the plan was edited. Where an
    /// atom they are listed on changed and was not approved to, the
    /// message does not say that the plan was edited.
    #[test]
    fn format_not_as_approved_says_the_plan_was_edited_only_of_an_item_none_of_whose_atoms_differs()
    {
        let edited = format_not_as_approved(
            0,
            1,
            &[
                unapproved("/a", handlers("web/conf")),
                unapproved("/b", handlers("web/conf")),
            ],
        );
        assert!(
            edited.starts_with("resource epoch 1 of 1 is not as its change set approved: "),
            "{edited}"
        );
        assert!(
            edited.contains(
                "Every atom that fires the `on_change` of web/conf changed as approved, \
                 so the plan was edited since the preview: it gained that `on_change`."
            ),
            "{edited}"
        );
        assert!(!edited.contains("did other than"), "{edited}");

        // `/b` changed where no change was approved, and `/a`, of the same
        // item, changed as approved, with the handlers held for it: they
        // are listed on `/b` alone.
        let one_atom_changed = format_not_as_approved(
            0,
            1,
            &[
                unapproved("/b", Difference::Change { predicted: true }),
                unapproved("/b", handlers("web/conf")),
            ],
        );
        assert!(!one_atom_changed.contains("edited"), "{one_atom_changed}");
        assert!(
            one_atom_changed.contains("did other than the preview predicted"),
            "{one_atom_changed}"
        );

        // The item gained its `on_change`, so the handlers are listed on
        // `/a` too. Not every atom they are listed on changed as approved,
        // so the message does not say that every one did, and falls back
        // to the causes it cannot tell apart.
        let gained_beside_a_change = format_not_as_approved(
            0,
            1,
            &[
                unapproved("/b", Difference::Change { predicted: true }),
                unapproved("/a", handlers("web/conf")),
                unapproved("/b", handlers("web/conf")),
            ],
        );
        assert!(
            !gained_beside_a_change.contains("changed as approved"),
            "{gained_beside_a_change}"
        );
        assert!(
            gained_beside_a_change.contains("or the machine or the plan has changed"),
            "{gained_beside_a_change}"
        );
    }

    /// An edited plan and an answer that was no prediction: the message
    /// says both.
    #[test]
    fn format_not_as_approved_says_both_causes_where_both_hold() {
        let message = format_not_as_approved(
            0,
            1,
            &[
                unapproved("/a", Difference::Change { predicted: false }),
                unapproved("/b", handlers("db")),
            ],
        );
        assert!(
            message.contains("so the machine or the plan has changed since the preview"),
            "{message}"
        );
        assert!(
            message.contains("the `on_change` of db changed as approved"),
            "{message}"
        );
        assert!(!message.contains("did other than"), "{message}");
    }

    /// A run that needs approval says what needs it, that nothing in the
    /// change set approves it and that nobody was there to ask, and names
    /// no cause: nothing is wrong.
    #[test]
    fn format_needs_approval_names_each_change_the_preview_could_not_know_and_the_handlers_it_fires()
     {
        let differences = [
            unapproved("/b", Difference::WasUnknown {}),
            unapproved("/b", handlers("web")),
        ];
        assert_eq!(
            format_needs_approval(1, 2, EpochAsk::Unknown, &differences),
            "resource epoch 2 of 2 needs approval: \
             file:/b would change, which the preview could not know; \
             file:/b would fire the `on_change` of web, which was not approved as it would fire. \
             The change set approves no such change, and nobody was there to answer the ask. \
             No operation of that epoch was run; \
             epoch 1 has already been applied to the target. \
             Preview again, and apply that change set.",
        );
    }

    /// The password's ask is no epoch's, and comes before the first.
    #[test]
    fn the_messages_of_a_run_that_ended_at_the_password_s_ask_name_no_epoch_and_say_nothing_was_changed()
     {
        let unanswered = format_needs_approval(0, 3, EpochAsk::Sudo, &[]);
        assert_eq!(
            unanswered,
            "the run has a step that needs root, sudo asked for a password, and nobody gave it. \
             A run waits 10 minutes at that ask for a person to give one at a terminal, \
             counted from the ask. Nothing was probed and nothing was changed. Run again and \
             give the password within that time, on a terminal, or run on a machine whose sudo \
             asks this user for none."
        );
        let refused = format_aborted(0, 3, AbortedAt::SudoAsk, AbortedBy::No, Again::Apply);
        assert_eq!(
            refused,
            "aborted at the ask for the sudo password, before anything was probed: a front \
             end said no. Nothing was changed. Re-run to be asked again."
        );
    }

    /// The listener lets the password's ask stand for as long as the run
    /// waits for a person, so an ask it gives back as unanswered, with no
    /// door open or with one that never answered, ends the run as one that
    /// needs approval, exit 4, at no epoch. A no, a line that is no
    /// answer, a cancel and a signal each end it as aborted.
    #[test]
    fn a_password_s_ask_the_run_waited_on_and_nobody_answered_ends_the_run_as_needing_approval_and_each_other_end_of_it_as_aborted()
     {
        for unanswered in [Answered::TimedOut, Answered::Nobody] {
            let asked = Asked::Answered(unanswered);
            let ended = ended_with_no_password(Some(&asked), 3, Again::Apply);
            let ending = error_ending(
                &ended,
                Path::new("/project"),
                &PlanId::Path(PathBuf::from("plan.lusid")),
                |_| None,
                &redactor_of(&[]),
            );
            assert_eq!(
                ending,
                RunEnding::NeedsApproval {
                    resource_epoch: 0,
                    ask: EpochAsk::Sudo,
                    differences: Vec::new(),
                },
                "{unanswered:?}"
            );
            assert_eq!(ending.exit_code(), 4, "{unanswered:?}");
        }
        let aborted_by =
            |asked: Option<Asked>| match ended_with_no_password(asked.as_ref(), 3, Again::Apply) {
                ApplyError::Aborted {
                    resource_epoch: 0,
                    at: AbortedAt::SudoAsk,
                    by,
                    ..
                } => by,
                other => panic!("{other:?}"),
            };
        assert_eq!(aborted_by(None), AbortedBy::Signal);
        assert_eq!(aborted_by(Some(Asked::Cancel)), AbortedBy::Cancel);
        assert_eq!(
            aborted_by(Some(Asked::Answered(Answered::No))),
            AbortedBy::No
        );
        assert_eq!(
            aborted_by(Some(Asked::Answered(Answered::Yes))),
            AbortedBy::NotAnAnswer
        );
    }

    /// `sudo`'s words reach the final event through the run's redactor,
    /// which holds the password the run was given by then.
    #[test]
    fn a_run_that_sudo_did_not_grant_ends_as_failed_by_its_environment_with_what_sudo_said_redacted()
     {
        let error = ApplyError::SudoNotGranted {
            passwords: 1,
            said: "sudo: hunter2hunter2: 1 incorrect password attempt".to_owned(),
        };
        let redactor = redactor_of(&["hunter2hunter2"]);
        let ending = error_ending(
            &error,
            Path::new("/project"),
            &PlanId::Path(PathBuf::from("plan.lusid")),
            |_| None,
            &redactor,
        );
        let RunEnding::Failed { error } = &ending else {
            panic!("{ending:?}");
        };
        assert_eq!(error.kind, RunErrorKind::Environment);
        assert_eq!(ending.exit_code(), 2);
        assert_eq!(
            error.message,
            "the run has a step that needs root, and sudo did not grant it, before anything \
             was probed or changed. sudo asked for the password once and granted nothing: the \
             password was wrong, or this user may not run a command as root. sudo said:\nsudo: \
             <redacted>: 1 incorrect password attempt"
        );
    }

    /// A `sudo` that refused and asked for nothing is given no count.
    #[test]
    fn the_message_of_a_run_that_sudo_did_not_grant_names_no_password_where_sudo_asked_for_none() {
        assert_eq!(
            format_sudo_not_granted(0, "sudo: a password is required"),
            "the run has a step that needs root, and sudo did not grant it, before anything \
             was probed or changed. sudo said:\nsudo: a password is required"
        );
    }

    /// An epoch's ask that nobody answered names no change set and no
    /// difference, since the run was held to none.
    #[test]
    fn format_needs_approval_of_an_epoch_s_ask_says_nobody_was_there_and_names_no_change_set() {
        assert_eq!(
            format_needs_approval(0, 2, EpochAsk::Epoch, &[]),
            "resource epoch 1 of 2 needs approval, and nobody was there to answer the ask. \
             No operation of that epoch was run; no earlier epochs ran. \
             Apply again where someone can answer.",
        );
    }

    /// A change the preview could not know stops a run as not as approved
    /// only beside another difference, and the message gives it no cause of
    /// its own. A handler that an unknown atom fires is not an edited plan,
    /// and one that no unknown atom fires is.
    #[test]
    fn format_not_as_approved_of_an_unknown_beside_another_difference_names_both() {
        let beside_a_prediction = [
            unapproved("/b", Difference::WasUnknown {}),
            unapproved("/b", handlers("web")),
            unapproved("/c", Difference::Change { predicted: true }),
        ];
        let message = format_not_as_approved(1, 2, &beside_a_prediction);
        assert!(
            message.starts_with(
                "resource epoch 2 of 2 is not as its change set approved: \
                 file:/b would change, which the preview could not know; "
            ),
            "{message}"
        );
        assert!(message.contains("did other than"), "{message}");
        assert!(!message.contains("edited"), "{message}");

        let by_another = [
            unapproved("/b", Difference::WasUnknown {}),
            unapproved("/a", handlers("db")),
        ];
        let message = format_not_as_approved(1, 2, &by_another);
        assert!(
            message.starts_with("resource epoch 2 of 2 is not as"),
            "{message}"
        );
        assert!(
            message.contains("the `on_change` of db changed as approved"),
            "{message}"
        );
    }

    #[test]
    fn format_not_as_approved_counts_the_differences_past_those_it_names() {
        let differences: Vec<Unapproved> = (0..11)
            .map(|n| {
                unapproved(
                    &format!("/{n}"),
                    Difference::OtherChange { predicted: false },
                )
            })
            .collect();
        let message = format_not_as_approved(0, 1, &differences);
        assert!(
            message.contains("file:/7 would change another way than was approved; and 3 more. ")
        );
        assert!(!message.contains("file:/8 "), "{message}");
    }

    /// A reader of plan sources for an error that names none.
    fn no_source(_file: &str) -> Option<String> {
        None
    }

    /// A scratch project, planned as the worker plans it.
    struct ScratchPlans {
        dir: tempfile::TempDir,
    }

    impl ScratchPlans {
        /// Write each `(name, source)` of `files` into a fresh directory,
        /// each at its name in the project.
        fn new(files: &[(&str, &str)]) -> Self {
            let dir = tempfile::TempDir::new().expect("create the scratch plan directory");
            for (name, source) in files {
                let file = dir.path().join(name);
                std::fs::create_dir_all(file.parent().expect("a file is in a directory"))
                    .expect("create a plan file's directory");
                std::fs::write(file, source).expect("write a plan file");
            }
            Self { dir }
        }

        /// The kind of the error in the final event, as [`Self::failed`]
        /// gives it.
        async fn failed_kind(&self) -> RunErrorKind {
            self.failed().await.kind
        }

        /// Plan `plan.lusid` with no parameters, and return the error in the
        /// final event of the run that the plan's error ends. The system is
        /// a fixed Debian.
        async fn failed(&self) -> RunError {
            self.failed_on(Os::Linux(Linux::Debian { version: 13 }))
                .await
        }

        /// As [`Self::failed`], for a machine whose declared OS is `os`.
        async fn failed_on(&self, os: Os) -> RunError {
            let plan_id = PlanId::Path(PathBuf::from("plan.lusid"));
            let system = System {
                hostname: Hostname::from("scratch".to_string()),
                arch: Arch::X86_64,
                os,
                user: Some(User {
                    name: "scratch".into(),
                    home: "/home/scratch".into(),
                    primary_group: Some("scratch".into()),
                }),
            };
            let error = plan(
                plan_id.clone(),
                None,
                &ParamsContext::new(self.dir.path(), system.os.kind()),
                &mut Store::new(&self.dir.path().join("cache")),
                &system,
            )
            .await
            .expect_err("the plan has a mistake");
            match run_ending(
                &Err(error.into()),
                self.dir.path(),
                &plan_id,
                read_plan_source,
                &Redactor::empty(),
            ) {
                RunEnding::Failed { error } => error,
                other => panic!("a plan error fails the run, got {other:?}"),
            }
        }

        /// The message of the error the plan ends its run on, held to read
        /// as sentences on one line: no Rust debug form of a value, an error
        /// or a span is in it, no location on this machine and no control
        /// character.
        async fn failed_message(&self) -> String {
            let message = self.failed().await.message;
            assert!(!message.contains(char::is_control), "{message:?}");
            let dir = self.dir.path().to_str().expect("a scratch path is UTF-8");
            assert!(!message.contains(dir), "{message}");
            for debug_form in [
                "Spanned",
                "inner:",
                "span:",
                "Some(",
                "Box(",
                "String(",
                "Number(",
                "List [",
                "Object {",
                "Compiler(",
                "Lexer(",
                "Simple",
                "Error {",
                "Error(",
            ] {
                assert!(!message.contains(debug_form), "{debug_form}: {message}");
            }
            message
        }
    }

    /// The span from `start` up to `end`, each a `(line, column)`.
    fn spanning(start: (usize, usize), end: (usize, usize)) -> Option<SourceSpan> {
        let position = |(line, column)| SourcePosition { line, column };
        Some(SourceSpan {
            start: position(start),
            end: position(end),
        })
    }

    /// Plan `source` alone, and hold that its error is placed in its file
    /// from `start` up to `end`, each a `(line, column)`.
    async fn assert_placed(source: &str, start: (usize, usize), end: (usize, usize)) {
        let plans = ScratchPlans::new(&[("plan.lusid", source)]);
        assert_eq!(
            plans.failed_kind().await,
            RunErrorKind::Plan {
                file: "plan.lusid".into(),
                span: spanning(start, end),
            },
        );
    }

    /// A plan file that does not parse: line 4 holds a second `=>`, at
    /// columns 28 and 29.
    #[tokio::test]
    async fn a_load_error_maps_to_the_plan_file_and_the_place() {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) => =>
  - 1
"#;
        assert_placed(plan, (4, 28), (4, 30)).await;
    }

    /// A plan run without a parameter its schema requires: the place is
    /// where the schema declares the parameter, the block on line 6 from
    /// column 5. A block's span runs through its line's ending.
    #[tokio::test]
    async fn a_validation_error_maps_to_the_plan_file_and_the_place() {
        let plan = r#"name: "scratch"
version: "0.1.0"

params:
  path:
    type: "string"

setup: (params, system) => []
"#;
        assert_placed(plan, (6, 5), (7, 1)).await;
    }

    /// A `setup` that reads a variable nothing defines: `nope`, on line 5
    /// at columns 13 to 16.
    #[tokio::test]
    async fn an_evaluation_error_maps_to_the_plan_file_and_the_place() {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: nope
    id: "nope"
"#;
        assert_placed(plan, (5, 13), (5, 17)).await;
    }

    /// A plan item whose parameters no resource takes: `"presnt"`, on line
    /// 8 at columns 14 to 21, is no state of a directory.
    #[tokio::test]
    async fn a_conversion_error_maps_to_the_plan_file_and_the_place() {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "directory"
    params:
      state: "presnt"
      path: "/tmp/x"
"#;
        assert_placed(plan, (8, 14), (8, 22)).await;
    }

    /// A plan file that stops short, after a multi-byte character. Rimu
    /// marks the end of input at the file's byte length, 27 here, where
    /// it holds 26 characters. The place is the file's end: line 3, past
    /// its 6 characters.
    #[tokio::test]
    async fn a_parse_error_at_the_end_of_input_is_placed_at_the_file_s_end() {
        let plan = "# é\nname: \"scratch\"\nsetup:";
        assert_placed(plan, (3, 7), (3, 7)).await;
    }

    /// An error after a multi-byte character, on its line and on a line
    /// below it, is placed at its own line and column, which count the
    /// character as one: `nope` on line 5 at columns 19 to 22, past
    /// `"é"`, and on line 6 at columns 13 to 16, below `# é`.
    #[tokio::test]
    async fn an_error_after_a_multi_byte_character_maps_to_its_own_place() {
        let on_its_line = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "é" + nope
    id: "nope"
"#;
        assert_placed(on_its_line, (5, 19), (5, 23)).await;
        let below_it = r#"# é
name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: nope
    id: "nope"
"#;
        assert_placed(below_it, (6, 13), (6, 17)).await;
    }

    /// A params schema whose list type gives its item a type that is no
    /// string: the place is that type, `3` on line 8 at column 13, and
    /// not the item, the field or the schema it is declared in.
    #[tokio::test]
    async fn a_schema_error_maps_to_the_place_of_the_wrong_type() {
        let plan = r#"name: "scratch"
version: "0.1.0"

params:
  paths:
    type: "list"
    item:
      type: 3

setup: (params, system) => []
"#;
        assert_placed(plan, (8, 13), (8, 14)).await;
    }

    /// A params union whose case marks a field optional with no boolean:
    /// the place is that mark, `"yes"` on line 7 at columns 17 to 21.
    #[tokio::test]
    async fn a_union_schema_error_maps_to_the_place_of_the_wrong_mark() {
        let plan = r#"name: "scratch"
version: "0.1.0"

params:
  - path:
      type: "string"
      optional: "yes"

setup: (params, system) => []
"#;
        assert_placed(plan, (7, 17), (7, 22)).await;
    }

    /// A plan whose `name`, `version` or `setup` is of the wrong type: the
    /// place is that value, `3` on line 1, and not the plan.
    #[tokio::test]
    async fn a_plan_shape_error_maps_to_the_place_of_the_property() {
        for (plan, column) in [
            ("name: 3\nsetup: (params, system) => []\n", 7),
            ("version: 3\nsetup: (params, system) => []\n", 10),
            ("setup: 3\n", 8),
        ] {
            let plans = ScratchPlans::new(&[("plan.lusid", plan)]);
            assert_eq!(
                plans.failed_kind().await,
                RunErrorKind::Plan {
                    file: "plan.lusid".into(),
                    span: spanning((1, column), (1, column + 1)),
                },
                "{plan:?}",
            );
        }
    }

    /// A plan file that cannot be read has no place in it to point at, and
    /// the error still names the file.
    #[tokio::test]
    async fn a_plan_error_with_no_span_names_the_file() {
        let plans = ScratchPlans::new(&[]);
        assert_eq!(
            plans.failed_kind().await,
            RunErrorKind::Plan {
                file: "plan.lusid".into(),
                span: None,
            },
        );
    }

    /// An error in a nested plan names the nested plan's own file, with a
    /// span and without one.
    #[tokio::test]
    async fn a_nested_plan_s_error_names_the_nested_file() {
        let root = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "nested.lusid"
    id: "nested"
"#;
        let nested = r#"name: "nested"
version: "0.1.0"

setup: (params, system) =>
  - module: nope
    id: "nope"
"#;

        let plans = ScratchPlans::new(&[("plan.lusid", root)]);
        assert_eq!(
            plans.failed_kind().await,
            RunErrorKind::Plan {
                file: "nested.lusid".into(),
                span: None,
            },
            "a nested plan file that is not there",
        );

        let plans = ScratchPlans::new(&[("plan.lusid", root), ("nested.lusid", nested)]);
        assert_eq!(
            plans.failed_kind().await,
            RunErrorKind::Plan {
                file: "nested.lusid".into(),
                span: spanning((5, 13), (5, 17)),
            },
            "a nested plan file with a mistake",
        );
    }

    /// An item of a nested plan that declares no `id` names the nested
    /// file, at the item: the object from line 5, column 5, through the end
    /// of its block.
    #[tokio::test]
    async fn a_nested_plan_s_item_with_no_id_names_the_nested_file() {
        let root = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "nested.lusid"
    id: "nested"
"#;
        let nested = r#"name: "nested"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    params:
      state: "present"
      path: "/tmp/x"
"#;

        let plans = ScratchPlans::new(&[("plan.lusid", root), ("nested.lusid", nested)]);
        assert_eq!(
            plans.failed_kind().await,
            RunErrorKind::Plan {
                file: "nested.lusid".into(),
                span: spanning((5, 5), (9, 1)),
            },
        );
    }

    /// A resource item with no `params`: the place is its module string,
    /// `"@resource/directory"` on line 5 at columns 13 to 33.
    #[tokio::test]
    async fn a_resource_item_with_no_params_maps_to_the_place_of_its_module() {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "directory"
"#;
        assert_placed(plan, (5, 13), (5, 34)).await;
    }

    /// An `on_change` operation with no `params`: the place is its module
    /// string, `"@operation/command"` on line 11 at columns 17 to 36.
    #[tokio::test]
    async fn an_on_change_operation_with_no_params_maps_to_the_place_of_its_module() {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "directory"
    params:
      state: "present"
      path: "/tmp/x"
    on_change:
      - module: "@operation/command"
"#;
        assert_placed(plan, (11, 17), (11, 37)).await;
    }

    /// An item whose resource id is unknown and that has no `params` is
    /// reported as the unknown id: the id is matched before the params
    /// are read.
    #[tokio::test]
    async fn an_unknown_resource_id_with_no_params_is_reported_as_the_unknown_id() {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/nope"
    id: "nope"
"#;
        let plans = ScratchPlans::new(&[("plan.lusid", plan)]);
        let error = plans.failed().await;
        assert_eq!(
            error.kind,
            RunErrorKind::Plan {
                file: "plan.lusid".into(),
                span: spanning((5, 13), (5, 29)),
            },
        );
        assert!(
            error
                .message
                .contains("unknown @resource/ module: \"nope\""),
            "{}",
            error.message
        );
    }

    /// A type says which systems it is for, and the declared system
    /// alone is read: `"@resource/apt"` on line 5, at columns 13 to 27.
    #[tokio::test]
    async fn a_plan_that_names_apt_for_a_macos_entry_is_a_mistake_at_the_item_that_names_the_resource_and_the_system()
     {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/apt"
    id: "tools"
    params:
      package: "curl"
"#;
        let plans = ScratchPlans::new(&[("plan.lusid", plan)]);

        let error = plans.failed_on(Os::Macos { version: 15 }).await;

        assert_eq!(
            error.kind,
            RunErrorKind::Plan {
                file: "plan.lusid".into(),
                span: spanning((5, 13), (5, 28)),
            },
        );
        assert!(
            error
                .message
                .contains("`@resource/apt` is not for macos: it is for linux"),
            "{}",
            error.message
        );
    }

    /// A `setup` that returns no list: the place is the value it returned,
    /// `"nope"` on line 4 at columns 28 to 33.
    #[tokio::test]
    async fn a_setup_that_returns_no_list_maps_to_the_place_of_what_it_returned() {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) => "nope"
"#;
        assert_placed(plan, (4, 28), (4, 34)).await;
    }

    /// A params union with no case: the place is the schema, `[]` on line
    /// 4 at columns 9 and 10.
    #[tokio::test]
    async fn an_empty_params_union_maps_to_the_place_of_the_schema() {
        let plan = r#"name: "scratch"
version: "0.1.0"

params: []

setup: (params, system) => []
"#;
        assert_placed(plan, (4, 9), (4, 11)).await;
    }

    /// A call of a nested plan whose `params` the nested plan cannot take:
    /// the place is those `params`, in the file that gives them. A plan
    /// that declares no params is given an object from line 8, column 7,
    /// through the end of its block, and one that declares some is given
    /// `5`, on line 7 at column 13.
    #[tokio::test]
    async fn params_a_nested_plan_cannot_take_map_to_the_place_they_are_given() {
        let nested_without_params = r#"name: "nested"
version: "0.1.0"

setup: (params, system) => []
"#;
        let nested_with_params = r#"name: "nested"
version: "0.1.0"

params:
  path:
    type: "string"

setup: (params, system) => []
"#;
        for (params, nested, span, case) in [
            (
                "\n      path: \"/tmp/x\"\n",
                nested_without_params,
                spanning((8, 7), (9, 1)),
                "values for a plan with no params",
            ),
            (
                " 5\n",
                nested_with_params,
                spanning((7, 13), (7, 14)),
                "values that are no object",
            ),
        ] {
            let root = format!(
                r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "nested.lusid"
    id: "nested"
    params:{params}"#
            );
            let plans = ScratchPlans::new(&[("plan.lusid", &root), ("nested.lusid", nested)]);
            assert_eq!(
                plans.failed_kind().await,
                RunErrorKind::Plan {
                    file: "plan.lusid".into(),
                    span,
                },
                "{case}",
            );
        }
    }

    /// A rimu offset counts bytes. A position counts lines and characters
    /// from 1, a multi-byte character as one. An offset inside a character
    /// is that character's place, and one past the end of its line or of
    /// the source lands just past the last character.
    #[test]
    fn a_position_counts_lines_and_characters_from_one() {
        let position = |line, column| SourcePosition { line, column };
        // "é" is bytes 1 and 2: line 2 starts at byte 4, line 3 at byte 10.
        let source = "aé\nb: c\r\nd";
        assert_eq!(source_position(source, 0), position(1, 1));
        assert_eq!(source_position(source, 1), position(1, 2));
        assert_eq!(
            source_position(source, 2),
            position(1, 2),
            "inside a character"
        );
        assert_eq!(source_position(source, 3), position(1, 3), "the line's end");
        assert_eq!(source_position(source, 4), position(2, 1));
        assert_eq!(source_position(source, 7), position(2, 4));
        assert_eq!(
            source_position(source, 8),
            position(2, 5),
            "the `\\r` is no column"
        );
        assert_eq!(source_position(source, 10), position(3, 1));
        assert_eq!(source_position(source, 99), position(3, 2), "past the end");
        assert_eq!(source_position("", 0), position(1, 1));
    }

    /// An empty span at the source's count of characters is placed where
    /// it sits, and not at the source's end: only the source's byte length
    /// is its end.
    #[test]
    fn an_empty_span_at_the_count_of_characters_is_placed_where_it_sits() {
        // "é" is two bytes: 4 characters, 5 bytes, and "b" at byte 4.
        let source = "aé\nb";
        let placed = |start, end| {
            Some(source_span(
                source,
                &Span::new(SourceId::empty(), start, end),
            ))
        };
        assert_eq!(placed(4, 4), spanning((2, 1), (2, 1)), "at the \"b\"");
        assert_eq!(placed(4, 5), spanning((2, 1), (2, 2)), "over the \"b\"");
        assert_eq!(placed(5, 5), spanning((2, 2), (2, 2)), "the end of input");
    }

    /// A plan file that does not parse is said in rimu's words for it: its
    /// message, then the sentence of each label, with no debug form of
    /// rimu's error and no span. Line 4 holds a second `=>`, where rimu
    /// expects the line's end, which its label writes as a newline.
    #[tokio::test]
    async fn a_parse_error_s_message_holds_rimu_s_sentence_for_it() {
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) => =>
  - 1
"#;
        let plans = ScratchPlans::new(&[("plan.lusid", plan)]);
        let message = plans.failed_message().await;
        assert!(
            message.contains("Compiler: Unexpected token: "),
            "{message}"
        );
        assert!(message.contains(r"found '=>' expected '\n'"), "{message}");
    }

    /// A params schema whose list type names an unknown item type: the
    /// error wraps four others, and each is said by its own message.
    #[tokio::test]
    async fn a_schema_error_says_each_error_it_wraps_by_its_own_message() {
        let plan = r#"name: "scratch"
version: "0.1.0"

params:
  paths:
    type: "list"
    item:
      type: "nope"

setup: (params, system) => []
"#;
        let plans = ScratchPlans::new(&[("plan.lusid", plan)]);
        let message = plans.failed_message().await;
        assert!(
            message.contains(
                "Invalid plan params: Invalid struct entry for key \"paths\": \
                 Invalid field type: Invalid \"item\" type in list: \
                 Unknown parameter type: nope"
            ),
            "{message}"
        );
    }

    /// A nested plan handed a list whose item is not of the type its schema
    /// declares: the error wraps two others, each said by its own message.
    #[tokio::test]
    async fn a_validation_error_says_each_error_it_wraps_by_its_own_message() {
        let root = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "nested.lusid"
    id: "nested"
    params:
      paths: ["/srv", 3]
"#;
        let nested = r#"name: "nested"
version: "0.1.0"

params:
  paths:
    type: "list"
    item:
      type: "target-path"

setup: (params, system) => []
"#;
        let plans = ScratchPlans::new(&[("plan.lusid", root), ("nested.lusid", nested)]);
        let message = plans.failed_message().await;
        assert!(
            message.contains(
                "Invalid parameter \"paths\": Invalid list item at index 1: \
                 Expected target-path or absolute string, got value 3"
            ),
            "{message}"
        );
    }

    /// A nested plan handed parameters that no case of its union takes:
    /// the error says each case's errors.
    #[tokio::test]
    async fn a_union_that_matches_no_case_says_each_case_s_errors() {
        let root = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "nested.lusid"
    id: "nested"
    params:
      package: 3
"#;
        let nested = r#"name: "nested"
version: "0.1.0"

params:
  - packages:
      type: "list"
      item:
        type: "string"
  - package:
      type: "string"

setup: (params, system) => []
"#;
        let plans = ScratchPlans::new(&[("plan.lusid", root), ("nested.lusid", nested)]);
        let message = plans.failed_message().await;
        assert!(
            message.contains(
                "Parameter union did not match any case: \
                 case at index 0: Missing required parameter \"packages\", \
                 Unknown parameter \"package\"; \
                 case at index 1: Invalid parameter \"package\": \
                 Expected string, got value 3"
            ),
            "{message}"
        );
    }

    fn file_resource(path: &str) -> Resource {
        Resource::File(FileResource::Present {
            mode: None,
            owner: Default::default(),
            path: FilePath::new(path),
            sudo: false,
        })
    }

    #[test]
    fn build_atom_epoch_map_records_each_atom_by_its_key_with_its_epoch() {
        let atom = |path: &str| {
            Atom::of(
                file_resource(path),
                "item".parse().expect("the test's path is one"),
            )
        };
        // Two leaves in epoch 0, one in epoch 2, empty epoch 1.
        let epochs: Vec<Vec<(usize, Atom)>> = vec![
            vec![(2, atom("/a")), (3, atom("/b"))],
            vec![],
            vec![(5, atom("/c"))],
        ];

        let map = build_atom_epoch_map(&epochs);

        let key = |path: &str| AtomKey::new("file", path);
        assert_eq!(
            map,
            BTreeMap::from([(key("/a"), 0), (key("/b"), 0), (key("/c"), 2)]),
            "every atom once, under its key",
        );
    }

    #[test]
    fn build_atom_epoch_map_is_empty_for_no_epochs() {
        let epochs: Vec<Vec<(usize, Atom)>> = vec![];
        assert!(build_atom_epoch_map(&epochs).is_empty());
    }

    #[test]
    fn format_aborted_handles_epoch_zero() {
        // Abort at the first epoch: don't claim earlier work happened.
        let msg = format_aborted(0, 3, AbortedAt::Ask, AbortedBy::No, Again::Apply);
        assert!(msg.contains("resource epoch 1 of 3"));
        assert!(msg.contains("no earlier epochs ran"));
        assert!(!msg.contains("epochs 1"));
    }

    #[test]
    fn format_aborted_singularizes_single_prior_epoch() {
        // Abort at epoch 1 (0-indexed) of 3: exactly one prior epoch ran,
        // so the message is singular rather than "epochs 1 through 1".
        let msg = format_aborted(1, 3, AbortedAt::Ask, AbortedBy::No, Again::Apply);
        assert!(msg.contains("resource epoch 2 of 3"));
        assert!(msg.contains("epoch 1 has already been applied"));
        assert!(!msg.contains("through"));
    }

    /// The message of a refusal says which check refused the run and
    /// what the run had done by then, and names each thing off the list.
    #[test]
    fn format_off_the_list_says_which_check_refused_the_run_and_names_each_thing() {
        let key = |key: &str| key.parse::<AtomKey>().expect("a key");
        let off = [
            OffTheList::Change {
                key: key("file:/a"),
                kind: lusid_apply_stdio::ChangeKind::Added,
            },
            OffTheList::Command {
                key: key("command:seed"),
            },
        ];
        let whole = format_off_the_list(HeldBy::Machine, ListCheck::Whole {}, 3, &off);
        assert!(whole.contains("the list does not allow"), "{whole}");
        assert!(whole.contains("or the machine's list"), "{whole}");
        // What holds the run is named: the list the entry narrows, and
        // the entry's kinds on a machine with no list.
        let both = format_off_the_list(HeldBy::Both, ListCheck::Whole {}, 3, &off);
        assert!(
            both.contains("which the `kinds` of its entry in `lusid.toml` narrow"),
            "{both}"
        );
        assert!(both.contains("do not both allow"), "{both}");
        let entry = format_off_the_list(HeldBy::Entry, ListCheck::Whole {}, 3, &off);
        assert!(entry.contains("the machine holds no list at"), "{entry}");
        assert!(
            entry.contains("the entry's `kinds` do not allow"),
            "{entry}"
        );
        assert!(whole.contains("the run holds 2 thing(s)"), "{whole}");
        assert!(whole.contains("\n  - file:/a would be added"), "{whole}");
        assert!(whole.contains("\n  - command:seed is a command"), "{whole}");
        assert!(whole.contains("nothing was removed and no operation was run"));

        let removals = format_off_the_list(HeldBy::Machine, ListCheck::Removals {}, 3, &off);
        assert!(removals.contains("the run's removals, as it read them again, hold 2"));
        assert!(removals.contains("nothing was removed and no operation was run"));

        let epoch = format_off_the_list(
            HeldBy::Machine,
            ListCheck::Epoch { resource_epoch: 2 },
            3,
            &off,
        );
        assert!(epoch.contains("resource epoch 3 of 3, as the run found it, holds 2"));
        assert!(
            epoch.contains("No operation of that epoch was run"),
            "{epoch}"
        );
        assert!(epoch.contains("epochs 1 through 2"), "{epoch}");
    }

    #[test]
    fn format_aborted_lists_prior_epochs() {
        // Abort at epoch 2 (0-indexed) of 4: epochs 1 and 2 (one-based)
        // already ran. Use "through" for prose clarity rather than `..`.
        let msg = format_aborted(2, 4, AbortedAt::Ask, AbortedBy::No, Again::Apply);
        assert!(msg.contains("resource epoch 3 of 4"));
        assert!(msg.contains("epochs 1 through 2"));
    }

    /// The message says where the run stood and what stopped it, for a
    /// stop in the middle of an epoch that the operations before it stay
    /// applied, and that the next apply fires what the run left owed.
    #[test]
    fn format_aborted_says_where_the_run_stood_and_what_stopped_it() {
        assert_eq!(
            format_aborted(0, 2, AbortedAt::Ask, AbortedBy::NotAnAnswer, Again::Apply),
            "aborted at resource epoch 1 of 2, at its ask: a front end wrote a line that is no \
             answer. No operation of that epoch was run; no earlier epochs ran. Re-run to retry \
             from this epoch: the next apply fires what this run left owed."
        );
        assert_eq!(
            format_aborted(
                1,
                2,
                AbortedAt::Operation { index: (3, 1) },
                AbortedBy::Cancel,
                Again::Apply,
            ),
            "aborted at resource epoch 2 of 2, before its operation 3.1: it was canceled. Each \
             operation of that epoch before it ran to its end and stays applied, and none after \
             it was started; epoch 1 has already been applied to the target. Re-run to retry \
             from this epoch: the next apply fires what this run left owed."
        );
        let signalled = format_aborted(1, 2, AbortedAt::Probes, AbortedBy::Signal, Again::Apply);
        assert!(
            signalled.contains("before its probes: a signal told its worker to stop"),
            "{signalled}"
        );
    }

    /// A run told its machine is not booted says that no later run fires
    /// what it left owed, and offers no re-run of the same root. A preview
    /// leaves nothing owed, and says nothing of it.
    #[test]
    fn format_aborted_of_a_build_says_no_later_run_fires_what_it_left_owed_and_of_a_preview_nothing()
     {
        let stopped = |again| {
            format_aborted(
                0,
                2,
                AbortedAt::Operation { index: (1, 0) },
                AbortedBy::Signal,
                again,
            )
        };
        let opening = "aborted at resource epoch 1 of 2, before its operation 1.0: a signal told \
                       its worker to stop. Each operation of that epoch before it ran to its end \
                       and stays applied, and none after it was started; no earlier epochs ran.";
        assert_eq!(
            stopped(Again::Build),
            format!(
                "{opening} No later run fires what this run left owed: a run told its machine is \
                 not booted fires nothing that is owed. Run any handler it left owed in the root by \
                 hand, or build into a fresh root."
            )
        );
        assert_eq!(
            stopped(Again::Preview),
            format!("{opening} Re-run to retry from this epoch.")
        );
        for (previews, offline, again) in [
            (true, false, Again::Preview),
            (true, true, Again::Preview),
            (false, false, Again::Apply),
            (false, true, Again::Build),
        ] {
            assert_eq!(Again::of(previews, offline), again, "{previews} {offline}");
        }
    }

    /// A record is synced to the disk once its final event is written, and
    /// at no line before. A pipe takes a write and refuses a sync, so a run
    /// whose record is a pipe has each line before the final one written
    /// with no error, and fails the sync of the final one, which is written.
    // Rests on the error a pipe refuses a sync with, as Unix gives it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_record_is_synced_to_the_disk_once_its_final_event_is_written_and_at_no_line_before()
    {
        let (mut reader, writer) = std::io::pipe().unwrap();
        let path = PathBuf::from("record.jsonl");
        // A run that has named itself writes nothing more on stdout.
        let mut stream = Stream {
            next_seq: 0,
            record: Some(Record::in_file(path.clone(), writer.into())),
            carry_on: true,
            stdout_over: true,
            hold: None,
        };

        let before = [
            AppUpdate::StreamVersion {
                version: STREAM_VERSION,
            },
            AppUpdate::RunToldToStop { by: ToldBy::Signal },
        ];
        for update in before {
            write_next(&mut stream, update).await.unwrap();
        }
        let ending = AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false });
        let refusal = write_next(&mut stream, ending).await.unwrap_err();

        let refused = Record::a_pipe_refuses_a_sync_with(lusid_system::OsKind::BUILT_FOR);
        assert!(
            matches!(
                &refusal,
                ApplyError::Record(RecordError::Sync { path: named, source })
                    if named == &path && source.raw_os_error() == Some(refused)
            ),
            "{refusal:?}"
        );
        drop(stream);
        let mut written = String::new();
        std::io::Read::read_to_string(&mut reader, &mut written).unwrap();
        let events: Vec<String> = written
            .lines()
            .map(|line| {
                let line: serde_json::Value = serde_json::from_str(line).unwrap();
                event_name(&serde_json::from_value(line["event"].clone()).unwrap())
            })
            .collect();
        assert_eq!(events, ["StreamVersion", "RunToldToStop", "RunEnded"]);
    }
}
