//! `lusid mcp`: a Model Context Protocol server over stdin and stdout, for
//! an agent to read a project through, to apply one approved change set,
//! to rehearse a plan in a machine's dev VM, and to cancel a run.
//!
//! Stdout carries the protocol and nothing else, so nothing here prints:
//! the log goes to stderr, as for every command.
//!
//! A tool is a `#[tool]` method of [`Server`], and is of one of two kinds,
//! which the tools list tells apart by each tool's `_meta` ([`KIND`]). A
//! reading tool changes nothing a plan manages, and its description says so
//! in those words. A writing tool may, and its description says that. Under
//! `--reading` the server has the reading tools alone ([`Server::tools`]). A
//! reading tool bounds its list through [`bound::fit`]. Every tool answers
//! a failure of its own with [`tool_error`], and one that reads the project
//! reads it through [`Server::project`]. Every answer goes to its caller
//! through [`bounded`], which cuts a tool error's text.
//!
//! A reading tool that needs a machine's plan read runs the worker through
//! [`Server::run`], which returns the run's events, and reads how the run
//! ended through [`succeeded`]. A run there is a parse or a preview, and
//! neither asks for an approval or runs an operation. The reader of its
//! events is no front end that answers, so a run that asked would end as
//! one that needs approval, and that reader writes a no to an epoch that
//! asks all the same. So no reading tool can apply one.
//!
//! Four tools write, two that apply and two that cancel a run.
//! `change_set_apply` applies the change set the
//! session's own preview gave, through [`Server::start_apply`], and only
//! after a person said yes to an ask of the server's own ([`apply`]).
//! `plan_rehearse` applies a plan in the machine's dev VM, with nobody
//! asked, and is handed no way in to the machine itself ([`rehearse`]).
//! The run each starts is its worker's: the tool returns the run's name
//! once the run has said it, and the run goes on with nobody watching.
//! `run_cancel` tells a run on a machine to stop, after a person said yes
//! to an ask of the server's own, and `dev_run_cancel` one in a machine's
//! dev VM, with nobody asked ([`cancel`]). Both go through
//! [`Server::tell_to_stop`], which holds each to [`cancel::asks`].
//!
//! A tool that reads what a machine has run starts the worker in its
//! reading mode, through [`Server::read`]: the listing of the machine's
//! runs, or one run's record from a cursor. Such a start is no run. What
//! `runs_list` and `run_events` return of a record is in [`runs`], which
//! holds none of what an operation printed. `operation_output` returns
//! that, for one operation, as the record holds it ([`output`]).

mod apply;
mod ask;
mod bound;
mod cancel;
mod output;
mod rehearse;
mod runs;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;

use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::{
        router::tool::ToolRouter,
        tool::{InputResponses, RequestState, ToolCallContext},
        wrapper::Parameters,
    },
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, ContentBlock,
        ElicitRequest, ElicitRequestParams, ElicitationCapability, ElicitationSchema,
        FormElicitationCapability, InputRequest, InputRequests, InputRequiredResult, MetaObject,
        ProtocolVersion, Tool,
    },
    schemars::JsonSchema,
    service::{QuitReason, RequestContext, ServerInitializeError},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;
use tokio::sync::{Mutex, MutexGuard, mpsc::UnboundedReceiver};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use lusid_apply::Read;
use lusid_apply_stdio::{
    Answer, AppUpdate, AtomAnswer, ChangeSet, FiredHandler, ListedRun, Removal, RemovalCame,
    RemovedChange, RunEnding, RunError, RunErrorKind, RunName, RunNameError, RunStart, Runs,
    StreamReader, Unnamed,
};
use lusid_machine::Remote;
use lusid_plan::{
    Atom, PlanFlatTree, PlanFlatTreeNode, PlanMeta, PlanPath, PlanTree, SelectionName,
    SelectionNameError,
};
use lusid_render::{DiffOptions, Render, render_change};
use lusid_resource::{AtomKey, CatalogEntry, ChangeKind};

pub use self::rehearse::NoDevVm;
use self::rehearse::{Boots, DevVms, NotUp};
use crate::config::{Config, ConfigError};
use crate::leave;
use crate::reach::{Approval, Mode, WayIn};
use crate::tui::{PassedTo, kind_word, owed_handlers, placed};
use crate::{
    AppError, DevVm, Renderer, cancel_of, cancel_told, cmd_run, is_no_record, runs_listing, stage,
    way_in_to,
};

/// Why `lusid mcp` ended, where it was not its client closing stdin.
#[derive(Error, Debug)]
pub enum McpError {
    /// The session never began: stdin held something other than a client's
    /// first request, or the answer to it could not be written. Start
    /// `lusid mcp` from an MCP client.
    #[error("the session did not start: {0}")]
    Start(#[source] Box<ServerInitializeError>),

    /// A task that serves the session panicked or was canceled. The log
    /// on stderr holds what it did last.
    #[error("a task of the session did not run to its end: {0}")]
    Task(#[source] tokio::task::JoinError),

    /// The session ended for a reason other than its client closing stdin,
    /// and nothing in `lusid` ends one.
    #[error("the session ended while its client was still there: {0}")]
    Ended(String),
}

/// Serve the project of `config` on stdin and stdout, until the client
/// closes stdin.
///
/// A client that closes stdin has ended the session, whatever it asked
/// before: a client of the 2026-07-28 revision may send `server/discover`
/// and go, and one that sends nothing has been refused nothing.
///
/// Where `reading` is set the server has the reading tools alone: it lists
/// no writing tool, and answers a call of one as a call of a tool it does
/// not have.
pub async fn serve(
    config: Config,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
    reading: bool,
) -> Result<(), McpError> {
    #[cfg(target_os = "linux")]
    let vms = rehearse::Qemu {
        identity_path: identity_path.clone(),
    };
    // Only a build for Linux holds a dev VM, and the server of any other
    // boots none.
    #[cfg(not(target_os = "linux"))]
    let vms = rehearse::NoVms {
        os: lusid_system::OsKind::BUILT_FOR,
    };
    let server = Server {
        at_start: config,
        secrets_dir,
        identity_path,
        reading,
        one_run: Mutex::new(()),
        previewed: std::sync::Mutex::default(),
        cancels: std::sync::Mutex::default(),
        dev_vms: Boots::of(vms, rehearse::BOOT_WAIT),
    };
    let session = match server.serve(stdio()).await {
        Ok(session) => session,
        Err(ServerInitializeError::ConnectionClosed(waiting_for)) => {
            tracing::info!(waiting_for, "stdin closed before a session began");
            return Ok(());
        }
        Err(error) => return Err(McpError::Start(Box::new(error))),
    };
    tracing::info!("MCP session started");
    let ended = session.waiting().await;
    // An apply this session started may be in flight still, and goes on.
    // The session's end is no failure, so the code stays 0, and stderr
    // names each run that is left, as a `lusid` that leaves a run does.
    leave::give_back_what_was_read();
    for left in leave::left_in_flight("the MCP session ended") {
        let _ = writeln!(std::io::stderr(), "{left}");
    }
    match ended {
        Ok(QuitReason::Closed) => {
            tracing::info!("MCP session ended: stdin closed");
            Ok(())
        }
        Ok(QuitReason::JoinError(error)) | Err(error) => Err(McpError::Task(error)),
        Ok(reason) => Err(McpError::Ended(format!("{reason:?}"))),
    }
}

/// The server's handler: one per session. `V` is the dev VMs its tools
/// reach: lusid's own, and in a test a stand-in.
struct Server<V: DevVms> {
    /// The project as it stood when the server started, kept for its path.
    /// A session outlives edits to `lusid.toml`, so a tool reads
    /// [`Server::project`] and never this.
    at_start: Config,

    /// Where the project's secrets are, and the key that opens them, as
    /// every command that runs a worker is given them.
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,

    /// Whether the server has the reading tools alone, as `--reading` asks:
    /// [`Server::tools`].
    reading: bool,

    /// Held while a worker is started, and to the end of a call that waits
    /// on its worker, so that the session starts one at a time. A client
    /// may call two tools at once, and two starts would write the same
    /// file: the worker in the cache here, before it is renamed into place.
    ///
    /// An apply's run outlives its call, so the lock is let go once that
    /// run has said its name: by then its worker has started and has read
    /// what was staged for it. Its caller can then read the run while it is
    /// in flight, and no call waits out an apply.
    one_run: Mutex<()>,

    /// The change sets this session's previews gave, and the ask that is
    /// open for each: what `change_set_apply` may apply, and nothing else.
    /// Held for the length of a look and never across an await.
    previewed: std::sync::Mutex<apply::Previewed>,

    /// The asks `run_cancel` has open. Held as `previewed` is.
    cancels: std::sync::Mutex<cancel::Cancels>,

    /// The dev VMs the tools reach, and each boot of one the session has
    /// going. Every call that reaches a dev VM takes its VM from here
    /// before it takes `one_run`, so no VM boots inside a start, and a
    /// call that reaches no dev VM waits out no boot.
    dev_vms: Boots<V>,
}

/// The key of a tool's `_meta` that says which of the two kinds the tool
/// is: [`READING`] or [`WRITING`]. Every tool the server lists carries it,
/// which a test reads. It is lusid's own mark, and no hint of the
/// protocol's: `readOnlyHint` is false for a reading tool that stages
/// lusid's own files on a machine it reaches.
const KIND: &str = "lusid/kind";

/// The kind of a tool that changes nothing a plan manages.
const READING: &str = "reading";

/// The kind of a tool that may change what a plan manages.
const WRITING: &str = "writing";

/// The key of a tool's `_meta` by which one client shows its permission
/// prompt on every call of the tool, in the modes that skip one too, and
/// denies the call in a run with nothing to answer the prompt. An
/// application built on that client's SDK is handed the call to approve
/// (<https://code.claude.com/docs/en/mcp>, "Require approval for a specific
/// tool", as it read on 2026-12-06). The value must be the JSON `true`. It
/// is the client's to honor, so the tool that carries it asks for itself as
/// well.
const ASKS_A_PERSON: &str = "anthropic/requiresUserInteraction";

/// The `_meta` of a reading tool.
fn reading() -> MetaObject {
    MetaObject(serde_json::Map::from_iter([(
        KIND.to_owned(),
        json!(READING),
    )]))
}

/// The `_meta` of a writing tool that asks nobody: the kind, and no mark
/// by which a client would ask a person about a call.
fn writing() -> MetaObject {
    MetaObject(serde_json::Map::from_iter([(
        KIND.to_owned(),
        json!(WRITING),
    )]))
}

/// The `_meta` of a writing tool that a person is asked about on every
/// call.
fn writing_and_asks_a_person() -> MetaObject {
    MetaObject(serde_json::Map::from_iter([
        (KIND.to_owned(), json!(WRITING)),
        (ASKS_A_PERSON.to_owned(), json!(true)),
    ]))
}

/// What a tool that reaches a machine takes: the machine, and whether to
/// use its dev VM, as `lusid preview <machine>` and its `--dev` take them.
/// How the machine is reached is read from its entry in `lusid.toml`, as
/// for those commands. An argument this does not name is refused, so a
/// misspelt one is not taken for the machine itself.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct MachineArgs {
    /// The machine's id in `lusid.toml`, as `machines_list` gives it.
    machine: String,

    /// Run in the machine's dev VM, in place of the machine. False where
    /// it is not given.
    #[serde(default)]
    dev: bool,
}

/// What the preview tool takes: the machine and `dev`, as [`MachineArgs`]
/// has them, and the names of the part of the plan to preview.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct PreviewArgs {
    /// The machine's id in `lusid.toml`, as `machines_list` gives it.
    machine: String,

    /// Run in the machine's dev VM, in place of the machine. False where
    /// it is not given.
    #[serde(default)]
    dev: bool,

    /// The names of the part of the plan to preview, as `lusid preview
    /// <machine> --select <name>` takes them: each an atom's key, as
    /// `apt:curl`, or a path, as `web/nginx`. The preview covers the atoms
    /// they name and every atom those require. Empty, or not given, for
    /// the whole plan.
    #[serde(default)]
    select: Vec<String>,
}

/// What the apply tool takes: the machine and `dev`, as [`MachineArgs`]
/// has them, and the change set to apply, by its digest. A change set
/// names no machine, so the call names both.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct ApplyArgs {
    /// The machine's id in `lusid.toml`, as `machines_list` gives it.
    machine: String,

    /// Apply in the machine's dev VM, in place of the machine. False where
    /// it is not given. It must be what the `plan_preview` that gave the
    /// change set was called with.
    #[serde(default)]
    dev: bool,

    /// The change set to apply: the `digest` the newest `plan_preview` of
    /// this session returned for the machine, as `sha256:` and 64 hex
    /// digits.
    change_set: String,
}

/// What each of the two cancel tools takes: the machine and the run. It
/// holds no `dev` and nothing else that picks a way in: which tool the
/// call is of says whether the run is on the machine or in its dev VM, and
/// so whether a person is asked.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct CancelArgs {
    /// The machine's id in `lusid.toml`, as `machines_list` gives it.
    machine: String,

    /// The name of the run to cancel, as the tool that started it and
    /// `runs_list` give it: as `20261206-023643-123-apply`.
    run: String,
}

/// What the rehearsal tool takes: the machine, and the names of the part
/// of the plan to apply. It holds no `dev` and nothing else that picks a
/// way in: the tool's way is the dev VM's alone.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct RehearseArgs {
    /// The machine's id in `lusid.toml`, as `machines_list` gives it. The
    /// plan is applied in its dev VM, and never to the machine.
    machine: String,

    /// The names of the part of the plan to apply, as `lusid apply
    /// <machine> --select <name>` takes them: each an atom's key, as
    /// `apt:curl`, or a path, as `web/nginx`. The run covers the atoms
    /// they name and every atom those require. Empty, or not given, for
    /// the whole plan.
    #[serde(default)]
    select: Vec<String>,
}

/// What the history tool takes: the machine and `dev`, as [`MachineArgs`]
/// has them, and the cursor to list the runs from.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct RunsListArgs {
    /// The machine's id in `lusid.toml`, as `machines_list` gives it.
    machine: String,

    /// Read the records of the machine's dev VM, in place of the
    /// machine's. False where it is not given.
    #[serde(default)]
    dev: bool,

    /// The cursor: a run's name, as `20261206-023643-123-apply`. The list
    /// then holds the runs that began before that run, and not the run.
    /// Not given, or null, for the list from the newest run, and else the
    /// `next` of a result of this tool for the same machine.
    #[serde(default)]
    before: Option<String>,
}

/// What the events tool takes: the machine and `dev`, as [`MachineArgs`]
/// has them, the run, and the cursor to read its events from.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct RunEventsArgs {
    /// The machine's id in `lusid.toml`, as `machines_list` gives it.
    machine: String,

    /// Read the records of the machine's dev VM, in place of the
    /// machine's. False where it is not given.
    #[serde(default)]
    dev: bool,

    /// The run's name, as `runs_list` gives it: as
    /// `20261206-023643-123-apply`.
    run: String,

    /// The cursor: the sequence number of the first event to return. 0
    /// where it is not given, which is the run from its start, and else
    /// the `next` of a result of this tool for the same run.
    #[serde(default)]
    from: u64,
}

/// What the output tool takes: the machine and `dev`, as [`MachineArgs`]
/// has them, the run and its operation, the place to read from, and the
/// text to match chunks by.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct OperationOutputArgs {
    /// The machine's id in `lusid.toml`, as `machines_list` gives it.
    machine: String,

    /// Read the records of the machine's dev VM, in place of the
    /// machine's. False where it is not given.
    #[serde(default)]
    dev: bool,

    /// The run's name, as `runs_list` gives it: as
    /// `20261206-023643-123-apply`.
    run: String,

    /// The operation, as an entry of `run_events` names it: as `0.1`.
    operation: String,

    /// The place to read from: a sequence number of the run's record. The
    /// `seq` of an `OperationOutput` entry of `run_events`, or the `next`
    /// of a result of this tool for the same operation. 0 where it is not
    /// given, which is the record's start.
    #[serde(default)]
    from: u64,

    /// A text: only the chunks of output that hold it are returned, with
    /// the case of an ASCII letter ignored. Not given, or null, for every
    /// chunk.
    #[serde(default)]
    matching: Option<String>,
}

/// What the resource types tool takes: the ids of the types to list. An
/// argument this does not name is refused.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct ResourceTypesArgs {
    /// The ids of the resource types to list, each as a plan item names
    /// it after `@resource/`: as `file`. Empty, or not given, for every
    /// type.
    #[serde(default)]
    types: Vec<String>,
}

/// One node of a plan's tree, as the plan tree tool lists it. Nothing
/// here is the node's place in the tree's arena: a place moves when an
/// item is added or dropped, so it is no name.
#[derive(Debug, Serialize)]
struct TreeNode<'tree> {
    /// How many branches hold the node: 0 for the root. The nodes are
    /// listed from the root down, each branch before what it holds, so
    /// the depths give the tree's shape.
    depth: usize,

    meta: &'tree PlanMeta,

    /// The atom as the stream's tree holds it, with its key and its paths,
    /// and `None` for a branch.
    atom: Option<&'tree Atom>,

    /// The resource epoch the atom runs in, counted from 1, as every
    /// result of the server counts one, and `None` for a branch.
    epoch: Option<usize>,
}

/// One entry of a change set, as the preview tool lists it: what a
/// preview found for one atom, or the handlers of one plan item that would
/// fire.
///
/// A name is whole or it is no name, so no key and no path here is ever
/// cut: an entry they put over the list's bound is left out, as
/// [`bound::fit`] says.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "entry", rename_all = "lowercase")]
enum PreviewEntry {
    /// What the preview found for one atom.
    Atom {
        /// The atom's key, as the plan tree tool gives it.
        key: AtomKey,

        /// The path of each plan item that declares the atom.
        paths: Vec<PlanPath>,

        /// The atom's resource type, as a plan names it after `@resource/`.
        resource_type: String,

        /// Whether an apply would probe the atom after it has made a
        /// change, so that the answer is a prediction
        /// ([`AtomAnswer::follows_a_change`]).
        follows_a_change: bool,

        /// Whether the preview covers the atom only because an atom its
        /// selection names requires it ([`AtomAnswer::pulled_in`]). False
        /// for every atom of a preview of the whole plan.
        pulled_in: bool,

        /// Which of the four answers the change set gives for the atom.
        answer: AnswerWord,

        /// The keys of the atoms an unknown atom waits on
        /// ([`Answer::Unknown`]). Empty for any other answer.
        waits_on: Vec<AtomKey>,

        /// The message of the atom's probe, where it failed. `None` for
        /// any other answer.
        error: Option<String>,

        /// The kind of the change, and `None` unless the atom would change.
        kind: Option<ChangeKind>,

        /// The change, as lusid shows it to a person: a file's write as a
        /// diff of its text. `None` unless the atom would change.
        change: Option<String>,

        /// What an apply would leave of the atom, as lusid says it to a
        /// person: where the preview's machine is not booted, a unit
        /// wanted running, which nothing can start there, and on any
        /// machine the packages an upgrade item leaves where they are.
        /// `None` for an atom with nothing left.
        left_offline: Option<String>,

        /// Each of `change`, `error` and `left_offline` that was cut to
        /// fit [`bound::MAX_TEXT_BYTES`].
        shortened: Vec<Shortened>,
    },

    /// A plan item's `on_change` handlers, which would fire.
    Handler {
        /// The path of the plan item whose `on_change` this is.
        item: PlanPath,

        /// The keys of the atoms it would run for: those whose change
        /// would fire it, or, for a handler left owed whose item has no
        /// atom that would change, the atoms of its item the preview
        /// covers.
        atoms: Vec<AtomKey>,

        /// The item's `on_change` operations, as lusid shows them to a
        /// person, with a newline between one and the next.
        operations: String,

        /// Those of `operations` an apply would start none of, where the
        /// preview's machine is not booted, written as `operations` is.
        /// Empty on a machine that is booted.
        left_offline: String,

        /// The run that left the handler owed ([`FiredHandler::owed`]): an
        /// apply fires it whether or not an atom of its item changes.
        /// `None` for a handler that no run left owed.
        owed: Option<RunName>,

        /// The `operations`, where they were cut to fit
        /// [`bound::MAX_TEXT_BYTES`].
        shortened: Vec<Shortened>,
    },

    /// A thing lusid made that the plan stopped naming, which an apply of
    /// the change set removes before anything else.
    Removed {
        /// The thing's key, which is of no atom of the plan tree.
        key: AtomKey,

        /// The path of each plan item that declared it, as the machine's
        /// managed set recorded them.
        paths: Vec<PlanPath>,

        /// The thing's resource type.
        resource_type: String,

        /// The kind of the change that removes it.
        kind: ChangeKind,

        /// The change, as lusid shows it to a person.
        change: String,

        /// The `change`, where it was cut to fit [`bound::MAX_TEXT_BYTES`].
        shortened: Vec<Shortened>,
    },
}

/// Which of its four answers a change set gives for an atom, by the name
/// the stream gives the answer ([`Answer`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
enum AnswerWord {
    NoChange,
    Change,
    Unknown,
    Failed,
}

/// What an entry says of a text of its own that was cut.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct Shortened {
    /// The key of the text in the entry.
    field: &'static str,

    /// The whole text's length.
    bytes: usize,
}

/// The most bytes of JSON a tool gives of each list of the keys a run's
/// set holds that the plan stopped naming. Six such lists and the words
/// beside them are then under [`bound::MAX_ITEM_BYTES`], so the event is
/// an entry of `run_events` whatever its set holds.
const UNNAMED_LIST_BYTES: usize = bound::MAX_TEXT_BYTES / 4;
const _: () = assert!(6 * UNNAMED_LIST_BYTES < bound::MAX_ITEM_BYTES);

/// What a tool gives of the keys a run's managed set holds that the plan
/// stopped naming ([`Unnamed`]): each list from its first key, cut at a
/// whole key to [`UNNAMED_LIST_BYTES`], with the cut where there was one.
#[derive(Debug, PartialEq, Serialize)]
struct UnnamedShown {
    /// Whether the machine holds no set of the run's name: nothing is
    /// known of what the plan stopped naming, and every list is empty.
    no_set: bool,

    /// The things lusid found or changed, which an apply forgets and
    /// leaves on the machine: each by its `key`, with the `paths` that
    /// declared it.
    forgotten: Vec<serde_json::Value>,

    /// What was cut from `forgotten`.
    forgotten_cut: Option<bound::Cut>,

    /// The things lusid made, which stay in the set and wait on their
    /// type's undo.
    waiting: Vec<serde_json::Value>,

    /// What was cut from `waiting`.
    waiting_cut: Option<bound::Cut>,

    /// The things lusid made of a type lusid never removes, as a user:
    /// each stays on the machine as it is, and an apply drops it from
    /// the set, so lusid tracks it no longer.
    left: Vec<serde_json::Value>,

    /// What was cut from `left`.
    left_cut: Option<bound::Cut>,

    /// The things the plan names to forget, in a plan file's `forget`,
    /// whatever lusid did first to each: each stays on the machine as
    /// it is, and an apply drops it from the set, so lusid tracks it no
    /// longer.
    named_to_forget: Vec<serde_json::Value>,

    /// What was cut from `named_to_forget`.
    named_to_forget_cut: Option<bound::Cut>,

    /// The things another set of the machine still holds, which an apply
    /// drops from the run's set and never removes: each by its `key`,
    /// with the `paths` that declared it and the `sets` that hold it.
    held_by_others: Vec<serde_json::Value>,

    /// What was cut from `held_by_others`.
    held_by_others_cut: Option<bound::Cut>,

    /// The things lusid made that an apply removes, behind its ask or as
    /// its change set holds them, in the order it removes them. A preview
    /// lists what the set gives, before it probes any.
    removing: Vec<serde_json::Value>,

    /// What was cut from `removing`.
    removing_cut: Option<bound::Cut>,
}

impl UnnamedShown {
    fn of(unnamed: &Unnamed) -> Self {
        fn fit<T: Serialize>(keys: &[T]) -> (Vec<serde_json::Value>, Option<bound::Cut>) {
            bound::fit(keys, UNNAMED_LIST_BYTES)
                .expect("a key, a path and a set's name are each written as a JSON string")
        }
        let (forgotten, forgotten_cut) = fit(&unnamed.forgotten);
        let (waiting, waiting_cut) = fit(&unnamed.waiting);
        let (left, left_cut) = fit(&unnamed.left);
        let (named_to_forget, named_to_forget_cut) = fit(&unnamed.named_to_forget);
        let (held_by_others, held_by_others_cut) = fit(&unnamed.held_by_others);
        let (removing, removing_cut) = fit(&unnamed.removing);
        Self {
            no_set: unnamed.no_set,
            forgotten,
            forgotten_cut,
            waiting,
            waiting_cut,
            left,
            left_cut,
            named_to_forget,
            named_to_forget_cut,
            held_by_others,
            held_by_others_cut,
            removing,
            removing_cut,
        }
    }
}

/// How much a change set holds, whatever a list of its entries was cut to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct Counts {
    /// How many atoms the change set answers for: every atom of the plan,
    /// or of the part of it a selection covers.
    atoms: usize,

    /// How many of them would change.
    would_change: usize,

    /// How many of them the preview could not know of.
    unknown: usize,

    /// How many of them have a probe that failed.
    failed: usize,

    /// How many plan items would run their `on_change` handlers.
    handlers: usize,

    /// How many things lusid made an apply would remove.
    removals: usize,
}

impl<V: DevVms> Server<V> {
    /// The project as `lusid.toml` stands now.
    async fn project(&self) -> Result<Config, ConfigError> {
        self.at_start.reload().await
    }

    /// What the session's previews gave, to look at or to change. Nothing
    /// that holds it can panic half way through a change, so a lock a
    /// panic left is taken as it stands.
    fn previewed(&self) -> std::sync::MutexGuard<'_, apply::Previewed> {
        self.previewed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How a worker in `mode` gets into the machine `machine_id` names by
    /// `way`, as a call takes it before it starts that worker: for the
    /// dev VM's way the VM itself, up, and any other way as it is.
    ///
    /// The call waits on the session's boot of the VM, for the session's
    /// wait ([`Boots::up`]), and holds no lock of the server's meanwhile.
    /// A VM that is not up by then is [`NoDevVm::NotUp`], and nothing was
    /// started. What a staged run refuses is refused before any boot, as
    /// `run_dev` refuses it.
    async fn way_into(
        &self,
        way: WayIn,
        config: &Config,
        machine_id: &str,
        mode: &Mode,
    ) -> Result<In<V::Session>, AppError> {
        if way != WayIn::Dev {
            return Ok(In::Way(way));
        }
        let entry = config.get_machine(machine_id)?;
        stage::refused_before_the_reach(config.root(), &entry, &self.secrets_dir, mode).await?;
        Ok(In::Vm(Box::new(self.dev_vms.up(config, machine_id).await?)))
    }

    /// Run a worker in `mode` for the machine `machine_id` names by `way`,
    /// to the worker's end: the road of every call that waits on its
    /// worker. A dev VM is waited on first ([`Server::way_into`]), and
    /// [`Server::one_run`] is held from then to the worker's end.
    async fn worker<Out>(
        &self,
        way: WayIn,
        config: Config,
        machine_id: String,
        identity_path: Option<PathBuf>,
        mode: Mode,
        renderer: Renderer<'_, Out>,
    ) -> Result<(), AppError>
    where
        Out: PassedTo + Send,
    {
        let into = self.way_into(way, &config, &machine_id, &mode).await?;
        let _one_run = self.one_run.lock().await;
        let secrets_dir = self.secrets_dir.clone();
        let run = into.run(
            config,
            machine_id,
            secrets_dir,
            identity_path,
            mode,
            renderer,
        );
        run.await
    }

    /// Run the worker for the machine `machine_id` names, or for its dev
    /// VM where `dev` is set, as far as a parse of the plan and no more.
    /// The way in is the one its entry gives ([`way_in_to`]). Returns the
    /// events the worker wrote, which hold the final event of a run that
    /// failed too, and how the run ended.
    ///
    /// A parse asks nothing, of nobody, and is told neither `--yes` nor
    /// `--answers`. The reader of its events writes a no to an epoch that
    /// asks all the same ([`Renderer::Events`]). Nothing here can say yes.
    async fn run(
        &self,
        config: Config,
        machine_id: String,
        dev: bool,
    ) -> (Vec<AppUpdate>, Result<(), AppError>) {
        let mut events = Vec::new();
        let renderer = Renderer::<tokio::io::Sink>::Events(&mut events);
        let identity_path = self.identity_path.clone();
        let result = match way_in_to(&config, &machine_id, dev) {
            Ok(way) => {
                let mode = Mode::Parse;
                let worker = self.worker(way, config, machine_id, identity_path, mode, renderer);
                worker.await
            }
            Err(error) => Err(error.into()),
        };
        log_the_end(&events, &result);
        (events, result)
    }

    /// Run the worker's preview for the machine `machine_id` names, or for
    /// its dev VM where `dev` is set: it probes every atom of every epoch
    /// the part `selection` names holds, runs no operation, and ends by
    /// sending the change set. No name is the whole plan. The way in is
    /// the one its entry gives ([`way_in_to`]).
    ///
    /// A preview asks about no change, and is told no `--answers`: the
    /// reader of its events is no front end that answers, and writes a no
    /// to an epoch that asks all the same ([`Renderer::Passed`]).
    ///
    /// It asks one thing, the password `sudo` wants, and waits at that ask
    /// for a person to attach at a terminal, which no tool is. The call
    /// does not wait with it: [`Ran::AtThePasswordSAsk`] is returned as
    /// the ask is read, and the run is left to wait and to end by itself.
    /// So a preview is read by a task of the session, as an apply's run
    /// is ([`Server::start_apply`]), which reads it to its end so that the
    /// worker never waits on a pipe nobody reads. [`Server::one_run`] is
    /// held until this returns, and no longer: a run that waits holds no
    /// later call.
    async fn preview_run(
        &self,
        config: Config,
        machine_id: String,
        dev: bool,
        selection: Vec<SelectionName>,
    ) -> Ran {
        let ended = |events: Vec<AppUpdate>, result: Result<(), AppError>| {
            log_the_end(&events, &result);
            Ran::ToItsEnd(events, result)
        };
        // The reader of a tool's run answers no ask.
        let mode = Mode::Preview {
            selection,
            answers: false,
        };
        let into = match way_in_to(&config, &machine_id, dev) {
            Ok(way) => self.way_into(way, &config, &machine_id, &mode).await,
            Err(error) => Err(error.into()),
        };
        let into = match into {
            Ok(into) => into,
            Err(error) => return ended(Vec::new(), Err(error)),
        };
        let _one_run = self.one_run.lock().await;
        let secrets_dir = self.secrets_dir.clone();
        let identity_path = self.identity_path.clone();
        let (pass, mut passed) = tokio::sync::mpsc::unbounded_channel();
        let watching = tokio::spawn(async move {
            let renderer = Renderer::<tokio::io::Sink>::Passed(pass);
            let run = into.run(
                config,
                machine_id,
                secrets_dir,
                identity_path,
                mode,
                renderer,
            );
            run.await
        });
        let mut events = Vec::new();
        let mut named = None;
        while let Some(event) = passed.recv().await {
            match (&event, &named) {
                (AppUpdate::RunStarted(start), _) => named = Some(start.run.clone()),
                (AppUpdate::SudoAsks { .. }, Some(run)) => {
                    tracing::info!(
                        %run,
                        "a tool's preview asks for the sudo password: the call returns, and the run waits for a person by itself"
                    );
                    return Ran::AtThePasswordSAsk(run.clone());
                }
                // A run names itself before it asks: an ask ahead of the
                // name would be waited out here, with the turn held.
                (AppUpdate::SudoAsks { .. }, None) => {
                    debug_assert!(
                        false,
                        "a run asked for the password before it said its name"
                    );
                }
                _ => {}
            }
            events.push(event);
        }
        // The stream is over, so the task that read it is ending. A task
        // that panicked is a panic of this call's, as it was when the
        // call read its run itself.
        let result = match watching.await {
            Ok(result) => result,
            Err(error) => std::panic::resume_unwind(error.into_panic()),
        };
        ended(events, result)
    }

    /// Start the worker of the machine `machine_id` names, or of its dev
    /// VM where `dev` is set, in its reading mode, and hand what it writes
    /// to `renderer`: the listing of the machine's runs, or the lines of
    /// one run's record. The way in is the one its entry gives
    /// ([`way_in_to`]).
    ///
    /// Such a start runs no plan and is no run: it is handed no identity,
    /// since it decrypts no secret, and a way stages the worker for it and
    /// nothing else. It holds [`Server::one_run`] all the same, so that the
    /// session starts one worker at a time.
    async fn read<Out>(
        &self,
        config: Config,
        machine_id: String,
        dev: bool,
        read: Read,
        renderer: Renderer<'_, Out>,
    ) -> Result<(), AppError>
    where
        Out: PassedTo + Send,
    {
        let way = way_in_to(&config, &machine_id, dev)?;
        let mode = Mode::Runs(read);
        self.worker(way, config, machine_id, None, mode, renderer)
            .await
    }

    /// The turn to start its run of a call of a tool that starts an apply:
    /// the hold of [`Server::one_run`], once no other call's worker has it. `None`
    /// where `canceled`, the call's token, is canceled first: the call's
    /// client canceled it, and it starts no run. The token is read before
    /// the lock, so a call that was canceled as its turn came starts none.
    ///
    /// `rmcp` cancels the token of a request its client canceled and goes
    /// on with the tool's future, whose answer it then drops (`rmcp`
    /// 3.12.1, `src/service.rs`, the serve loop's arms for a peer's
    /// notification that cancels a request and, under `Event::ToSink`, for
    /// a response on its way out). So a run such a call started would
    /// have a name nobody hears.
    async fn turn(&self, canceled: &CancellationToken) -> Option<MutexGuard<'_, ()>> {
        let turn = async {
            if let Ok(turn) = self.one_run.try_lock() {
                return turn;
            }
            tracing::info!("a call waits its turn to start a run");
            self.one_run.lock().await
        };
        tokio::select! {
            biased;
            () = canceled.cancelled() => {
                tracing::info!("a call was canceled as it waited its turn, and starts no run");
                None
            }
            turn = turn => Some(turn),
        }
    }

    /// Start an apply held to `change_set` on the machine `machine_id`
    /// names, by `way`, and return what the run said it is, once it has
    /// said so. The one road by which the server applies by a way in, and
    /// so to a machine itself: its caller has a person's yes to this
    /// change set for this machine. A rehearsal has a road of its own, into
    /// a dev VM alone ([`Server::start_rehearsal`]).
    ///
    /// The run is its worker's own, and outlives the call that started it.
    /// A task of the session reads the run's stream to its end meanwhile,
    /// so that the worker never waits on a pipe nobody reads, and gives
    /// back what the way took. A server that ends first leaves the run to
    /// go on, as a `lusid` that leaves a run does.
    ///
    /// Nobody answers the run: its reader is no front end that answers, so
    /// an unknown that turns out to change ends it as one that needs
    /// approval, and nothing the change set does not hold is applied.
    ///
    /// A dev VM is waited on first ([`Server::way_into`]), and one that is
    /// not up starts no run. [`Server::one_run`] is held from then until
    /// the run has said its name, and no longer. A run that ended with no
    /// word of what it was started none either: its machine was not
    /// reached, or its record could not be begun, as beside an apply in
    /// flight.
    ///
    /// A call whose client canceled it before its turn to start came
    /// starts no run ([`Server::turn`]): it stops waiting, on its VM and on its
    /// turn, and a VM it was handed is kept for the next call. Its wait
    /// for its turn has no bound of time otherwise: a clock does not spend
    /// a person's yes. A cancel that comes once the start is under way
    /// changes nothing.
    async fn start_apply(
        &self,
        way: WayIn,
        config: Config,
        machine_id: String,
        change_set: ChangeSet,
        canceled: &CancellationToken,
    ) -> Result<RunStart, NoRun> {
        let approval = Approval::ChangeSet {
            change_set,
            answers: false,
            name: PREVIEWED_CHANGE_SET.to_owned(),
        };
        let mode = Mode::Apply { approval };
        let into = tokio::select! {
            // A cancel is read first, so that a VM that came up as the
            // call was canceled is left to the next call.
            biased;
            () = canceled.cancelled() => return Err(NoRun::Canceled),
            into = self.way_into(way, &config, &machine_id, &mode) => into,
        };
        let into = into.map_err(|error| NoRun::NoWay(Box::new(error)))?;
        let Some(_one_start) = self.turn(canceled).await else {
            if let In::Vm(vm) = into {
                self.dev_vms.keep(&machine_id, *vm);
            }
            return Err(NoRun::Canceled);
        };
        let secrets_dir = self.secrets_dir.clone();
        let identity_path = self.identity_path.clone();
        let (pass, passed) = tokio::sync::mpsc::unbounded_channel();
        let watching = tokio::spawn(async move {
            let renderer = Renderer::<tokio::io::Sink>::Passed(pass);
            let id = machine_id.clone();
            let run = into.run(config, id, secrets_dir, identity_path, mode, renderer);
            let ended = run.await;
            let worker = worker_end(ended.as_ref().err());
            tracing::info!(machine = machine_id, %worker, "the server stopped watching an apply");
            ended
        });
        Ok(said_its_name(passed, watching).await?)
    }
}

impl<V: DevVms> Server<V> {
    /// What a call of the rehearsal tool is answered with, where
    /// `canceled` is the call's token: the tool's method but for the
    /// request's context, which only the protocol's library makes, so a
    /// test calls this with a token of its own.
    async fn rehearsed(&self, call: RehearseArgs, canceled: &CancellationToken) -> CallToolResult {
        let RehearseArgs { machine, select } = call;
        match self.rehearse(&machine, select, canceled).await {
            Ok(rehearsed) => CallToolResult::structured(rehearsed),
            Err(error) => {
                let error = format!("{error}. No run was started.");
                tool_error("plan_rehearse", error)
            }
        }
    }
}

/// What became of a preview a tool started and waits on
/// ([`Server::preview_run`]).
enum Ran {
    /// It ran to its end: the events it wrote, and how its worker ended.
    ToItsEnd(Vec<AppUpdate>, Result<(), AppError>),

    /// It asked for the password `sudo` wants, and stands at that ask,
    /// under this name. It goes on waiting once the call has returned,
    /// for a person to attach at a terminal, and ends by itself.
    AtThePasswordSAsk(RunName),
}

/// Log what every tool reads the ending of its run from, as it was read:
/// the last of `events`, and how the worker ended, `result`.
fn log_the_end(events: &[AppUpdate], result: &Result<(), AppError>) {
    let worker = worker_end(result.as_ref().err());
    match events.last() {
        Some(AppUpdate::RunEnded(ending)) => tracing::info!(
            ending = ending_word(ending),
            event = ?ending,
            %worker,
            "a tool's run ended"
        ),
        // No run began in a dev VM the call was not given.
        _ if matches!(result, Err(AppError::NoDevVm(_))) => {}
        _ => tracing::warn!(%worker, "a tool's run ended with no final event"),
    }
}

/// The machine `machine` as `lusid runs` is handed it: its id, with
/// ` --dev` after it for its dev VM.
fn machine_as_runs_takes_it(machine: &str, dev: bool) -> String {
    if dev {
        format!("{machine} --dev")
    } else {
        machine.to_owned()
    }
}

/// The tool error of a call whose run stands at the password's ask: what
/// the run waits for, who gives it and how, and what becomes of the run.
/// No tool carries a password, so the call says who does.
fn waits_for_the_password(tool: &str, machine: &str, dev: bool, run: &RunName) -> CallToolResult {
    let attach = crate::tui::attach_command(&machine_as_runs_takes_it(machine, dev), run);
    let within = lusid_apply_stdio::ask_limit_words();
    tool_error(
        tool,
        format!(
            "the run {run} waits for the sudo password: sudo asks its user for one, and no tool \
             of this server carries a password. A person gives it at a terminal, with \
             `{attach}`, within {within} of the ask or of the last word of a terminal that \
             showed it. Past that the run ends as `needs-approval`, with nothing probed. This \
             call does not wait for it, returns no result of the run and keeps no change set of \
             it: `run_events` reads the run, and says under `waits` while it stands at the ask."
        ),
    )
}

/// How a worker a call starts gets into its machine: what
/// [`Server::way_into`] gives, and nothing else makes one. So a worker for
/// a dev VM is handed its VM, up, and none boots a VM inside its start.
enum In<S> {
    /// In the machine's dev VM, which is up. Boxed, so that a VM's
    /// fields do not size every way.
    Vm(Box<DevVm<S>>),

    /// By a way in that is not the dev VM's.
    Way(WayIn),
}

impl<S: crate::reach::Session> In<S> {
    /// Run a worker in `mode` for the machine `machine_id` names this way,
    /// to the worker's end.
    async fn run<Out>(
        self,
        config: Config,
        machine_id: String,
        secrets_dir: PathBuf,
        identity_path: Option<PathBuf>,
        mode: Mode,
        renderer: Renderer<'_, Out>,
    ) -> Result<(), AppError>
    where
        Out: PassedTo + Send,
    {
        match self {
            Self::Vm(vm) => {
                let run = rehearse::run_in(
                    *vm,
                    config,
                    machine_id,
                    secrets_dir,
                    identity_path,
                    mode,
                    renderer,
                );
                run.await
            }
            Self::Way(way) => {
                debug_assert_ne!(way, WayIn::Dev, "a dev VM is handed over up");
                let run = cmd_run(
                    way,
                    config,
                    machine_id,
                    secrets_dir,
                    identity_path,
                    mode,
                    renderer,
                );
                run.await
            }
        }
    }
}

/// How the dev VM stands, where `error` is that of a call that was not
/// given its VM since the VM is not up yet.
fn not_up(error: &AppError) -> Option<NotUp> {
    match error {
        AppError::NoDevVm(NoDevVm::NotUp { vm, .. }) => Some(*vm),
        _ => None,
    }
}

/// What a reading tool returns where its dev VM is not up within the
/// call's wait: how the VM stands as `vm`, and null under each of `keys`,
/// which are what the tool returns of a VM that is up. A result, and no
/// tool error: nothing failed, and the caller calls again.
fn not_up_result(vm: NotUp, keys: &[&str]) -> CallToolResult {
    let nulls = keys
        .iter()
        .map(|key| ((*key).to_owned(), serde_json::Value::Null));
    let mut result = serde_json::Map::from_iter(nulls);
    result.insert("vm".to_owned(), json!(vm));
    CallToolResult::structured(result.into())
}

/// Whether `result` holds each of `keys`, and no other key.
fn holds_each(result: &serde_json::Value, keys: &[&str]) -> bool {
    let held = result.as_object();
    held.is_some_and(|held| {
        held.len() == keys.len() && keys.iter().all(|key| held.contains_key(*key))
    })
}

/// `result` as a tool returns it for a call with `dev`: with `vm` as `up`
/// where the call reached the machine's dev VM, and as it is for a call
/// that reached none.
fn with_vm(mut result: serde_json::Value, dev: bool) -> serde_json::Value {
    if dev {
        result["vm"] = json!("up");
    }
    result
}

/// What an apply said it is, once it has said so, from the events that
/// `watching`, the task that reads the run's stream to its end, passes on
/// as `passed`. The task goes on reading once this has returned. `Err` is
/// a run that ended with no word of what it was.
async fn said_its_name(
    mut passed: UnboundedReceiver<AppUpdate>,
    watching: JoinHandle<Result<(), AppError>>,
) -> Result<RunStart, NotStarted> {
    let mut events = Vec::new();
    while let Some(event) = passed.recv().await {
        if let AppUpdate::RunStarted(start) = event {
            tracing::info!(run = %start.run, "a tool's apply started, and goes on by itself");
            return Ok(start);
        }
        events.push(event);
    }
    // The stream is over, so the task that read it is ending.
    let ended = watching.await.map_err(NotStarted::Task)?;
    match succeeded(&events, ended) {
        Err(ending) => Err(NotStarted::Ended(ending)),
        Ok(()) => Err(NotStarted::Unnamed),
    }
}

/// Why a call of the apply tool starts no run. Its message is a tool
/// error's text, or the protocol error's where [`CannotAsk::refusal`]
/// says so. Every road out of the tool but a started run, and the ask
/// itself, ends in one.
#[derive(Error, Debug)]
enum NoRun {
    /// `lusid.toml` does not load, or gives no way in to the machine the
    /// call names.
    #[error("the project gives no way in to the machine: {0}")]
    NoWayIn(#[from] ConfigError),

    /// The machine's way in is SSH, and its entry holds no `remote` to say
    /// where. No entry reads so: the way in is SSH because of a `remote`.
    #[error("machine {0:?} is reached over SSH, and its entry holds no `remote`")]
    NoRemote(String),

    /// Nobody can be asked through the call's client.
    #[error("nobody can be asked through this client: {0}")]
    CannotAsk(#[from] CannotAsk),

    /// The system gave no random bytes for the ask's state.
    #[error("no ask could be made, for want of a state for it: {0}")]
    NoState(#[from] getrandom::Error),

    /// The ask's form was refused as it was built.
    #[error("no ask could be made: {0}")]
    NoForm(&'static str),

    /// The ask's list of what would change did not encode.
    #[error("no ask could be made, since what would change does not encode: {0}")]
    NoList(#[from] serde_json::Error),

    /// The call names no change set the server keeps, or holds no yes to
    /// an ask that is open for it.
    #[error("the call was refused: {0}")]
    Refused(#[from] apply::Refused),

    /// The apply would run in the machine's dev VM, which is not ready
    /// for one, so nobody was asked: the VM is not up yet, its boot failed,
    /// or a staged run is refused before any boot.
    #[error("nobody was asked: {0}")]
    NotAsked(#[source] Box<AppError>),

    /// A person said yes, and the dev VM the apply would run in was not
    /// up by then, or the run is refused before any boot.
    #[error("the apply was approved, and nothing was started for it: {0}")]
    NoWay(#[source] Box<AppError>),

    /// A person said yes, and the run ended before it said what it is.
    #[error("the apply was approved and did not start: {0}")]
    NotStarted(#[from] NotStarted),

    /// A person said yes, and the client canceled the call that brought
    /// it as it waited, on its VM or on its turn. `rmcp` sends no answer
    /// to such a call, so the message is the log's.
    #[error("the apply was approved, and {}", rehearse::CANCELED)]
    Canceled,
}

impl NoRun {
    /// What a call of the apply tool that starts no run is answered with:
    /// a tool error that ends by saying so, or the protocol's error where
    /// [`CannotAsk::refusal`] says so.
    fn answer(self) -> Result<CallToolResponse, ErrorData> {
        let message = format!("{self}. No run was started.");
        match self {
            Self::CannotAsk(why) => why.refusal("change_set_apply", message).map(Into::into),
            _ => Ok(tool_error("change_set_apply", message).into()),
        }
    }
}

/// Why nothing says where a tool that asks would reach its machine. Each
/// tool that asks has a variant of its own for each, with the message.
#[derive(Debug)]
enum Unreached {
    /// `lusid.toml` does not load, or gives no way in to the machine the
    /// call names.
    NoWayIn(ConfigError),

    /// The machine's way in is SSH, and its entry holds no `remote` to say
    /// where.
    NoRemote(String),
}

impl From<ConfigError> for Unreached {
    fn from(error: ConfigError) -> Self {
        Self::NoWayIn(error)
    }
}

impl From<Unreached> for NoRun {
    fn from(unreached: Unreached) -> Self {
        match unreached {
            Unreached::NoWayIn(error) => Self::NoWayIn(error),
            Unreached::NoRemote(machine) => Self::NoRemote(machine),
        }
    }
}

impl From<Unreached> for NoCancel {
    fn from(unreached: Unreached) -> Self {
        match unreached {
            Unreached::NoWayIn(error) => Self::NoWayIn(error),
            Unreached::NoRemote(machine) => Self::NoRemote(machine),
        }
    }
}

impl<V: DevVms> Server<V> {
    /// The project as it stands, the way in to `machine`, or to its dev VM
    /// where `dev` is set, and where that is, as an ask says it
    /// ([`reached`]). The machine is looked up before anything is asked
    /// or answered.
    async fn where_it_would_run(
        &self,
        machine: &str,
        dev: bool,
    ) -> Result<(Config, WayIn, String), Unreached> {
        let config = self.project().await?;
        let way = way_in_to(&config, machine, dev)?;
        let remote = config.get_machine(machine)?.machine.remote;
        let reached =
            reached(way, remote.as_ref()).ok_or_else(|| Unreached::NoRemote(machine.to_owned()))?;
        Ok((config, way, reached))
    }

    /// The first half of a call of the apply tool: open an ask about the
    /// change set the call names, and return it for the client to show a
    /// person. Nothing starts here. An apply in a dev VM waits on its VM
    /// first, as the second half does again.
    ///
    /// `revision` and `capabilities` are the call's client's, as its
    /// request's context gives them.
    async fn ask(
        &self,
        call: &ApplyArgs,
        revision: Option<&ProtocolVersion>,
        capabilities: Option<&ClientCapabilities>,
    ) -> Result<InputRequiredResult, NoRun> {
        let ApplyArgs {
            machine,
            dev,
            change_set: digest,
        } = call;
        let (config, way, reached) = self.where_it_would_run(machine, *dev).await?;
        can_be_asked(revision, capabilities)?;
        // A digest the server does not keep is refused before any wait.
        self.previewed().named(machine, *dev, digest).map(drop)?;
        // Nobody is asked about an apply in a dev VM that is not up. The
        // VM is kept for the call that brings the answer. Every mode that
        // stages a plan reads it alike, so no mode that applies is made
        // outside `start_apply`.
        let into = self.way_into(way, &config, machine, &Mode::Parse).await;
        if let In::Vm(vm) = into.map_err(|error| NoRun::NotAsked(Box::new(error)))? {
            self.dev_vms.keep(machine, *vm);
        }
        let state = ask_state()?;
        let message = {
            let mut previewed = self.previewed();
            let asked = previewed.open(machine, *dev, digest, state.clone(), reached.clone());
            apply::asking(machine, *dev, &reached, asked?)?
        };
        let requests = ask_requests(message, &APPLY_BOX).map_err(NoRun::NoForm)?;
        Ok(InputRequiredResult::new(Some(requests), Some(state)))
    }

    /// The second half: a call that came back with `state` and, in
    /// `responses`, an answer. The ask is closed before the project or the
    /// answer is read, so that a state is good for one answer, a no and a
    /// call that fails among them. Only a yes to the ask this server made
    /// for this machine, where it is still reached as the ask said, and
    /// this change set goes on to [`Server::start_apply`], with
    /// `canceled`, the call's token: a call its client canceled before its
    /// turn to start came starts no run, and its yes is spent.
    async fn answered(
        &self,
        call: &ApplyArgs,
        state: &str,
        responses: Option<&rmcp::model::InputResponses>,
        canceled: &CancellationToken,
    ) -> Result<CallToolResult, NoRun> {
        let ApplyArgs {
            machine,
            dev,
            change_set: digest,
        } = call;
        // First of all, before anything that may fail: an answer closes
        // its ask whatever becomes of the call.
        let closed = self.previewed().close(machine, *dev, digest, state);
        let (config, way, reached) = self.where_it_would_run(machine, *dev).await?;
        let change_set = closed?.still_reached(&reached)?;
        apply::said_yes(responses, apply::APPLY).map_err(apply::Refused::NotApproved)?;
        let started = self.start_apply(way, config, machine.clone(), change_set, canceled);
        let start = started.await?;
        Ok(CallToolResult::structured(json!({
            "run": start.run,
            "machine": machine,
            "dev": dev,
            "change_set": digest,
        })))
    }
}

/// Why a call of a cancel tool tells no run to stop, or tells one and
/// cannot say how it stands. Its message is a tool error's text, or the
/// protocol error's where [`CannotAsk::refusal`] says so.
#[derive(Error, Debug)]
enum NoCancel {
    /// The call's `run` is no run's name.
    #[error("the call names no run: {0}")]
    NoRunName(#[from] RunNameError),

    /// `lusid.toml` does not load, or gives no way in to the machine.
    #[error("the project gives no way in to the machine: {0}")]
    NoWayIn(#[from] ConfigError),

    /// The machine's way in is SSH, and its entry holds no `remote`.
    #[error("machine {0:?} is reached over SSH, and its entry holds no `remote`")]
    NoRemote(String),

    /// Nobody can be asked through the call's client.
    #[error("nobody can be asked through this client: {0}")]
    CannotAsk(#[from] CannotAsk),

    /// The system gave no random bytes for the ask's state.
    #[error("no ask could be made, for want of a state for it: {0}")]
    NoState(#[from] getrandom::Error),

    /// The ask's form was refused as it was built.
    #[error("no ask could be made: {0}")]
    NoForm(&'static str),

    /// The call holds no yes to an ask that is open for the run.
    #[error("the call was refused: {0}")]
    Refused(#[from] cancel::Refused),

    /// The cancel would reach a machine itself, and no person said yes to
    /// it. No road of the server's comes here: each that asks nobody takes
    /// the way of a dev VM.
    #[error("a cancel that reaches a machine itself asks a person, and none was asked")]
    NobodyAsked,

    /// The cancel was not written: the machine was not reached, or keeps
    /// no record of the run.
    #[error("the run was not told to stop: {0}")]
    NotTold(#[source] Box<AppError>),

    /// The cancel was written, and the read of how the run stands failed.
    #[error("the run {run} was told to stop, and how it stands was not read: {error}")]
    ToldAndNotRead {
        run: RunName,
        #[source]
        error: Box<AppError>,
    },

    /// The run is over, so no cancel was written, and the read of how it
    /// ended failed.
    #[error("the run {run} is over, and how it ended was not read: {error}")]
    OverAndNotRead {
        run: RunName,
        #[source]
        error: Box<AppError>,
    },

    /// The run has ended, and the read of its record for what it leaves
    /// owed failed. `told` is whether the cancel was written first.
    #[error(
        "the run {run} {}has ended, and what it leaves owed was not read: {error}",
        if *told { "was told to stop and " } else { "" }
    )]
    OwedNotRead {
        run: RunName,
        told: bool,
        #[source]
        error: Box<OwedNotRead>,
    },
}

/// Why what a run that has ended leaves owed was not read off its record.
#[derive(Error, Debug)]
enum OwedNotRead {
    /// The record was not read.
    #[error(transparent)]
    Read(#[from] AppError),

    /// A line of the record did not fold.
    #[error(transparent)]
    Fold(#[from] runs::EventsError),

    /// What is owed could not be written as JSON.
    #[error("failed to encode what is owed as JSON: {0}")]
    Json(#[from] serde_json::Error),
}

impl NoCancel {
    /// The text of the tool's answer: the message, and for every refusal
    /// that left the run untold, that none was told.
    fn text(&self) -> String {
        match self {
            Self::ToldAndNotRead { .. } | Self::OwedNotRead { told: true, .. } => {
                format!("{self}.")
            }
            _ => format!("{self}. No run was told to stop."),
        }
    }
}

/// The run a cancel tool's call names, read as a run's name before any
/// machine is reached: the worker builds a record's path from nothing
/// else.
fn run_named(run: &str) -> Result<RunName, NoCancel> {
    Ok(run.parse::<RunName>()?)
}

/// What a cancel tool returns: the run, whether it was told to stop, and
/// how it stands as the tool returns.
#[derive(Debug, Serialize)]
struct Canceled {
    run: RunName,
    machine: String,
    dev: bool,

    /// Whether the cancel was written to the run, which was in flight
    /// then. False for a run that was over: nothing was written.
    told: bool,

    /// How the run ended, as a row of the listing says it, and `None`
    /// for one that has not ended.
    ended: Option<runs::HowEnded>,

    /// Whether the run is in flight still.
    in_flight: bool,

    /// The items whose `on_change` handlers the run leaves owed, each by
    /// its path, as `run_events` gives them in its `ended`: `None` for a
    /// run that has not ended, and as many as fit
    /// [`bound::MAX_ITEM_BYTES`].
    owed: Option<Vec<serde_json::Value>>,

    /// What was cut from `owed`.
    owed_cut: Option<bound::Cut>,
}

impl<V: DevVms> Server<V> {
    /// The asks `run_cancel` has open, taken as [`Server::previewed`] is.
    fn cancels(&self) -> std::sync::MutexGuard<'_, cancel::Cancels> {
        self.cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Tell the run `run` of the machine `machine` names to stop, by
    /// `way`, and return how the run stands once the cancel is written.
    /// The one road by which the server cancels a run, as
    /// [`cancel_run`](crate::cancel_run) cancels one: by a worker in the
    /// mode [`cancel_of`] gives, whose end [`cancel_told`] reads.
    ///
    /// A cancel that reaches a machine itself asks a person
    /// ([`cancel::asks`]), and `yes` is the proof that one said yes to this
    /// call, which only an answered ask makes ([`cancel::Closed::yes`]). So
    /// a road that asks nobody tells a run in a dev VM to stop and no
    /// other, whatever else it was handed ([`cancel::may_go`]).
    ///
    /// The cancel is written and not waited out: the run takes it once
    /// what it has out has ended. A run that is over is told nothing, and
    /// is returned as it ended. How the run stands is read off the
    /// machine's listing, after the cancel, and what a run that has ended
    /// leaves owed off its record, read whole, since a listing reads no
    /// record's middle.
    async fn tell_to_stop(
        &self,
        way: WayIn,
        config: Config,
        machine: &str,
        run: RunName,
        yes: Option<cancel::PersonSaidYes>,
    ) -> Result<Canceled, NoCancel> {
        if !cancel::may_go(way, yes.as_ref()) {
            return Err(NoCancel::NobodyAsked);
        }
        let dev = way == WayIn::Dev;
        let told = {
            let mut written = Vec::new();
            let renderer = Renderer::<tokio::io::Sink>::Kept(&mut written);
            let (config, id) = (config.clone(), machine.to_owned());
            let told = self.worker(way, config, id.clone(), None, cancel_of(&run), renderer);
            match cancel_told(id, run.clone(), told.await) {
                Ok(()) => true,
                Err(AppError::RunOver { .. }) => false,
                Err(error) => return Err(NoCancel::NotTold(Box::new(error))),
            }
        };
        tracing::info!(machine, %run, told, "a tool's cancel was written, or found its run over");
        let mut written = Vec::new();
        let renderer = Renderer::<tokio::io::Sink>::Kept(&mut written);
        let read = self.read(
            config.clone(),
            machine.to_owned(),
            dev,
            Read::List,
            renderer,
        );
        let listed = read.await.and_then(|()| runs_listing(&written));
        let listed = listed.and_then(|listing| {
            let found = listing.runs.into_iter().find(|listed| listed.run == run);
            found.ok_or_else(|| AppError::NoRecord {
                machine_id: machine.to_owned(),
                run: run.clone(),
            })
        });
        match listed {
            Ok(listed) => {
                let (owed, owed_cut) = match listed.ended {
                    Some(_) => {
                        let owed = self.left_owed(&config, machine, dev, &run).await;
                        let owed =
                            owed.and_then(|owed| Ok(bound::fit(&owed, bound::MAX_ITEM_BYTES)?));
                        let (owed, cut) = owed.map_err(|error| NoCancel::OwedNotRead {
                            run: run.clone(),
                            told,
                            error: Box::new(error),
                        })?;
                        (Some(owed), cut)
                    }
                    None => (None, None),
                };
                Ok(Canceled {
                    run,
                    machine: machine.to_owned(),
                    dev,
                    told,
                    ended: runs::ended_of(&listed),
                    in_flight: listed.in_flight,
                    owed,
                    owed_cut,
                })
            }
            Err(error) if told => Err(NoCancel::ToldAndNotRead {
                run,
                error: Box::new(error),
            }),
            Err(error) => Err(NoCancel::OverAndNotRead {
                run,
                error: Box::new(error),
            }),
        }
    }

    /// What the run `run` of the machine `machine` names, or of its dev VM,
    /// leaves owed: a fold of the lines of its record that say so, which a
    /// part of the record holds each of. `Err` says why it was not read.
    async fn left_owed(
        &self,
        config: &Config,
        machine: &str,
        dev: bool,
        run: &RunName,
    ) -> Result<Vec<PlanPath>, OwedNotRead> {
        let mut events = runs::Events::of_what_is_owed(run.clone());
        self.read_part(config, machine, dev, &mut events).await?;
        Ok(events.left_owed()?)
    }

    /// Read the part of the record that `fold` asks for, of the run it
    /// folds, of the machine `machine` names or of its dev VM, with no
    /// follow, into the fold. A run the machine keeps no record of is
    /// [`AppError::NoRecord`].
    async fn read_part<Fold: runs::PartFold>(
        &self,
        config: &Config,
        machine: &str,
        dev: bool,
        fold: &mut Fold,
    ) -> Result<(), AppError> {
        let run = fold.run().clone();
        let (from, within) = fold.part();
        let read = Read::Show {
            run: run.clone(),
            from,
            within: Some(within),
            // The tool never waits on a run.
            follow: false,
            answers: false,
        };
        // A fold reads what it keeps from the lines themselves.
        let mut shown = None;
        let renderer = Renderer::JsonOfRecord {
            out: runs::Written(fold),
            reader: StreamReader::of_a_part(),
            ended: &mut shown,
        };
        let read = self.read(config.clone(), machine.to_owned(), dev, read, renderer);
        match read.await {
            Err(error) if is_no_record(&error) => Err(AppError::NoRecord {
                machine_id: machine.to_owned(),
                run,
            }),
            read => read,
        }
    }

    /// The first half of a call of `run_cancel`: open an ask about the
    /// run the call names, and return it for the client to show a person.
    /// No run is told anything here.
    async fn ask_to_cancel(
        &self,
        call: &CancelArgs,
        context: &RequestContext<RoleServer>,
    ) -> Result<InputRequiredResult, NoCancel> {
        let CancelArgs { machine, run } = call;
        run_named(run)?;
        let (_, _, reached) = self.where_it_would_run(machine, false).await?;
        let revision = context.protocol_version();
        let capabilities = context.client_capabilities();
        can_be_asked(revision.as_ref(), capabilities.as_ref())?;
        let state = ask_state()?;
        let message = cancel::asking(machine, run, &reached);
        self.cancels().open(machine, run, state.clone(), reached);
        let requests = ask_requests(message, &CANCEL_BOX).map_err(NoCancel::NoForm)?;
        Ok(InputRequiredResult::new(Some(requests), Some(state)))
    }

    /// The second half: a call that came back with `state` and, in
    /// `responses`, an answer. The ask is closed before anything else is
    /// read, so that a state is good for one answer. Only a yes to the
    /// ask this server made for this run, where its machine is still
    /// reached as the ask said, goes on to [`Server::tell_to_stop`].
    async fn answered_to_cancel(
        &self,
        call: &CancelArgs,
        state: &str,
        responses: Option<&rmcp::model::InputResponses>,
    ) -> Result<Canceled, NoCancel> {
        let CancelArgs { machine, run } = call;
        // First of all, before anything that may fail.
        let closed = self.cancels().close(machine, run, state);
        let (config, way, reached) = self.where_it_would_run(machine, false).await?;
        let yes = closed?.yes(&reached, responses)?;
        let run = run_named(run)?;
        self.tell_to_stop(way, config, machine, run, Some(yes))
            .await
    }

    /// A call of `dev_run_cancel`: tell the run to stop in the machine's
    /// dev VM, with nobody asked. The way in is the dev VM's, whatever the
    /// machine's entry holds.
    async fn cancel_in_the_dev_vm(&self, call: &CancelArgs) -> Result<Canceled, NoCancel> {
        let run = run_named(&call.run)?;
        let config = self.project().await?;
        let way = way_in_to(&config, &call.machine, true)?;
        self.tell_to_stop(way, config, &call.machine, run, None)
            .await
    }
}

/// Where an apply by `way` would run, as a sentence of the ask, for a
/// machine whose entry holds `remote`: a person says yes to a place, and a
/// machine's id alone does not say which. An ask keeps the sentence, and
/// its answer counts only while the machine's entry still gives the same
/// one. `None` for SSH with no `remote` to reach.
fn reached(way: WayIn, remote: Option<&Remote>) -> Option<String> {
    match (way, remote) {
        (WayIn::Local, _) => Some("It is this machine.".to_owned()),
        (WayIn::Dev, _) => {
            Some("It runs in the dev VM lusid keeps for the machine here.".to_owned())
        }
        (WayIn::Remote, Some(remote)) => Some(format!(
            "It is reached over SSH, at {}@{}:{}.",
            remote.user(),
            remote.host,
            remote.port()
        )),
        (WayIn::Strict, Some(remote)) => Some(format!(
            "It is a strict box, reached over SSH, at {}@{}:{}.",
            remote.user(),
            remote.host,
            remote.port()
        )),
        (WayIn::Remote | WayIn::Strict, None) => None,
    }
}

/// What the worker is told the change set of a tool's apply is called, for
/// its refusal of one: "the change set at this session's `plan_preview`
/// cannot be applied". No file holds it, as none holds the one the
/// terminal UI showed.
const PREVIEWED_CHANGE_SET: &str = "this session's `plan_preview`";

/// Why an apply did not start. Its message is a tool error's text.
#[derive(Error, Debug)]
enum NotStarted {
    /// The run ended before it said what it is, and its final event or its
    /// worker's end says why.
    #[error("its run ended before it said what it is: {0}")]
    Ended(#[source] NotSucceeded),

    /// The run's stream said it succeeded, and never said what the run
    /// was. No worker writes such a stream.
    #[error("its stream ended with no word of what the run was")]
    Unnamed,

    /// The task that read the run's stream panicked or was canceled. The
    /// log on stderr holds what it did last.
    #[error("the task that watched it did not run to its end: {0}")]
    Task(#[source] tokio::task::JoinError),
}

/// Why the client of a call cannot be asked, so that a tool that asks
/// refuses the call before it asks anything. Its message is the text of
/// the refusal, which [`CannotAsk::refusal`] makes.
#[derive(Error, Debug, PartialEq, Eq)]
enum CannotAsk {
    /// The call is on a revision of the protocol that has no
    /// `input_required`, which is how the server asks.
    #[error(
        "it speaks MCP revision {0}, and the server asks a person through `input_required`, which revision 2026-07-28 brought"
    )]
    Revision(String),

    /// The call names no revision, so nothing says it knows the ask.
    #[error(
        "it names no MCP revision, and the server asks a person through `input_required`, which revision 2026-07-28 brought"
    )]
    NoRevision,

    /// The client does not declare that it shows a form to a person.
    #[error("it declares no `elicitation` in form mode, which is how the server asks a person")]
    NoForm,
}

impl CannotAsk {
    /// How `tool` answers a call it refuses for this, with `message` as
    /// the refusal's text.
    ///
    /// A client that declares no form gets the protocol's error for a
    /// missing capability, with form mode under its `requiredCapabilities`,
    /// since a call on revision 2026-07-28 or later must be answered so
    /// (<https://modelcontextprotocol.io/specification/2026-07-28/basic/index>,
    /// "Per-request protocol fields", as it read on 2026-12-07). A call
    /// that names an earlier revision, or none, gets a tool error: such a
    /// revision has no such code, and what its call lacks is no capability.
    ///
    /// A caller may show a protocol error without its message, as
    /// [`tool_error`] says, so the message is lusid's own for a caller
    /// that does show it. The protocol leaves no choice of error here.
    fn refusal(&self, tool: &str, message: String) -> Result<CallToolResult, ErrorData> {
        match self {
            Self::NoForm => {
                tracing::warn!(tool, error = %message, "a tool refused a client that declares no form");
                let mut required = ClientCapabilities::default();
                let form = ElicitationCapability::new().with_form(FormElicitationCapability::new());
                required.elicitation = Some(form);
                let mut error = ErrorData::missing_required_client_capability(required);
                error.message = message.into();
                Err(error)
            }
            Self::Revision(_) | Self::NoRevision => Ok(tool_error(tool, message)),
        }
    }
}

/// Whether the client of a call can be handed the server's ask, by what
/// the call says of itself: its revision of the protocol is one that has
/// `input_required`, and it declares that it shows a form (`rmcp` 3.12.1,
/// `src/handler/server.rs`, `shape_result_for_protocol_version`, which
/// refuses such a result to any revision before). The protocol forbids an
/// ask to a client that declares none
/// (<https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/mrtr>,
/// as it read on 2026-12-06).
///
/// What a client says of itself proves nothing. This only spares a client
/// that cannot answer an ask it could not read: what keeps a run from
/// starting unasked is the ask's state, in [`apply`].
fn can_be_asked(
    revision: Option<&ProtocolVersion>,
    capabilities: Option<&ClientCapabilities>,
) -> Result<(), CannotAsk> {
    let revision = revision.ok_or(CannotAsk::NoRevision)?;
    // A revision is a date, written so that its text orders as it does.
    if revision.as_str() < ProtocolVersion::V_2026_07_28.as_str() {
        return Err(CannotAsk::Revision(revision.to_string()));
    }
    let elicitation = capabilities.and_then(|capabilities| capabilities.elicitation.as_ref());
    // A declaration that names no mode is one of form mode alone.
    match elicitation {
        Some(modes) if modes.form.is_some() || modes.url.is_none() => Ok(()),
        _ => Err(CannotAsk::NoForm),
    }
}

/// A state for one ask, which no caller could guess: 128 bits from the
/// system, as hex. So a yes answers an ask only where its client was
/// handed that ask.
fn ask_state() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The one field of an ask's form: a box to tick, by its name in the
/// answer and the words a person reads beside it.
struct TickBox {
    field: &'static str,
    title: &'static str,
    description: &'static str,
}

/// The box of the apply tool's ask.
const APPLY_BOX: TickBox = TickBox {
    field: apply::APPLY,
    title: "Apply this change set",
    description: "Tick to apply it. Left unticked, nothing is applied.",
};

/// The box of the cancel tool's ask.
const CANCEL_BOX: TickBox = TickBox {
    field: cancel::CANCEL,
    title: "Cancel this run",
    description: "Tick to tell the run to stop. Left unticked, the run goes on.",
};

/// The server's ask as the protocol carries it: one form, under
/// [`apply::ASK`], whose text is `message` and whose one field is the box
/// `tick`, false as it comes. So a client that sends the form back as it
/// came has said no.
fn ask_requests(message: String, tick: &TickBox) -> Result<InputRequests, &'static str> {
    let schema = ElicitationSchema::builder()
        .required_bool_property(tick.field, |field| {
            field
                .title(tick.title)
                .description(tick.description)
                .with_default(false)
        })
        .build()?;
    let form = ElicitRequestParams::FormElicitationParams {
        meta: None,
        message,
        requested_schema: schema,
    };
    let request = InputRequest::Elicitation(ElicitRequest::new(form));
    Ok(InputRequests::from([(apply::ASK.to_owned(), request)]))
}

/// How a run ended in a word, as its final event says it, for the log.
fn ending_word(ending: &RunEnding) -> &'static str {
    match ending {
        RunEnding::Succeeded { .. } => "succeeded",
        RunEnding::Failed { .. } => "failed",
        RunEnding::Aborted { .. } => "aborted",
        RunEnding::NeedsApproval { .. } => "needs-approval",
    }
}

/// How a run ended, where it did not succeed: what its final event said,
/// and how its worker ended. Its message is a tool error's text. `worker`
/// is the run's own failure, the worker's exit or why its stream could not
/// be read to its end, and `None` for a worker that exited 0.
#[derive(Error, Debug)]
enum NotSucceeded {
    /// The final event says the run succeeded, and the run failed all the
    /// same: its worker did not exit 0, or its stream was refused.
    #[error("the run's final event says it succeeded, and the run failed: {0}")]
    AfterSuccess(#[source] Box<AppError>),

    /// The final event says the run failed. A plan error's place stands
    /// before its message, and so does the atom of a probe that failed.
    #[error(
        "the run failed ({}): {} ({})",
        kind_word(&.error.kind),
        with_place(.error),
        worker_end(.worker.as_deref())
    )]
    Failed {
        error: Box<RunError>,
        #[source]
        worker: Option<Box<AppError>>,
    },

    /// The final event says the run was aborted at an epoch: told no at
    /// its ask, or canceled. The epoch is counted from 1, as the plain
    /// log's line for the final event counts one.
    #[error("the run was aborted at epoch {epoch} ({})", worker_end(.worker.as_deref()))]
    Aborted {
        epoch: usize,
        #[source]
        worker: Option<Box<AppError>>,
    },

    /// The final event says the run stopped at an epoch that holds a
    /// change the preview could not know, with nobody watching to approve
    /// it. `differences` names each such change. The epoch is counted
    /// from 1.
    #[error(
        "the run needs approval at epoch {epoch}: {differences} ({})",
        worker_end(.worker.as_deref())
    )]
    NeedsApproval {
        epoch: usize,
        differences: String,
        #[source]
        worker: Option<Box<AppError>>,
    },

    /// The stream holds no final event, and the run's own error says why:
    /// a run that could not start, or a worker that ended without one.
    #[error("the run did not reach its final event: {0}")]
    NoFinalEvent(#[source] Box<AppError>),

    /// The stream holds no final event, and nothing failed. Every reader
    /// refuses such a stream, so no run ends this way.
    #[error("the run ended with no final event")]
    Silent,
}

/// How a run's worker ended, in words, from the run's own failure,
/// `worker`, which is `None` for a worker that exited 0.
fn worker_end(worker: Option<&AppError>) -> String {
    match worker {
        None => "lusid-apply exited with code 0".to_owned(),
        Some(error) => error.to_string(),
    }
}

/// A failed run's message with where the error is before it: a plan
/// error's place in its file, a host-path error's place where a plan
/// file writes its source, and the key of the atom
/// whose probe failed, as the plan tree tool gives that atom's.
fn with_place(error: &RunError) -> String {
    match &error.kind {
        RunErrorKind::Probe { atom } => format!("atom {atom}: {}", error.message),
        _ => placed(&error.kind, &error.message),
    }
}

/// Whether a run succeeded, read from its final event and from how its
/// worker ended, `result`. Both must say so, and any other ending is an
/// `Err` that says what each said.
fn succeeded(events: &[AppUpdate], result: Result<(), AppError>) -> Result<(), NotSucceeded> {
    let ending = match events.last() {
        Some(AppUpdate::RunEnded(ending)) => Some(ending),
        _ => None,
    };
    match (ending, result) {
        (Some(RunEnding::Succeeded { .. }), Ok(())) => Ok(()),
        (Some(RunEnding::Succeeded { .. }), Err(error)) => {
            Err(NotSucceeded::AfterSuccess(Box::new(error)))
        }
        (Some(RunEnding::Failed { error }), result) => Err(NotSucceeded::Failed {
            error: Box::new(error.clone()),
            worker: result.err().map(Box::new),
        }),
        (Some(RunEnding::Aborted { resource_epoch, .. }), result) => Err(NotSucceeded::Aborted {
            epoch: resource_epoch + 1,
            worker: result.err().map(Box::new),
        }),
        (
            Some(RunEnding::NeedsApproval {
                resource_epoch,
                ask,
                differences,
            }),
            result,
        ) => Err(NotSucceeded::NeedsApproval {
            epoch: resource_epoch + 1,
            differences: ask.unanswered(differences),
            worker: result.err().map(Box::new),
        }),
        (None, Err(error)) => Err(NotSucceeded::NoFinalEvent(Box::new(error))),
        (None, Ok(())) => Err(NotSucceeded::Silent),
    }
}

/// Whether a preview's run went on past a probe that failed: its final
/// event says so, and its change set, sent before it, marks each.
fn went_on_past_failed_probes(events: &[AppUpdate]) -> bool {
    matches!(
        events.last(),
        Some(AppUpdate::RunEnded(RunEnding::Failed { error }))
            if matches!(error.kind, RunErrorKind::Probes { .. })
    )
}

/// The tree of atoms a run that parsed wrote, and the epoch of each atom
/// by its key. `None` for events that lack either.
fn parsed_tree(events: Vec<AppUpdate>) -> Option<(PlanTree<Atom>, AtomEpochs)> {
    let mut tree = None;
    let mut atom_epoch = None;
    for event in events {
        match event {
            // The worker sends the whole tree once.
            AppUpdate::ResourcesNode { tree: at } => tree = Some(at),
            AppUpdate::PipelineInfo { atom_epoch: of, .. } => atom_epoch = Some(of),
            _ => {}
        }
    }
    tree.zip(atom_epoch)
}

/// The resource epoch of each atom, by the atom's key.
type AtomEpochs = BTreeMap<AtomKey, usize>;

/// The nodes of `tree` from the root down, each branch before what it
/// holds, which is the arena's own order. So a node comes after its
/// parent, and a list cut to its bound holds the parent of each node it
/// holds.
fn tree_nodes<'tree>(
    tree: &'tree PlanFlatTree<Atom>,
    atom_epoch: &AtomEpochs,
) -> Vec<TreeNode<'tree>> {
    let parent_of = tree.parent_of();
    debug_assert!(parent_of.iter().all(|(child, parent)| parent < child));
    // The depth of each node passed, by its arena index.
    let mut depths: Vec<usize> = Vec::new();
    tree.nodes_indexed()
        .map(|(index, node)| {
            let (meta, atom) = match node {
                PlanFlatTreeNode::Branch { meta, .. } => (meta, None),
                PlanFlatTreeNode::Leaf { meta, node } => (meta, Some(node)),
            };
            debug_assert_eq!(index, depths.len(), "the arena is walked in its order");
            let depth = parent_of
                .get(&index)
                .map_or(0, |parent| depths[*parent] + 1);
            depths.push(depth);
            TreeNode {
                depth,
                meta,
                atom,
                // The stream counts an epoch from 0.
                epoch: atom.and_then(|atom| atom_epoch.get(&atom.key).map(|epoch| epoch + 1)),
            }
        })
        .collect()
}

/// Why a run that succeeded as a preview's does gave no change set. Its
/// message is a tool error's text.
#[derive(Error, Debug, PartialEq, Eq)]
enum NoChangeSet {
    /// The stream holds none. A preview that succeeds sends one, before
    /// its final event.
    #[error("the run succeeded, and its stream lacks the change set")]
    Lacks,

    /// The stream holds more than one, and nothing says which is the
    /// plan's. A preview sends one.
    #[error("the run succeeded, and its stream holds more than one change set")]
    Two,
}

/// The change set a preview's run sent, read from its events.
fn previewed(events: Vec<AppUpdate>) -> Result<ChangeSet, NoChangeSet> {
    let mut change_sets = events.into_iter().filter_map(|event| match event {
        AppUpdate::ChangeSet(change_set) => Some(change_set),
        _ => None,
    });
    match (change_sets.next(), change_sets.next()) {
        (Some(change_set), None) => Ok(change_set),
        (None, _) => Err(NoChangeSet::Lacks),
        (Some(_), Some(_)) => Err(NoChangeSet::Two),
    }
}

/// How much `change_set` holds.
fn counts(change_set: &ChangeSet) -> Counts {
    Counts {
        atoms: change_set.answers().len(),
        would_change: change_set.count_changes(),
        unknown: change_set.count_unknown(),
        failed: change_set.count_failed(),
        handlers: change_set.handlers().len(),
        removals: change_set.removals().len(),
    }
}

/// The entries of `change_set` in the order the preview tool lists them:
/// each thing an apply would remove, in the order of the keys, then
/// each atom that would change, is unknown or has a probe that failed, in
/// the order of the keys,
/// then each handler that would fire, in the order of the items' paths,
/// then each atom that would not change, in the order of the keys.
///
/// So a list cut to its bound loses first what a reader needs least: the
/// atoms that are as the plan wants them. A removal deletes, so it is
/// lost last.
fn preview_entries(change_set: &ChangeSet) -> Vec<PreviewEntry> {
    let (settled, open): (Vec<&AtomAnswer>, Vec<&AtomAnswer>) = change_set
        .answers()
        .iter()
        .partition(|answer| is_as_wanted(answer));
    let removed = change_set.removals().iter().map(removed_entry);
    let handlers = change_set.handlers().iter().map(handler_entry);
    let open = open.into_iter().map(atom_entry);
    let settled = settled.into_iter().map(atom_entry);
    removed.chain(open).chain(handlers).chain(settled).collect()
}

/// A removal a change set holds, as the preview tool lists it: the
/// thing's key and its paths whole, and the change cut to
/// [`bound::MAX_TEXT_BYTES`].
fn removed_entry(removed: &RemovedChange) -> PreviewEntry {
    let text = render_change(&removed.change, DiffOptions::default()).to_plain_string();
    let mut shortened = Vec::new();
    let change = shorten("change", &text, &mut shortened);
    PreviewEntry::Removed {
        key: removed.key.clone(),
        paths: removed.paths.clone(),
        resource_type: removed.resource_type.clone(),
        kind: removed.kind,
        change,
        shortened,
    }
}

/// Whether the atom is as the plan wants it: it would not change, and an
/// apply would leave nothing of what it wants.
fn is_as_wanted(answer: &AtomAnswer) -> bool {
    matches!(answer.answer, Answer::NoChange {}) && answer.left_offline.is_none()
}

/// What a change set answers for one atom, as the preview tool lists it:
/// the atom's key and its paths whole, and the change, where there is one,
/// cut to [`bound::MAX_TEXT_BYTES`].
fn atom_entry(answer: &AtomAnswer) -> PreviewEntry {
    let (word, kind, change) = match &answer.answer {
        Answer::NoChange {} => (AnswerWord::NoChange, None, None),
        Answer::Change { kind, change } => {
            let text = render_change(change, DiffOptions::default()).to_plain_string();
            (AnswerWord::Change, Some(*kind), Some(text))
        }
        Answer::Unknown { .. } => (AnswerWord::Unknown, None, None),
        Answer::Failed { .. } => (AnswerWord::Failed, None, None),
    };
    let waits_on = match &answer.answer {
        Answer::Unknown { waits_on } => waits_on.clone(),
        _ => Vec::new(),
    };
    let mut shortened = Vec::new();
    let change = change.map(|text| shorten("change", &text, &mut shortened));
    let error = match &answer.answer {
        Answer::Failed { error } => Some(shorten("error", error, &mut shortened)),
        _ => None,
    };
    // An upgrade's packages are as many as the machine's, so what is
    // left is held to the bound as the change is.
    let left_offline = answer.left_offline.as_ref();
    let left_offline =
        left_offline.map(|left| shorten("left_offline", &left.to_string(), &mut shortened));
    PreviewEntry::Atom {
        key: answer.atom.clone(),
        paths: answer.paths.clone(),
        resource_type: answer.resource_type.clone(),
        follows_a_change: answer.follows_a_change,
        pulled_in: answer.pulled_in,
        answer: word,
        waits_on,
        error,
        kind,
        change,
        left_offline,
        shortened,
    }
}

/// The handlers of one plan item that would fire, as the preview tool
/// lists them: the item's path and the atoms' keys whole, and the
/// operations as one text, cut to [`bound::MAX_TEXT_BYTES`].
fn handler_entry(handler: &FiredHandler) -> PreviewEntry {
    let operations: Vec<String> = handler
        .operations
        .iter()
        .map(|operation| operation.render().to_plain_string())
        .collect();
    let left_offline: Vec<String> = handler
        .left_offline
        .iter()
        .map(|operation| operation.render().to_plain_string())
        .collect();
    let mut shortened = Vec::new();
    let operations = shorten("operations", &operations.join("\n"), &mut shortened);
    let left_offline = shorten("left_offline", &left_offline.join("\n"), &mut shortened);
    PreviewEntry::Handler {
        item: handler.item.clone(),
        atoms: handler.atoms.clone(),
        operations,
        left_offline,
        owed: handler.owed.clone(),
        shortened,
    }
}

/// `text`, an entry's `field`, cut to [`bound::MAX_TEXT_BYTES`], with the
/// cut noted in `shortened` where there was one.
fn shorten(field: &'static str, text: &str, shortened: &mut Vec<Shortened>) -> String {
    let (text, whole) = bound::shorten(text, bound::MAX_TEXT_BYTES);
    shortened.extend(whole.map(|bytes| Shortened { field, bytes }));
    text
}

/// What a preview's result covers, in a sentence for its reader: the whole
/// plan, or the part of it the change set's selection names, with how many
/// of its atoms were pulled in, then what was found, and that the digest
/// and the counts are of the whole change set, which a list cut to its
/// bound is not.
fn covers(change_set: &ChangeSet) -> String {
    let counts = counts(change_set);
    let found = match (
        counts.would_change,
        counts.unknown,
        owed_handlers(change_set),
    ) {
        (0, 0, 0) => "Nothing would change.".to_owned(),
        (0, 0, owed) => {
            format!("No atom would change, and {owed} handler(s) left owed would fire.")
        }
        (changes, 0, _) => format!("{changes} atom(s) would change."),
        (changes, unknown, _) => format!("{changes} atom(s) would change, {unknown} unknown."),
    };
    let nothing_else =
        counts.would_change == 0 && counts.unknown == 0 && owed_handlers(change_set) == 0;
    let found = match counts.removals {
        0 => found,
        // A removal is something to change, whatever the atoms say.
        removals if nothing_else => format!(
            "No atom would change, and an apply would remove {removals} thing(s) lusid made."
        ),
        removals => format!("{found} An apply would remove {removals} thing(s) lusid made."),
    };
    // A failed probe leaves the change set short of an answer, whatever
    // the rest of it says.
    let found = match counts.failed {
        0 => found,
        failed => format!(
            "The probe of {failed} atom(s) failed, so this change set is not whole and no \
             apply takes it: mend what failed, and preview again. Of the rest: {found}"
        ),
    };
    let names: Vec<String> = change_set
        .selection()
        .iter()
        .map(ToString::to_string)
        .collect();
    let part = if let (true, Some(side)) = (names.is_empty(), change_set.side()) {
        // A change set of a side answers for that side's atoms alone.
        format!(
            "The plan's atoms of {}: an answer for each of those {} atom(s).",
            side.words(),
            counts.atoms
        )
    } else if names.is_empty() {
        format!(
            "The whole plan: an answer for each of its {} atom(s).",
            counts.atoms
        )
    } else {
        let answers = change_set.answers().iter();
        let pulled_in = answers.filter(|answer| answer.pulled_in).count();
        format!(
            "The part of the plan that {} selects: an answer for each of its {} atom(s), \
             {pulled_in} of them pulled in because a selected atom requires them.",
            names.join(", "),
            counts.atoms
        )
    };
    let part = match change_set.side() {
        Some(side) => format!(
            "{part} It is of {} alone: it holds no answer for an atom of {}, which an apply \
             of it leaves.",
            side.words(),
            side.other().words()
        ),
        None => part,
    };
    format!(
        "{part} {found} The digest and the counts are of the whole change set, \
         whatever was cut from the list."
    )
}

/// A text a tool was handed as a name of a selection is none: no key and
/// no path. Its message is a tool error's text, and the cause says what a
/// name is.
#[derive(Error, Debug)]
#[error("{name:?} is no name of a selection: {source}")]
struct NoSelectionName {
    name: String,
    #[source]
    source: SelectionNameError,
}

/// The names of a selection, as a tool is handed them, each read as
/// `lusid preview <machine> --select <name>` reads one. `Err` names the
/// first that is no name.
fn selection_named(names: Vec<String>) -> Result<Vec<SelectionName>, NoSelectionName> {
    names
        .into_iter()
        .map(|name| match name.parse() {
            Ok(named) => Ok(named),
            Err(source) => Err(NoSelectionName { name, source }),
        })
        .collect()
}

/// A tool error's text for a read of a machine's records that failed, as
/// one whose worker exited with a word on its own stderr alone: what was
/// being read, then the failure.
fn not_read(machine: &str, error: &AppError) -> String {
    format!("the records of machine {machine:?} were not read: {error}")
}

/// The rows of a listing of a machine's runs, as the history tool returns
/// them: of the runs that began before the run `before`, or of every run
/// where it is `None`, as many as make a list of at most `max_bytes`, the
/// cut, and under `next` the cursor to ask for the rest with: the last run
/// of a list that was cut.
///
/// The cursor is a name and no place in the list, and is held to the order
/// of the names alone. So it need not name a run the machine still keeps,
/// and a run that begins between two calls shifts nothing: its name sorts
/// after every record kept as it began (`RunName::after`), so it is before
/// no cursor a result gave, and the next call goes on with the same runs. Asked from each
/// `next` to a list that is whole, a caller reads every run the machine
/// kept throughout, once each. It reads no run that began after its first
/// call, and may miss an old run whose record a new run of its kind took
/// the place of meanwhile.
///
/// No row is over the bound by itself, since `runs::row` cuts each text of
/// any length, so a list that was cut holds a run, and the cursor always
/// moves on.
fn runs_listed(
    listing: &Runs,
    before: Option<&RunName>,
    max_bytes: usize,
) -> Result<serde_json::Value, serde_json::Error> {
    let older: Vec<&ListedRun> = listing
        .runs
        .iter()
        .filter(|listed| before.is_none_or(|before| listed.run < *before))
        .collect();
    let rows: Vec<runs::Row> = older
        .iter()
        .map(|listed| runs::row(listed))
        .collect::<Result<_, _>>()?;
    let (runs, cut) = bound::fit(&rows, max_bytes)?;
    let next = cut
        .and_then(|cut| cut.returned.checked_sub(1))
        .map(|last| &older[last].run);
    debug_assert!(
        cut.is_none() || next.is_some(),
        "a list that was cut holds a run to go on from"
    );
    Ok(json!({ "runs": runs, "cut": cut, "next": next }))
}

/// Why the resource types tool lists nothing.
#[derive(Debug, Error)]
enum ResourceTypesError {
    #[error(
        "`{asked}` is no resource type: the types are {}",
        .known.join(", ")
    )]
    NoSuchType {
        asked: String,
        known: Vec<&'static str>,
    },

    #[error("failed to encode the resource types as JSON: {0}")]
    Encode(#[from] serde_json::Error),
}

/// The catalog as the resource types tool returns it: each resource type
/// `asked` names, or every type where it names none, in the order of the
/// ids, as many as make a list of at most `max_bytes`, with the cut. Beside
/// the list stands `others`, the id of each type of the catalog the list
/// does not hold: those a cut left out, and those not asked for.
///
/// The whole catalog is over the bound, so a call that names no type is
/// cut, and `others` is how its caller learns which types to ask for by
/// id. An id that is no type's is refused by name, with the ids that are.
fn resource_types_listed(
    asked: &[String],
    max_bytes: usize,
) -> Result<serde_json::Value, ResourceTypesError> {
    let catalog = lusid_resource::catalog();
    let known = || catalog.iter().map(|entry| entry.resource_type).collect();
    if let Some(asked) = asked
        .iter()
        .find(|asked| !catalog.iter().any(|entry| entry.resource_type == **asked))
    {
        return Err(ResourceTypesError::NoSuchType {
            asked: asked.clone(),
            known: known(),
        });
    }
    let wanted = |id: &str| asked.is_empty() || asked.iter().any(|asked| asked == id);
    let (listed, unasked): (Vec<&CatalogEntry>, Vec<&CatalogEntry>) = catalog
        .iter()
        .partition(|entry| wanted(entry.resource_type));
    let (resource_types, cut) = bound::fit(&listed, max_bytes)?;
    let cut_off = &listed[resource_types.len()..];
    let mut others: Vec<&str> = unasked
        .iter()
        .chain(cut_off)
        .map(|entry| entry.resource_type)
        .collect();
    others.sort_unstable();
    Ok(json!({ "resource_types": resource_types, "cut": cut, "others": others }))
}

/// A tool's failure, as a result its caller reads. A protocol error would
/// reach most callers without its message (`rmcp` 3.12.1, `src/model.rs`,
/// the doc of `CallToolResult::error`).
///
/// At `warn` the log on stderr holds the whole text, which no bound holds.
/// The caller's is cut on its way out, by [`bounded`].
fn tool_error(tool: &str, error: impl std::fmt::Display) -> CallToolResult {
    tracing::warn!(tool, %error, "a tool failed");
    CallToolResult::error(vec![ContentBlock::text(error.to_string())])
}

/// A call's answer with each text of a tool error cut to
/// [`bound::MAX_ERROR_BYTES`], through [`bound::shorten_error`]. Any other
/// answer is as it was.
///
/// Every answer of every tool passes here, so a tool error the server did
/// not make is cut too: `rmcp` answers arguments that do not read with one
/// of its own, which never reaches [`tool_error`] and repeats the caller's
/// value whole (`rmcp` 3.12.1, `src/handler/server/router/tool.rs`,
/// `into_tool_argument_error`).
fn bounded(response: CallToolResponse) -> CallToolResponse {
    let CallToolResponse::Complete(mut result) = response else {
        return response;
    };
    if result.is_error == Some(true) {
        debug_assert!(
            result.content.len() <= 1,
            "a tool error is one text, which is what the bound is on"
        );
        for block in &mut result.content {
            if let ContentBlock::Text(text) = block {
                text.text = bound::shorten_error(&text.text);
            }
        }
    }
    CallToolResponse::Complete(result)
}

/// What `plan_tree` returns, by its keys. Each of the four lists here is
/// what a reading tool that takes `dev` returns, and is null where the
/// call's dev VM is not up. A debug build holds each to the tool's result
/// ([`holds_each`]).
const TREE_KEYS: &[&str] = &["nodes", "cut"];

/// What `runs_list` returns, by its keys.
const LIST_KEYS: &[&str] = &["runs", "cut", "next"];

/// What `run_events` returns, by its keys.
const EVENTS_KEYS: &[&str] = &["events", "cut", "next", "ended", "waits"];

/// What `operation_output` returns, by its keys.
const OUTPUT_KEYS: &[&str] = &["output", "cut", "next", "done"];

/// What `plan_preview` returns, by its keys.
const PREVIEW_KEYS: &[&str] = &[
    "entries",
    "cut",
    "digest",
    "selection",
    "counts",
    "covers",
    "set_names_another_plan",
    "set_holds_unnamed",
    "would_be_left",
    "would_be_left_cut",
];

/// What every tool's description says of a tool error's bound.
macro_rules! a_tool_error {
    () => {
        "A tool error's text is at most 4 KiB: a longer one holds its first and its last, \
        and between them a line that says how many of its bytes were left out."
    };
}

/// What a call with `dev` set to true waits on before it starts anything:
/// the words every tool that takes `dev` shares, and `dev_run_cancel`. The
/// number is [`rehearse::BOOT_WAIT`], which a test holds.
macro_rules! waiting_on_a_dev_vm {
    () => {
        "A call that reaches a dev VM first waits up to 180 seconds for the VM to be ready. \
        The server boots a VM that is not running, and makes one that does not exist yet, \
        from a cloud image lusid downloads, which can take minutes. \
        The boot is the server's, and goes on whatever becomes of the call. \
        One VM boots at a time in a session. \
        Where the VM is not ready by then, nothing is started in it, \
        and a later call waits on the same boot. \
        A boot that fails is a tool error of the call that finds it, and the next call boots anew. \
        So is a session into the VM that is gone since its boot: \
        the tool error says so, and the next call boots anew. "
    };
}

/// What a reading tool returns of a dev VM: the words the reading tools
/// that take `dev` share.
macro_rules! a_dev_vm_that_is_not_up {
    () => {
        "A result of a call with `dev` set to true holds `vm`, which is `up` \
        where the tool read what it returns in the VM. \
        Where the VM is not ready within the wait, `vm` is `booting`, \
        or `waiting` where its boot has not begun since another VM of the session is booting, \
        and every other key of the result is null: that is a result, and no tool error. \
        Call again until `vm` is `up`. "
    };
}

/// What reaching a machine does for a tool that starts a run there, by each
/// way in: the words the tools that run a plan share.
macro_rules! reaching_for_a_run {
    () => {
        "What reaching the machine does, by the way. \
        On this machine, the run writes lusid's worker into lusid's cache directory here. \
        In the dev VM, which the call waited on, \
        it copies into the VM the worker, and into a directory of the run's own \
        the plan's secrets where it has any. \
        The secrets go with the VM's own key, which reads them. \
        For an entry with a `remote` it copies into that directory the plan directory \
        and what the plan reads of the project outside it too, \
        and the run refuses a `linked` item, whose link would lead into that copy. \
        The VM of an entry with no `remote` mounts the project read-only, \
        at the path it has on this machine, and the run reads it there: \
        a `linked` item holds, and a plan that reads a file \
        a symlink leads to outside the project is a tool error. \
        The run removes its directory at its end, and the worker stays. \
        The VM is left running. \
        Over SSH, it connects to the machine and stages lusid's own files \
        under /var/lib/lusid there, with sudo for a user other than root: \
        the worker, and in a directory of the run's own the plan directory, \
        what the plan reads of the project outside that directory, \
        and the plan's secrets where it has any. \
        The run refuses a `linked` item there too. \
        The run removes its directory at its end, and the worker stays. \
        A host key seen for the first time is added to ~/.ssh/known_hosts here. "
    };
}

/// What reaching a machine does for a tool that reads its records, by each
/// way in, with the sentence every reading tool's description holds: the
/// words the two tools that read the records share.
macro_rules! reaching_to_read {
    () => {
        "How the machine is reached is read from its entry, as `lusid runs <machine>` reads it: \
        over SSH where the entry has a `remote`, and else on this machine, \
        which must then be the machine named. \
        The read starts lusid's worker there to read the records: it runs no plan, \
        is no run, keeps no record of its own, and takes nothing from a run in flight. \
        Changes nothing a plan manages. \
        What reaching the machine stages there is lusid's worker, and nothing else: \
        no plan and no secrets. \
        On this machine, the read writes lusid's worker into lusid's cache directory here. \
        In the dev VM, which the call waited on, it copies the worker into the VM. \
        The VM is left running. \
        Over SSH, it connects to the machine and puts the worker under /var/lib/lusid there, \
        with sudo for a user other than root, and sets whose that directory and \
        lusid's stage in it are. \
        A host key seen for the first time is added to ~/.ssh/known_hosts here. \
        The records are those of the user the worker runs as, and of no other user: \
        root's over SSH, the VM's own user's in the dev VM, \
        and on this machine those of the user lusid runs as. "
    };
}

/// What a cancel does to a run and what a cancel tool returns: the words
/// the two tools that cancel share.
macro_rules! canceling {
    () => {
        "A cancel cuts nothing in the middle. The run takes it wherever it stands: \
        the probes or the operation it has out run to their own end, \
        the run starts nothing more, and it ends as `aborted`. \
        So the tool cannot end what is out: the run may go on after the tool returns, \
        for as long as its operation does, and a command that never ends holds the run. \
        A cancel sent twice is one cancel, so a call made again does no harm. \
        What the run changed stays changed: the epochs before the cancel stay applied, \
        and so do the operations that ran. \
        A cancel that comes while a change is out lets the change end \
        and starts no handler that the change fires: that handler is left owed, \
        and the next apply there fires it: one of `change_set_apply`, \
        or of `plan_rehearse` in the dev VM. \
        Once the run has ended, `run_events` names that handler's item in its `ended`, under `owed`. \
        A run that ends before it takes the cancel ends as it would have, as `succeeded` among it. \
        A preview takes a cancel too, and then gives no change set. \
        Returns `run`, `machine` and `dev`, and `told`: true where the cancel was written \
        to the run, which was in flight then. \
        The tool returns once the cancel is written and does not wait for the run to end. \
        `ended` is null where the run has not ended as the tool returns, \
        and else says how it ended, as a row of `runs_list` says it: \
        `at`, `how`, `had_changes`, `kind`, `epoch`, `stood` and `by`. \
        `in_flight` is whether the run is in flight still: \
        read it with `run_events` until its `ended` is set. \
        `owed` is null where the run has not ended, and else names each item whose `on_change` \
        handlers the run leaves owed, by its path, as the `owed` of `run_events` does: \
        a run that has ended has its record read once more for it. \
        `owed_cut` says what was cut of it past 8 KiB, and is null for all of it. \
        A run that is over is told nothing, and nothing changes: \
        `told` is false, and `ended` says how the run ended, \
        or is null for a run that did not end, whose worker was killed or whose machine \
        went down while it ran. \
        A run the machine keeps no record of is a tool error, \
        and so is a `run` that is no run's name, before any machine is reached. \
        A tool error ends with `No run was told to stop.`, \
        but the one that says the run was told and how it stands was not read, \
        and the one that says the run was told and what it leaves owed was not read. \
        Arguments that do not read are refused before the tool runs, \
        in words of the protocol's library. \
        The tool runs no command of its caller's. \
        The cancel starts lusid's worker where the run is, \
        which writes the cancel on the run's road and ends: \
        it runs no plan, is no run and keeps no record of its own. \
        A second start of the worker then reads the machine's listing of its runs, \
        and for a run that has ended a third reads its record. \
        What reaching the run stages there is lusid's worker, and nothing else: \
        no plan and no secrets. "
    };
}

#[tool_router]
impl<V: DevVms> Server<V> {
    #[tool(
        name = "machines_list",
        description = concat!("List the machines of this lusid project, as `lusid.toml` declares them now. \
            Returns `machines`, the array `lusid machines list --json` prints: for each machine \
            its `id`, `plan` file, `hostname`, `arch`, `os`, and `remote`, which is how lusid reaches it \
            over SSH, or null for a machine reached on this one. Reads `lusid.toml` and nothing else. \
            Changes nothing a plan manages. \
            A list over 24 KiB is cut at a whole machine: `cut` is then `returned` and `total`, \
            how many of how many machines the list holds, and is null for a whole list. ",
            a_tool_error!()),
        annotations(read_only_hint = true),
        meta = reading()
    )]
    async fn machines_list(&self) -> Result<CallToolResult, ErrorData> {
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("machines_list", error)),
        };
        let machines = config.machines_list();
        Ok(match bound::fit(&machines, bound::MAX_LIST_BYTES) {
            Ok((machines, cut)) => {
                CallToolResult::structured(json!({ "machines": machines, "cut": cut }))
            }
            Err(error) => tool_error(
                "machines_list",
                format!("failed to encode the machines as JSON: {error}"),
            ),
        })
    }

    #[tool(
        name = "plan_tree",
        description = concat!("Show the tree a machine's plan makes: every node of the tree of atoms \
            the plan would manage on that machine, the root first. \
            Takes `machine`, the machine's id in `lusid.toml`, and `dev`, \
            true to run in the machine's dev VM in place of the machine, false where it is not given. \
            How the machine is reached is read from its entry, as `lusid preview <machine>` reads it: \
            over SSH where the entry has a `remote`, and else on this machine, \
            which must then be the machine named. \
            Returns `nodes`, in the tree's own order, from the root down, each branch before \
            what it holds: for each node its `depth`, how many branches hold it, 0 for the root, \
            and its `meta`, the `id`, `requires`, `required_by` and `handlers` the plan gives it, \
            and for an atom that several items declare its `answers_to`, \
            the ids of the other places it was declared at. \
            A `requires` entry that names an atom by its key is `{\"Key\": \"apt:curl\"}`, \
            and that atom holds the same under its `answers_to`. \
            An atom has the `atom` itself and the `epoch` it runs in, counted from 1, \
            and both are null \
            for a branch. \
            The `atom` holds its `key`, which says what the atom is on the machine, \
            as `apt:curl` or `file.mode:/etc/motd`, its `paths`, the path of each plan item \
            that declares it, as `web/nginx/conf`, and its `resource`, what the plan asks. \
            A key names one atom: a thing that several items declare is listed once, \
            under the first of them, with the path of each. \
            The `key` and the `paths` name the atom: they are the same on every run \
            of one plan, and an item added or dropped changes no other atom's. \
            The key is how lusid's event stream names the atom. \
            No node is named by its place in the tree, which is no name. \
            The run only parses: it probes nothing and runs no operation. \
            Changes nothing a plan manages. \
            ",
            reaching_for_a_run!(),
            waiting_on_a_dev_vm!(),
            a_dev_vm_that_is_not_up!(),
            "A plan error is a tool error that holds the plan file, the line and the column \
            where the error has a place in the file, and the message. \
            In the dev VM and over SSH the file is the copy on the machine. \
            A list over 24 KiB is cut at a whole node: `cut` is then `returned` and `total`, \
            how many of how many nodes the list holds, and is null for a whole list. ",
            a_tool_error!()),
        annotations(read_only_hint = false),
        meta = reading()
    )]
    async fn plan_tree(
        &self,
        Parameters(MachineArgs { machine, dev }): Parameters<MachineArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("plan_tree", error)),
        };
        let (events, result) = self.run(config, machine, dev).await;
        if let Some(vm) = result.as_ref().err().and_then(not_up) {
            return Ok(not_up_result(vm, TREE_KEYS));
        }
        if let Err(ending) = succeeded(&events, result) {
            return Ok(tool_error("plan_tree", ending));
        }
        let Some((tree, atom_epoch)) = parsed_tree(events) else {
            return Ok(tool_error(
                "plan_tree",
                "the run succeeded, and its stream lacks the tree or the epochs of its atoms",
            ));
        };
        let tree = PlanFlatTree::from(tree);
        let nodes = tree_nodes(&tree, &atom_epoch);
        Ok(match bound::fit(&nodes, bound::MAX_LIST_BYTES) {
            Ok((nodes, cut)) => {
                let result = json!({ "nodes": nodes, "cut": cut });
                debug_assert!(holds_each(&result, TREE_KEYS));
                CallToolResult::structured(with_vm(result, dev))
            }
            Err(error) => tool_error(
                "plan_tree",
                format!("failed to encode the tree as JSON: {error}"),
            ),
        })
    }

    #[tool(
        name = "plan_preview",
        description = concat!("Preview what applying a machine's plan would change: \
            the change set of the whole plan, or of a part of it, with nothing applied. \
            Takes `machine`, the machine's id in `lusid.toml`, `dev`, \
            true to run in the machine's dev VM in place of the machine, false where it is not given, \
            and `select`, the names of the part of the plan to preview, \
            as `lusid preview <machine> --select <name>` takes them: \
            each an atom's key, as `apt:curl`, or a path, as `web/nginx`. \
            The preview then covers the atoms the names name and every atom those require, \
            and probes no other. No name, or no `select`, is the whole plan. \
            A name that names nothing is a tool error, before any probe. \
            How the machine is reached is read from its entry, as `lusid preview <machine>` reads it: \
            over SSH where the entry has a `remote`, and else on this machine, \
            which must then be the machine named. \
            Returns `entries`, the change set as one list. \
            An entry whose `entry` is `atom` is what the preview found for one atom: \
            its `key` and its `paths`, which name the atom as `plan_tree` does, \
            its `resource_type`, and its `answer`, `Change`, `NoChange`, `Unknown` or `Failed`. \
            A `Change` has its `kind`, `Added`, `Removed` or `Modified`, and the `change` as \
            lusid shows it to a person, a file's write as a diff of its text. \
            Both are null for any other answer. \
            `Unknown` is an atom that cannot be probed until something it requires is applied, \
            such as a program its probe runs, or one that requires an atom whose probe failed \
            and was not probed: nothing says whether it would change, \
            and `waits_on` holds the keys of the atoms it waits on. \
            `Failed` is an atom whose probe failed, with the probe's message as `error`: \
            the preview goes on past it and answers for every other atom. \
            A result whose `counts` holds a `failed` above 0 is not whole: \
            the server keeps no such change set, so `change_set_apply` applies none, \
            and the one kept before it stays. Mend what failed, and preview again. \
            `follows_a_change` is true where an apply would probe the atom after a change \
            of an earlier epoch. The answer is then a prediction, which that change may alter. \
            `pulled_in` is true where no name of `select` names the atom, \
            which is covered because a selected atom requires it. \
            `left_offline` is what an atom wants that an apply would leave, and null for \
            an atom with nothing left: what cannot be given on a machine that is not booted, \
            and on any machine the packages an upgrade item leaves where they are, each with \
            the version it stays at and the version that waits: moving one is a person's, \
            by hand. An atom that holds one is not \
            as the plan wants it, whatever its `answer`. A handler's `left_offline` holds \
            those of its `operations` that are nothing to do on a machine that is not booted. \
            An entry whose `entry` is `handler` is a plan item whose `on_change` handlers \
            would fire: its `item`, the item's path, the `atoms` it would run for, \
            by their keys, and its `operations` as lusid shows them to a person, \
            with a newline between one and the next. \
            `owed` names the run that left the handler owed, by stopping between a change \
            and the handler, or by a handler that failed, and is null where no run did: \
            an apply of the change set fires an owed handler whether or not an atom changes, \
            and where no atom of its item would change, its `atoms` are those of its item \
            that the preview covers. \
            An entry whose `entry` is `removed` is a thing lusid made that the plan stopped naming, \
            which is there, and which an apply of the change set removes before anything else: \
            its `key`, which is of no atom of `plan_tree`, the `paths` that declared it, \
            its `resource_type`, the `kind` of the change and the `change` as lusid shows it. \
            Where the change set holds one, every atom's `follows_a_change` is true. \
            The list holds each such removal, in the order of the keys, \
            then each atom that would change, is unknown or has a probe that failed, in the order of the keys, \
            then each handler, in the order of the items' paths, \
            then each atom that would not change. \
            `digest` names the change set, as `sha256:` and 64 hex digits: \
            the digest `lusid preview <machine>` gives for the same plan and the same machine, \
            with `--dev` where `dev` is true. \
            `selection` holds the names the change set covers, and is empty for the whole plan. \
            `counts` holds how many `atoms` the change set answers for, how many `would_change`, \
            how many are `unknown`, how many `failed` their probe, how many `handlers` would fire, \
            and how many `removals` an apply would make. \
            The digest and the counts are of the whole change set, whatever was cut \
            from the list, and `covers` says so in a sentence, with what the change set covers. \
            `set_names_another_plan` is null, but where the machine's managed set, \
            the one the entry's `set` names, was last written by another plan file than this run's: \
            it then holds the `set`, the plan file it `named` and the run's own `plan`, \
            each plan file by its name in its project. \
            Two descriptions were then given one set's name, or the plan file moved. \
            Nothing is refused for it, and an apply writes its own plan file's name over the other. \
            `set_holds_unnamed` is null, but where the machine has no set of that name yet, \
            or its set holds keys that no part of the plan names any more, under the selection where `select` was given. \
            It then holds `no_set`, and six lists of such keys, each with the `paths` that declared it: \
            `forgotten`, the things lusid found or changed, which an apply drops from the set \
            and leaves on the machine as lusid last left them, \
            `waiting`, the things lusid made, which stay on the machine and in the set \
            until their type has an undo, \
            `left`, the things lusid made of a type lusid never removes, \
            a user, a group, a git checkout and a command: each is still on the machine as it is, \
            and an apply drops it from the set, so lusid tracks it no longer, \
            `named_to_forget`, the things the plan names in a plan file's `forget`, a list of keys, \
            whatever lusid did first to them: each is still on the machine as it is, \
            and an apply drops it from the set, \
            `held_by_others`, the things another managed set of the machine still holds, \
            whatever lusid did first to them, each with the `sets` that hold it by name: \
            an apply drops such a key from this set and never removes the thing, \
            and `removing`, the things lusid made whose type's undo removes them, as a file's does, \
            in the order an apply removes them: an apply with no change set asks about them once, \
            before its first epoch, and a yes or `--yes` deletes each that is there and is what lusid wrote. \
            This preview removes nothing. It probes each such thing, and its change set holds \
            the removal of each that is there, as a `removed` entry: `change_set_apply` then deletes \
            those, on the yes to its ask, which lists them. One of `removing` that is in no entry \
            is not deleted: it is gone already, and an apply only drops its key, or it is in `would_be_left`. \
            `would_be_left` lists each thing of `removing` that is there and is not lusid's to remove, \
            which an apply leaves as it is, with its `paths` and `why`: `not-as-written`, as a file a person edited, \
            `key-file-not-as-written`, as an apt repository whose key file a person replaced, \
            `nothing-recorded`, where the set holds nothing to tell by, as of a file an older lusid recorded, \
            which stays on the machine until a person deletes it, \
            `not-empty`, of a directory that holds anything the same apply does not remove, which stays with all it holds, \
            `not-a-directory`, where what is at a directory's path is a link or anything else, \
            or `shipped`, of a flatpak remote a package ships. \
            A dropped secret's file is held to the same rule: it is deleted where it is still the secret lusid wrote. \
            Tell the operator each: lusid stops tracking it. \
            One more `why`, `in-use`, is of a flatpak remote an application or a runtime is still installed from: \
            an apply keeps it on the machine and in the set, and removes it once nothing comes from it. \
            It is cut as the lists above, with `would_be_left_cut`. \
            Each list is cut at a whole key to 1 KiB, and `forgotten_cut`, `waiting_cut`, \
            `left_cut`, `named_to_forget_cut`, `held_by_others_cut` or `removing_cut` then says how many of how many it holds. A preview of a part lists only keys recorded under its selection. \
            The run is a preview: it probes every atom of every epoch and runs no operation. \
            A probe reads the machine, and the probe of a `@resource/command` atom runs \
            the command the plan gives it as `is_installed`. \
            The probe of a `@resource/pacman-upgrade` atom fetches pacman's databases into a directory \
            of lusid's own, under `sudo`, and leaves the machine's own as they were. \
            With `select`, the atoms the preview covers are the only ones it probes. \
            The run asks for no approval, and this tool can give none. \
            Where `sudo` on the machine asks for a password, which no tool gives, \
            the tool returns a tool error as the run asks, and does not wait: \
            the error names the run and the command a person runs on a terminal to give it, \
            and no change set is kept of that run. \
            Changes nothing a plan manages. \
            The server keeps the change set, the newest for the machine and for its dev VM each, \
            for as long as it runs: it is the one `change_set_apply` applies, named by its `digest`. \
            ",
            reaching_for_a_run!(),
            waiting_on_a_dev_vm!(),
            a_dev_vm_that_is_not_up!(),
            "No change set is kept of a call whose VM was not up. \
            A file's diff holds the text the file has on the machine and the text the plan \
            would write. A file whose contents are a secret is shown by its length alone. \
            A run that failed any other way is a tool error that holds the message, \
            as a plan error with its place in the plan file. \
            A text that is over 4 KiB as a JSON string, a `change`, an `error` or an `operations`, \
            is cut to its first 4 KiB, \
            and the entry's `shortened` then holds its `field` and its whole length in `bytes`. \
            A list over 24 KiB is cut at a whole entry: `cut` is then `returned` and `total`, \
            how many of how many entries the list holds, and is null for a whole list. ",
            a_tool_error!()),
        annotations(read_only_hint = false),
        meta = reading()
    )]
    async fn plan_preview(
        &self,
        Parameters(PreviewArgs {
            machine,
            dev,
            select,
        }): Parameters<PreviewArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let selection = match selection_named(select) {
            Ok(selection) => selection,
            Err(error) => return Ok(tool_error("plan_preview", error)),
        };
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("plan_preview", error)),
        };
        let ran = self.preview_run(config, machine.clone(), dev, selection);
        let (events, result) = match ran.await {
            Ran::ToItsEnd(events, result) => (events, result),
            Ran::AtThePasswordSAsk(run) => {
                return Ok(waits_for_the_password("plan_preview", &machine, dev, &run));
            }
        };
        if let Some(vm) = result.as_ref().err().and_then(not_up) {
            return Ok(not_up_result(vm, PREVIEW_KEYS));
        }
        // A preview that went on past a failed probe ended as failed, and
        // sent its change set all the same: the tool returns it.
        // Both say so, the final event and the worker's exit, as for a run
        // that succeeded.
        let exited_1 = matches!(&result, Err(error) if error.exit_code() == 1);
        let probes_failed = went_on_past_failed_probes(&events) && exited_1;
        if !probes_failed && let Err(ending) = succeeded(&events, result) {
            return Ok(tool_error("plan_preview", ending));
        }
        let another = events.iter().find_map(|event| match event {
            AppUpdate::SetNamesAnotherPlan(another) => Some(another.clone()),
            _ => None,
        });
        let unnamed = events.iter().find_map(|event| match event {
            AppUpdate::SetHoldsUnnamed(unnamed) => Some(UnnamedShown::of(unnamed)),
            _ => None,
        });
        // What an apply would leave, of what the set gives to remove.
        let left: Vec<serde_json::Value> = events
            .iter()
            .filter_map(|event| match event {
                AppUpdate::Removal(Removal {
                    key,
                    paths,
                    came: RemovalCame::Left { why, .. },
                }) => Some(json!({
                    "key": key,
                    "paths": paths,
                    "why": runs::why_left_word(*why),
                })),
                AppUpdate::Removal(Removal {
                    key,
                    paths,
                    came: RemovalCame::InUse {},
                }) => Some(json!({
                    "key": key,
                    "paths": paths,
                    "why": "in-use",
                })),
                _ => None,
            })
            .collect();
        // What the keys take comes out of the list's room, so the result
        // is as long as it was at most.
        let fitted = bound::fit(&left, UNNAMED_LIST_BYTES)
            .and_then(|fitted| Ok((serde_json::to_string(&(&unnamed, &fitted))?.len(), fitted)));
        let (unnamed_bytes, (would_be_left, would_be_left_cut)) = match fitted {
            Ok(fitted) => fitted,
            Err(error) => {
                let error = format!("failed to encode what the set holds as JSON: {error}");
                return Ok(tool_error("plan_preview", error));
            }
        };
        let change_set = match previewed(events) {
            Ok(change_set) => change_set,
            Err(error) => return Ok(tool_error("plan_preview", error)),
        };
        // What `change_set_apply` may apply to this machine from here on.
        // A change set that holds a failed probe approves no run, so the
        // one kept before it stays.
        if !probes_failed {
            self.previewed().keep(&machine, dev, change_set.clone());
        }
        let counts = counts(&change_set);
        let entries = preview_entries(&change_set);
        Ok(
            match bound::fit(&entries, bound::MAX_LIST_BYTES - unnamed_bytes) {
                Ok((entries, cut)) => {
                    let result = json!({
                        "entries": entries,
                        "cut": cut,
                        "digest": change_set.digest(),
                        "selection": change_set.selection(),
                        "counts": counts,
                        "covers": covers(&change_set),
                        "set_names_another_plan": another,
                        "set_holds_unnamed": unnamed,
                        "would_be_left": would_be_left,
                        "would_be_left_cut": would_be_left_cut,
                    });
                    debug_assert!(holds_each(&result, PREVIEW_KEYS));
                    CallToolResult::structured(with_vm(result, dev))
                }
                Err(error) => tool_error(
                    "plan_preview",
                    format!("failed to encode the change set as JSON: {error}"),
                ),
            },
        )
    }

    #[tool(
        name = "change_set_apply",
        description = concat!(
            "Apply one approved change set to one machine: the change set this session's \
            `plan_preview` returned for that machine, named by its digest. \
            Changes what a plan manages: this is a writing tool. \
            Takes `machine`, the machine's id in `lusid.toml`, `dev`, \
            true to apply in the machine's dev VM in place of the machine, false where it is not given, \
            and `change_set`, the `digest` the newest `plan_preview` of this session returned \
            for that machine, called with the same `dev`. \
            The server keeps that change set itself and applies no other: \
            a call that names a digest the server does not keep for the machine is a tool error, \
            and no run starts. Preview again where a later preview of the machine, \
            one that succeeded, took its place, \
            and where the server was started since. \
            A person is asked on every call, in the dev VM too, and no run starts without their yes. \
            The client asks before the call, where it knows this tool's \
            `anthropic/requiresUserInteraction`. \
            The server asks for itself as well, whatever the client did: \
            it answers the call with the protocol's `input_required`, which holds a form. \
            The form says what the yes is to: the machine and how it is reached, the digest, \
            how many atoms would change and how many handlers would fire, \
            and the key of each atom that would change, the first 4 KiB of them where there are more, \
            then the path of each item whose handlers an earlier run left owed and the apply would fire, \
            with that run, the first 4 KiB of them. \
            The client shows the form to a person and sends the call again with the answer. \
            Only a form accepted with `apply` set to true is a yes, and it is good for that one call. \
            A no, a form that was dismissed, an answer to no ask the server has open, \
            an answer that comes once the machine's entry is reached another way than the ask said, \
            and a client on a revision of the protocol before 2026-07-28 are each a tool error, \
            and no run starts. A client on 2026-07-28 or later that declares no elicitation \
            in form mode gets the protocol's error for a missing capability, `-32021`, \
            and no run starts. So a person may be asked twice for one call. \
            Returns `run`, the name of the run that started, as `run_events` takes it, \
            with the `machine`, `dev` and `change_set` it was started for. \
            The tool returns once the run has said its name and does not wait for it: \
            the run is its worker's own, and goes on when this call, this session \
            and the server have gone. Read it with `run_events`, from its start to its `ended`. \
            The run applies exactly the change set. \
            It stops before any change that is not in it, as failed with the kind `not-as-approved`, \
            and `run_events` then holds each difference. \
            Nobody watches the run, so an atom the preview called `Unknown` \
            that turns out to change ends it as `needs-approval`, with nothing of that atom applied. \
            After either, preview again and apply that change set. \
            Where the change set holds a removal, a `removed` entry of `plan_preview`, the ask lists it, \
            and the run deletes that thing before anything else, with no ask of its own. \
            Where what the run would remove is not what the change set holds, it stops before it removes \
            or changes anything, as `not-as-approved` at epoch 1, each difference a `Removal`, \
            a `NoRemoval` or an `OtherRemoval` of the thing's key. \
            One apply runs on a machine at a time: a second is a tool error \
            that names the run in flight. \
            A call that brings a yes waits its turn behind another call's worker, with no bound of time. \
            A call its client canceled as it waits, on its dev VM or on its turn, starts no run, \
            and its yes is spent. A cancel is read until the call's turn comes: \
            one that comes while the run is being started, or once it has said its name, changes nothing. \
            `run_cancel` stops a run on the machine, and `dev_run_cancel` one in its dev VM. \
            The tool runs no command of its caller's: what runs is what the plan declares. \
            How the machine is reached is read from its entry, as `lusid apply <machine>` reads it: \
            over SSH where the entry has a `remote`, and else on this machine, \
            which must then be the machine named. ",
            reaching_for_a_run!(),
            waiting_on_a_dev_vm!(),
            "With `dev` set to true the tool waits so before it asks, \
            so that nobody is asked about a VM that is not up: \
            a VM that is not ready by then is a tool error that says it is booting, \
            or waits for its boot, and to call again. Nobody is asked, and no run starts. \
            The call that brings a yes waits the same, and a VM that is not ready then \
            is a tool error too. \
            The change set goes where the worker reads it: on this machine into lusid's cache \
            directory, as a file only this user reads, which is removed once the run is over \
            or as the server ends, \
            and in the dev VM and over SSH into the run's own directory. ",
            a_tool_error!()
        ),
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false
        ),
        meta = writing_and_asks_a_person()
    )]
    async fn change_set_apply(
        &self,
        Parameters(call): Parameters<ApplyArgs>,
        RequestState(state): RequestState,
        InputResponses(responses): InputResponses,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let revision = context.protocol_version();
        let capabilities = context.client_capabilities();
        let outcome = match state {
            // A call that answers no ask is asked, whatever it holds: an
            // answer that came with no ask before it counts for nothing.
            None => {
                let asked = self.ask(&call, revision.as_ref(), capabilities.as_ref());
                asked.await.map(Into::into)
            }
            Some(state) => self
                .answered(&call, &state, responses.as_ref(), &context.ct)
                .await
                .map(Into::into),
        };
        outcome.or_else(NoRun::answer)
    }

    #[tool(
        name = "plan_rehearse",
        description = concat!("Rehearse a machine's plan: apply it in the machine's dev VM, \
            the VM lusid keeps for the machine on this machine, with nobody asked. \
            Changes what a plan manages: this is a writing tool. \
            The apply changes the machine's dev VM and nothing else: \
            the machine itself is never reached, and no argument of this tool picks a way in. \
            Takes `machine`, the machine's id in `lusid.toml`, \
            and `select`, the names of the part of the plan to apply, \
            as `lusid apply <machine> --select <name>` takes them: \
            each an atom's key, as `apt:curl`, or a path, as `web/nginx`. \
            The run then covers the atoms the names name and every atom those require, \
            and probes and changes no other. No name, or no `select`, is the whole plan. \
            Nobody is asked: each epoch is approved as it comes, \
            as `lusid apply <machine> --dev --yes` approves it. \
            The run is held to no change set: it applies what the plan asks of the VM as it finds it. \
            Where the plan stopped naming a file lusid made in the VM, the run deletes that file there, unasked too, \
            where it is still what lusid wrote, and leaves any other, \
            before anything else: its `SetHoldsUnnamed` entry lists the key under `removing`, and a `Removal` entry says what came of it. \
            Returns `run`, the name of the run that started, with the `machine` and the `select` \
            it was started for, and `vm`, which is then `up`. \
            The tool returns once the run has said its name and does not wait for it: \
            the run is its worker's own, and goes on when this call, this session \
            and the server have gone. Read it with `run_events`, with `dev` set to true, \
            from its start to its `ended`. \
            ",
            waiting_on_a_dev_vm!(),
            "Where the VM is not ready within the wait, the tool returns `run` as null and `vm` \
            as `booting`, or as `waiting` where its boot has not begun \
            since another VM of the session is booting: no run was started. \
            That is a result, and no tool error. Call again until `vm` is `up`. \
            The same wait bounds the call's turn to start behind another call's worker: \
            where the VM is ready and the turn does not come within it, \
            the tool returns `run` as null and `vm` as `up`, and no run was started. Call again. \
            A call its client canceled as it waits, on its VM or on its turn, starts no run, \
            and the boot goes on. A cancel is read until the call's turn comes: \
            one that comes while the run is being started, or once it has said its name, changes nothing. \
            `dev_run_cancel` stops a run. \
            The run copies into the VM the worker, and into a directory of the run's own \
            the plan's secrets where it has any. \
            The secrets go with the VM's own key, which reads them. \
            For an entry with a `remote` it copies into that directory the plan directory \
            and what the plan reads of the project outside it too, \
            and the run refuses a `linked` item, whose link would lead into that copy. \
            The VM of an entry with no `remote` mounts the project read-only, \
            at the path it has on this machine, and the run reads it there: \
            a `linked` item holds, and a plan that reads a file \
            a symlink leads to outside the project is a tool error. \
            The run removes its directory at its end, and the worker stays. \
            The VM is left running. \
            A command the plan declares runs in the VM, with the VM's network and those secrets: \
            what it reaches from there is the plan's own to answer for. \
            One apply runs in a VM at a time: a second is a tool error that names the run in flight. \
            A machine `lusid.toml` does not hold, a text that is no name of a selection, \
            a plan whose `..` follows a symlink, with the error a check gives, \
            and a secrets directory whose `..` follows one are each a tool error, \
            before any VM is booted. \
            Every tool error the tool makes itself ends with `No run was started.` \
            Arguments that do not read are refused before the tool runs, in words of the protocol's library. \
            The tool runs no command of its caller's: what runs is what the plan declares. ",
            a_tool_error!()),
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false
        ),
        meta = writing()
    )]
    async fn plan_rehearse(
        &self,
        Parameters(call): Parameters<RehearseArgs>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        Ok(self.rehearsed(call, &context.ct).await)
    }

    #[tool(
        name = "run_cancel",
        description = concat!(
            "Cancel one run of a machine that is in flight, by its name: tell it to stop. \
            Changes what a plan manages: this is a writing tool. \
            Takes `machine`, the machine's id in `lusid.toml`, and `run`, the run's name, \
            as the tool that started it and `runs_list` give it. \
            It takes no `dev`: this tool reaches the machine itself, \
            and `dev_run_cancel` cancels a run in a machine's dev VM. \
            A person is asked on every call, and no run is told to stop without their yes. \
            The client asks before the call, where it knows this tool's \
            `anthropic/requiresUserInteraction`. \
            The server asks for itself as well, whatever the client did: \
            it answers the call with the protocol's `input_required`, which holds a form. \
            The form names the run and the machine, says how the machine is reached, \
            and says what a cancel leaves. \
            The client shows the form to a person and sends the call again with the answer. \
            Only a form accepted with `cancel` set to true is a yes, and it is good for that one call. \
            A no, a form that was dismissed, an answer to no ask the server has open, \
            an answer that comes once the machine's entry is reached another way than the ask said, \
            and a client on a revision of the protocol before 2026-07-28 are each a tool error, \
            and no run is told to stop. A client on 2026-07-28 or later that declares no elicitation \
            in form mode gets the protocol's error for a missing capability, `-32021`, \
            and no run is told to stop. So a person may be asked twice for one call. \
            The server does not look for the run before it asks. ",
            canceling!(),
            "How the machine is reached is read from its entry, as `lusid runs <machine>` reads it: \
            over SSH where the entry has a `remote`, and else on this machine, \
            which must then be the machine named. \
            On this machine, each start writes lusid's worker into lusid's cache directory here. \
            Over SSH, it connects to the machine and puts the worker under /var/lib/lusid there, \
            with sudo for a user other than root, and sets whose that directory and \
            lusid's stage in it are. \
            A host key seen for the first time is added to ~/.ssh/known_hosts here. \
            The runs are those of the user the worker runs as, and of no other user: \
            root's over SSH, and on this machine those of the user lusid runs as. ",
            a_tool_error!()
        ),
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true
        ),
        meta = writing_and_asks_a_person()
    )]
    async fn run_cancel(
        &self,
        Parameters(call): Parameters<CancelArgs>,
        RequestState(state): RequestState,
        InputResponses(responses): InputResponses,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let outcome = match state {
            // A call that answers no ask is asked, whatever it holds.
            None => self.ask_to_cancel(&call, &context).await.map(Into::into),
            Some(state) => self
                .answered_to_cancel(&call, &state, responses.as_ref())
                .await
                .map(|canceled| CallToolResult::structured(json!(canceled)).into()),
        };
        outcome.or_else(|error| {
            let message = error.text();
            match error {
                NoCancel::CannotAsk(why) => why.refusal("run_cancel", message).map(Into::into),
                _ => Ok(tool_error("run_cancel", message).into()),
            }
        })
    }

    #[tool(
        name = "dev_run_cancel",
        description = concat!(
            "Cancel one run in a machine's dev VM that is in flight, by its name: \
            tell it to stop, with nobody asked. \
            Changes what a plan manages: this is a writing tool. \
            The cancel reaches the machine's dev VM, the VM lusid keeps for the machine \
            on this machine, and nothing else: the machine itself is never reached, \
            and no argument of this tool picks a way in. \
            Takes `machine`, the machine's id in `lusid.toml`, and `run`, the run's name, \
            as `plan_rehearse` and `runs_list` with `dev` set to true give it. \
            `run_cancel` cancels a run on a machine itself, and asks a person. ",
            canceling!(),
            waiting_on_a_dev_vm!(),
            "A VM that is not ready within the wait is a tool error that says it is booting, \
            or waits for its boot, and to call again. Each start of the worker waits so: \
            where the cancel was written and a later start finds the VM not ready, \
            the tool error is the one that says the run was told. \
            The worker is copied into the VM, and the VM is left running. \
            A VM that was made for the call holds no run, so the call is then a tool error. \
            The runs are those of the VM's own user. ",
            a_tool_error!()
        ),
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true
        ),
        meta = writing()
    )]
    async fn dev_run_cancel(
        &self,
        Parameters(call): Parameters<CancelArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        Ok(match self.cancel_in_the_dev_vm(&call).await {
            Ok(canceled) => CallToolResult::structured(json!(canceled)),
            Err(error) => tool_error("dev_run_cancel", error.text()),
        })
    }

    #[tool(
        name = "runs_list",
        description = concat!(
            "List the runs a machine keeps a record of, newest first: the history of what lusid \
            ran there, as `lusid runs <machine>` lists it. \
            Takes `machine`, the machine's id in `lusid.toml`, `dev`, \
            true to read the records of the machine's dev VM in place of the machine's, \
            false where it is not given, and `before`, the cursor: a run's name, \
            for the runs that began before that run, and not given for the list from the newest. \
            Returns `runs`: for each run its `run`, the name `run_events` takes, \
            its `kind`, `apply`, `preview` or `parse`, `began`, when it began, in UTC, \
            its `plan` file, by its place in the project, its `selection`, \
            the names of the part of the plan it covered, empty for the whole plan, \
            and `change_set`, the digest of the change set an apply was held to, or null. \
            `ended` is null for a run that has not ended. Else it holds `at`, when the run ended, \
            and `how`: `succeeded`, `failed`, `aborted` or `needs-approval`. \
            A run that succeeded has `had_changes`, whether it changed anything, \
            which is false for every preview and parse. \
            A run that failed has the `kind` of its error, as `plan`, `probe`, `operation` \
            or `not-as-approved`. \
            A run that was aborted, needs approval or is not as approved has the `epoch` \
            it stopped at, counted from 1. \
            A run that was aborted has `stood`, where it stood: \
            `before its probes`, `at its ask` or `before its operation 1.0` of its epoch, \
            the operation named as an entry of `run_events` names one, \
            or, for a run stopped before its first epoch, a longer form that begins \
            `before its probes, ` and says it stood at the password's ask or in its removals. \
            It has `by` too, what stopped it: `no`, a front end said no to its ask, \
            `not-an-answer`, a front end wrote a line that is no answer to its ask, \
            `cancel`, a cancel named it, or `signal`, a signal to its worker. \
            Each of these is null where it does not apply. \
            A row holds no message and no difference: `run_events` returns both for one run, \
            in its `ended`. \
            `in_flight` is true for a run that has not ended and whose worker still holds \
            its record. A run with no `ended` that is not in flight did not end: \
            its worker was killed, its machine went down while it ran, or it could not write \
            its record to the end. \
            `unread` is null for a record that reads. Else it says why the record does not, \
            as one another version of lusid wrote, and `began`, `plan`, `change_set` and `ended` \
            are null. \
            A machine keeps the newest 100 runs of each kind. ",
            reaching_to_read!(),
            waiting_on_a_dev_vm!(),
            a_dev_vm_that_is_not_up!(),
            "A `plan` or an `unread` over 4 KiB as a JSON string is cut to its first 4 KiB, \
            and the row's `shortened` then holds its `field` and its whole length in `bytes`. \
            A `selection` over 4 KiB is left out whole, and `shortened` says so the same way. \
            A list over 24 KiB is cut at a whole run: `cut` is then `returned` and `total`, \
            how many of how many runs the list holds of those before the cursor, the newest first, \
            and is null for a whole list. \
            `next` is then the cursor to ask for the rest with, the last run the list holds: \
            ask again with `before` set to `next`, until `cut` is null, where `next` is null too. \
            Asked so to the end, the tool gives every run the machine kept throughout, \
            none missing and none twice. A run that begins between two calls is newer than \
            every `next` given before it, so it shifts nothing and is in none of the later lists: \
            ask again with no `before` to read it. \
            A `before` need not name a run the machine still keeps, \
            and one that is no run's name is a tool error, before any machine is reached. ",
            a_tool_error!()
        ),
        annotations(read_only_hint = false),
        meta = reading()
    )]
    async fn runs_list(
        &self,
        Parameters(RunsListArgs {
            machine,
            dev,
            before,
        }): Parameters<RunsListArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        // The cursor is read as a run's name before any machine is reached.
        let before: Option<RunName> = match before.map(|before| before.parse()).transpose() {
            Ok(before) => before,
            Err(error) => return Ok(tool_error("runs_list", error)),
        };
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("runs_list", error)),
        };
        let mut written = Vec::new();
        let renderer = Renderer::<tokio::io::Sink>::Kept(&mut written);
        let read = self.read(config, machine.clone(), dev, Read::List, renderer);
        if let Err(error) = read.await {
            return Ok(match not_up(&error) {
                Some(vm) => not_up_result(vm, LIST_KEYS),
                None => tool_error("runs_list", not_read(&machine, &error)),
            });
        }
        let listing = match runs_listing(&written) {
            Ok(listing) => listing,
            Err(error) => return Ok(tool_error("runs_list", not_read(&machine, &error))),
        };
        Ok(
            match runs_listed(&listing, before.as_ref(), bound::MAX_LIST_BYTES) {
                Ok(listed) => {
                    debug_assert!(holds_each(&listed, LIST_KEYS));
                    CallToolResult::structured(with_vm(listed, dev))
                }
                Err(error) => tool_error(
                    "runs_list",
                    format!("failed to encode the runs as JSON: {error}"),
                ),
            },
        )
    }

    #[tool(
        name = "run_events",
        description = concat!(
            "Read the events of one run of a machine from its record, from a cursor on: \
            what the run did and how it ended, for a run that is over and for one in flight. \
            Takes `machine`, the machine's id in `lusid.toml`, `dev`, \
            true to read the records of the machine's dev VM in place of the machine's, \
            false where it is not given, `run`, the run's name as `runs_list` gives it, \
            and `from`, the cursor: the sequence number of the first event to return, \
            0 where it is not given, which is the run from its start. \
            Returns `events`, the events from the cursor on that fit the bound, in the run's order, \
            and `next`, the cursor to ask from next: one past the last event returned. \
            The tool never waits on the run: for a run in flight it returns what the record \
            holds now, and a later call from `next` returns what the run wrote meanwhile, \
            which may be nothing. \
            The server starts one worker at a time, so a call does wait while another call \
            of this session has a run or a read going. \
            `ended` is null while the record holds no final event: \
            the run is in flight, or it did not end, and `runs_list` says which. \
            Else it says how the run ended, whatever was cut from the list: \
            `seq`, the sequence number of its final event, `at`, when it ended, \
            and `how`, `succeeded`, `failed`, `aborted` or `needs-approval`. \
            A run that succeeded has `had_changes`. \
            A run that failed has the `kind` of its error and its `message`, \
            with a plan error's place in the plan file or a failed probe's atom before it. \
            A run that was aborted, needs approval or is not as approved has the `epoch` \
            it stopped at, counted from 1. \
            A run that was aborted has `stood` and `by`, as a row of `runs_list` has them: \
            where it stood, and what stopped it. \
            A run that needs approval has its `ask`: `epoch`, an epoch's own ask that nobody \
            answered, or `unknown`, a change the preview could not know. \
            `differences` holds what a run held to a change set found other than was approved, \
            for a run that is not as approved and for an `unknown` ask: \
            for each its `atom`, by its key, its `difference`, `Change`, `NoChange`, `OtherChange`, \
            `OtherUpgrade`, `WasUnknown` or `Handlers`, and `predicted`, whether the difference \
            is a prediction's, null where the difference has no such mark. \
            An upgrade that is not as approved, `OtherUpgrade`, is one entry for each package \
            that is not as approved: its `package`, and under `approved` and `found` what the \
            approved upgrade and the upgrade the run found name for it, `from`, the version \
            installed, null for a package the upgrade adds, `to`, the version to install, \
            and `left`, true for a package the upgrade leaves at `from` while `to` waits. \
            `approved` is null for a package that waits now and was not approved, and `found` \
            for one that waits no longer. An upgrade's entries stand after every other \
            difference's. \
            A difference of no prediction means the machine or the plan \
            changed since the preview. A `Handlers` difference has the `item` whose \
            `on_change` the atom fires where no approval covers it: the change set does not \
            hold it for that atom as it would fire, and no yes to an ask covered the atom's change. \
            `owed` names each item of the run's plan file whose `on_change` handlers the run \
            leaves owed, by its path: each item a `HandlersCarriedIn` or a `HandlersOwed` entry \
            names, less each a later `HandlersSettled` or `HandlersDropped` entry names, \
            of the whole record, whatever the cursor. \
            A record with no final event has no `ended`: what a run that did not end leaves owed \
            is read from those four entries, from the record's start. \
            Each key of `ended` is null, or an empty list, where it does not apply. \
            The run has no more events once `ended` is set and `cut` is null. \
            `waits` is null, but for a run whose record ends on the ask for the password `sudo` wants: \
            it then holds `for`, which is `sudo-password`, `attach`, the command a person runs \
            on a terminal to attach to the run and type the password, and `within`, how long \
            the run waits for that before it ends as `needs-approval`. No tool gives a password. \
            An entry of `events` holds its `seq`, its sequence number, `at`, when it was written, \
            and `event`, the event's name in lusid's event stream, with what is worth reading of it. \
            An atom is named by its key, under `atom`, as `plan_tree` names it. \
            An operation is named under `operation` as `0.1`: its epoch of operations and its place \
            in it. An `epoch` is a resource epoch, counted from 1. \
            `ResourceChangesNode` holds the `kind` and the `change` of an atom that would change, \
            as `plan_preview` shows them, and null for both where it is as the plan wants it. \
            `OperationsApplyEpochAdded` holds the `operations` an epoch runs, a line for each: \
            its name, then the operation as lusid shows it to a person. \
            `ResourceLeftOffline` holds under `left` what an atom wants that the run leaves, \
            since the machine is not booted or since an upgrade leaves the packages it names, \
            and `OperationsLeftOffline` the `on_change` `operations` an epoch starts none of, \
            since the machine is not booted. \
            `UnknownsAppliedOffline` holds the `atoms` an epoch changes with no approval, \
            since the machine is not booted and the preview could not know those changes. \
            `OperationApplyComplete` holds the `error` of an operation that failed, or null. \
            `HandlersOwed` holds the `items` whose `on_change` handlers came to be owed, \
            and `HandlersSettled` the `items` that are settled, each by its path. \
            `HandlersCarriedIn` holds what an apply carried in from the apply before it: \
            the `items` of its own plan file that were left owed, each with the `run` that left it, \
            those `of_other_plans`, each with its `plan` file, and under `not_read` the `run` \
            whose record it could not read for them, with `why`, or null. \
            `HandlersDropped` holds the `items` it carried in and drops, each with `why`: \
            `ItemGone`, `NoOnChange` or `NoAtom`. \
            `LockWritten` says that a preview that writes its machine's lock read the lock \
            off the machine: `no_instant` lists each source of apt's it holds at no instant, \
            and `in_no_index` each package it does not hold. No tool here starts such a run. \
            `VersionList` says that the run read a package manager's version list, \
            every installed package with its version: its `manager`, `apt`, `pacman`, `brew` or `winget`, \
            whether it was `taken` `before` the run's first package change or `after` its last, \
            and `packages_total`, how many packages it holds. The list itself is left out, \
            and the run's record holds it. \
            `SetNamesAnotherPlan` says that the machine's managed set `set` was last written \
            by the plan file `named`, another than the run's own `plan`: \
            two descriptions were given one set's name, or the plan file moved. \
            A run sends it once, before its first probe, and is refused nothing for it. \
            `SetHoldsUnnamed` says what the machine's managed set holds that no part of the plan \
            names any more, once, before the first probe: `no_set` where the machine has no set yet, \
            the keys `forgotten`, things lusid found or changed, which an apply has dropped from \
            the set and left on the machine and a preview only lists, \
            the keys `waiting`, things lusid made, which stay in the set until their type has an undo, \
            the keys `left`, things lusid made of a type lusid never removes, as a user, \
            which are still on the machine and which an apply has dropped from the set, so lusid tracks them no longer, \
            the keys `named_to_forget`, things the plan names in a plan file's `forget`, \
            which are still on the machine and which an apply has dropped from the set, \
            the keys `held_by_others`, things another managed set of the machine still holds, \
            each with the `sets` that hold it by name, which an apply has dropped from this set and never removes, \
            and the keys `removing`, things lusid made that an apply removes, in that order. \
            Each key is with the `paths` that declared it, and each list is cut at a whole key to 1 KiB, \
            with `forgotten_cut`, `waiting_cut`, `left_cut`, `named_to_forget_cut`, `held_by_others_cut` or `removing_cut` saying how many of how many it holds. \
            An apply with no change set asks about its removals once, before its first epoch: \
            an `EpochReady` whose `ask` is `removals`, \
            with `atoms_total` the removals it read and `atoms_changed` those that delete something. \
            An apply held to a change set asks nothing and makes the removals its change set holds. \
            A preview's `ChangeSet` entry counts them under `removals`. \
            Their operations are an `OperationsApplyEpochAdded` of the `phase` `removal`. \
            `Removal` says what came of one, with its `key`, its `paths` and `came`: `removed`, \
            `nothing-there`, where the set named a thing that was not there and only dropped the key, \
            `held-by-others`, where another set came to hold the key, named in `sets`, and the thing was left, \
            or `left`, where the thing is there and is not lusid's to remove, so it stays as it is and only the key was dropped: \
            `why` is `not-as-written`, `key-file-not-as-written` of an apt repository whose key file is not, `nothing-recorded` where the set holds nothing to tell by, as of a file an older lusid recorded, \
            `not-empty` of a directory that holds something, `not-a-directory` where what is at a directory's path is none, \
            or `shipped` of a flatpak remote a package ships. \
            A preview says `would-be-left` of such a thing, and its change set holds no removal of it. \
            `in-use` is of a thing something installed still comes from, as a runtime from a flatpak remote: \
            it stays on the machine and in the set, and an apply removes it once nothing comes from it. \
            A run that ended as failed with the kind `removal` could not read or remove the thing its message names. \
            No result of this tool holds what an operation printed: an `OperationOutput` entry \
            stands for each chunk of output from its `seq` through its `through`, and holds how many \
            `chunks` and `bytes` the operation wrote on `stdout` and on `stderr`, and none of them. \
            `operation_output` returns the output itself: call it with the entry's `operation`, \
            and with its `seq` as `from`. \
            An event that holds a tree is an entry that counts it: `ResourceParams` its \
            `items_total`, `ResourcesNode` its `atoms_total`, and `plan_tree` returns a plan's tree. \
            A count's key ends in `_total`, or says what it counts of them, as `atoms_changed`. \
            A preview's `ChangeSet` is its `digest`, its `counts` and its `selection`. \
            `TooLong` stands for an event whose entry is over 8 KiB by itself: \
            `of` is the event's name and `bytes` its entry's length. \
            Every event of the record from the cursor on stands in one entry, and in no other. \
            A run with no record is a tool error, and so is a text that is no run's name, \
            before any machine is reached, a record another version of lusid wrote, \
            and a `from` past what the record holds. ",
            reaching_to_read!(),
            waiting_on_a_dev_vm!(),
            a_dev_vm_that_is_not_up!(),
            "A text that is over 4 KiB as a JSON string, a `change`, a `state`, an `operations`, \
            an `error` or the `message`, is cut to its first 4 KiB, \
            and the `shortened` beside it then holds its `field` and its whole length in `bytes`. \
            The `differences` and the `owed` are at most 8 KiB together, the differences first, \
            each cut at a whole item: `differences_cut` or `owed_cut` is then `returned` and `total`, \
            and is null for all of them. \
            The `events` and `ended` are at most 24 KiB together, and a call makes entries of \
            no more of the record than 96 KiB of its lines from the cursor. \
            So a list ends at a whole entry where it is full, or where those lines end, \
            which may be in the middle of an operation's output: \
            the first entry of the next result then carries that output on. \
            `cut` is null where the list goes to the record's end. \
            Else it is `returned`, how many entries the list holds, and `lines_left`, \
            how many lines the record holds from `next` on. Ask again from `next` for the rest. ",
            a_tool_error!()
        ),
        annotations(read_only_hint = false),
        meta = reading()
    )]
    async fn run_events(
        &self,
        Parameters(RunEventsArgs {
            machine,
            dev,
            run,
            from,
        }): Parameters<RunEventsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        // A run's name is read as one before any machine is reached, and
        // the worker builds a record's path from nothing else.
        let run: RunName = match run.parse() {
            Ok(run) => run,
            Err(error) => return Ok(tool_error("run_events", error)),
        };
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("run_events", error)),
        };
        let refused = |error: AppError| match (not_up(&error), error) {
            (Some(vm), _) => not_up_result(vm, EVENTS_KEYS),
            (None, error @ AppError::NoRecord { .. }) => tool_error("run_events", error),
            (None, error) => tool_error("run_events", not_read(&machine, &error)),
        };
        let mut events = runs::Events::from_cursor(run.clone(), from);
        if let Err(error) = self.read_part(&config, &machine, dev, &mut events).await {
            return Ok(refused(error));
        }
        Ok(
            match events.result(&machine_as_runs_takes_it(&machine, dev)) {
                Ok(result) => {
                    debug_assert!(holds_each(&result, EVENTS_KEYS));
                    CallToolResult::structured(with_vm(result, dev))
                }
                Err(error) => tool_error("run_events", error),
            },
        )
    }

    #[tool(
        name = "operation_output",
        description = concat!(
            "Read what one operation of a run printed, on its stdout and on its stderr, \
            from the run's record: for any operation, failed or not, of a run that is over \
            or in flight. \
            Takes `machine`, the machine's id in `lusid.toml`, `dev`, \
            true to read the records of the machine's dev VM in place of the machine's, \
            false where it is not given, `run`, the run's name as `runs_list` gives it, \
            `operation`, the operation as an entry of `run_events` names it, as `0.1`, \
            `from`, the place to read from, a sequence number of the record, \
            0 where it is not given, and `matching`, a text to match the output by. \
            Read an output from the `seq` of its `OperationOutput` entry of `run_events`: \
            a read from 0 passes over every line of the record before it. \
            Returns `output`, what the record holds of the operation's two outputs from that \
            place on, in the order written, and `next`, the place to ask from next. \
            An entry of `output` has its `part`. \
            A `text` entry holds under `text` what the operation wrote on its `stream`, \
            `stdout` or `stderr`, from the record's line `seq` through its line `through`, \
            with nothing of its other output between them. \
            A byte that is no UTF-8 reads as U+FFFD, and a terminal's escape sequences are kept. \
            With `matching`, the list holds only the chunks of output that hold that text, \
            each as an entry of its own: a chunk is a line with its line end, a `\\n` or a bare `\\r`, \
            or 8 KiB of a line that has none. The text is matched as it is written, \
            but for the case of an ASCII letter: it is no pattern of any other kind. \
            An output over what a record holds of one is its start and its end: \
            a `cut` entry says where the record stopped taking the output as it came, \
            and a `left_out` entry stands where the record left a part out, \
            with how many `chunks` and `bytes` that was. Both are in the list with `matching` too. \
            `done` is true once the result has reached the operation's end, \
            and its `next` is then one past it. \
            While `done` is false and `cut` is null, the record holds no more of the output now: \
            the run is in flight, or it did not end, and a later call from `next` returns \
            what the operation wrote meanwhile. \
            An operation the record does not hold has an empty `output` to the record's end. \
            The text is the record's own, as the run wrote it: a secret the run decrypted \
            reads as `<redacted>` there where a command printed it in its own form, \
            and this tool redacts nothing more. \
            So it holds a credential lusid does not manage where a command printed one, \
            a secret a command printed in another form than its own, as base64, \
            or half on each of its two outputs, \
            and a file kept as it is under the secrets directory. \
            The tool never waits on the run. \
            The server starts one worker at a time, so a call does wait while another call \
            of this session has a run or a read going. \
            A run with no record is a tool error, and so is a text that is no run's name \
            or no operation's, before any machine is reached, a record another version of \
            lusid wrote, and a `from` past what the record holds. ",
            reaching_to_read!(),
            waiting_on_a_dev_vm!(),
            a_dev_vm_that_is_not_up!(),
            "The `output` is at most 24 KiB, and a call reads no more of the record than 96 KiB \
            of its lines from `from`, whatever they hold: with `matching` too. \
            So a list ends where it is full or where those lines end. \
            `cut` is then `returned`, how many entries the list holds, and `lines_left`, \
            how many lines the record holds from `next` on, of every kind: \
            ask again from `next`, until `done` is true or `cut` is null. \
            One chunk that is over 12 KiB as a JSON string is cut to its first 12 KiB, \
            and its entry's `shortened` is then the chunk's whole length, and else null. ",
            a_tool_error!()
        ),
        annotations(read_only_hint = false),
        meta = reading()
    )]
    async fn operation_output(
        &self,
        Parameters(OperationOutputArgs {
            machine,
            dev,
            run,
            operation,
            from,
            matching,
        }): Parameters<OperationOutputArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        // Both names are read before any machine is reached.
        let run: RunName = match run.parse() {
            Ok(run) => run,
            Err(error) => return Ok(tool_error("operation_output", error)),
        };
        let Some(index) = output::operation_named(&operation) else {
            let error = format!(
                "{operation:?} is no operation's name: a name is an epoch of operations and \
                 a place in it, as 0.1"
            );
            return Ok(tool_error("operation_output", error));
        };
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("operation_output", error)),
        };
        let mut output = output::Output::of(run, index, from, matching.as_deref());
        if let Err(error) = self.read_part(&config, &machine, dev, &mut output).await {
            return Ok(match (not_up(&error), error) {
                (Some(vm), _) => not_up_result(vm, OUTPUT_KEYS),
                (None, error @ AppError::NoRecord { .. }) => tool_error("operation_output", error),
                (None, error) => tool_error("operation_output", not_read(&machine, &error)),
            });
        }
        Ok(match output.result() {
            Ok(result) => {
                debug_assert!(holds_each(&result, OUTPUT_KEYS));
                CallToolResult::structured(with_vm(result, dev))
            }
            Err(error) => tool_error("operation_output", error),
        })
    }

    #[tool(
        name = "resource_types",
        description = concat!("List the resource types a lusid plan can declare, each with the params it takes. \
            Reaches no machine and reads no project: \
            the list is lusid's own, the same for every project. \
            Takes `types`, the ids of the types to list, each as a plan names it after `@resource/`: \
            empty, or not given, for every type. An id that is no type's is a tool error that names the ids. \
            Returns `resource_types`, in the order of their ids: for each its `resource_type`, \
            the id a plan item names as `module: \"@resource/<id>\"`, \
            its `means`, what the type manages, its `systems` and its `shapes`. \
            `systems` holds each system the type is for, `linux`, `macos` or `windows`, \
            the `type` of the `os` a machine's entry declares. \
            An item of a type for a machine whose entry declares another is a plan error. \
            A shape is one form the item's `params` take: `required`, the params an item \
            of the shape must hold, and `optional`, those it may. \
            Each param has its `name`, its `type` and its `means`. \
            A `type` is `string`, `number`, `boolean`, `host-path`, a path beside the plan file \
            written relative to it, `target-path`, an absolute path on the machine, \
            or a list of one of those, as `list of string`. \
            A shape's `when` holds the param whose value picks the shape, as `param` and `is`, \
            and what an item of the shape asks for, as `means`: \
            an item of the shape holds that param with that value. \
            `when` is null for a type's one shape, and for shapes that no one param's value picks, \
            whose params then say what tells them apart. \
            An item must fit one shape: it holds every required param and no param the shape lacks. \
            A param's `means` says where its value is held to more than its type. \
            An item that fits no shape is a plan error. \
            Each type declares its shapes beside its parser, and a test holds the two together. \
            The list holds no operation type, which an `on_change` names. \
            Changes nothing a plan manages. \
            A list over 24 KiB is cut at a whole type: `cut` is then `returned` and `total`, \
            how many of how many types the list holds, and is null for a whole list. \
            Every type together is over 24 KiB, so a call that names no type is cut. \
            `others` holds the id of each type the list does not hold, \
            those a cut left out and those not asked for: call again with `types` to read them. ",
            a_tool_error!()),
        annotations(read_only_hint = true),
        meta = reading()
    )]
    async fn resource_types(
        &self,
        Parameters(ResourceTypesArgs { types }): Parameters<ResourceTypesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        Ok(match resource_types_listed(&types, bound::MAX_LIST_BYTES) {
            Ok(listed) => CallToolResult::structured(listed),
            Err(error) => tool_error("resource_types", error),
        })
    }
}

impl<V: DevVms> Server<V> {
    /// The tools the session has: every tool, or under `--reading` each
    /// whose kind is [`READING`], and no other. The kind is read off the
    /// mark alone, so a writing tool added later is left out with no change
    /// here. A tool left out is neither listed nor called: a call of one is
    /// a call of a name the server does not have.
    fn tools(&self) -> ToolRouter<Self> {
        let mut tools = Self::tool_router();
        if self.reading {
            tools
                .map
                .retain(|_, route| kind_of(&route.attr) == Some(READING));
        }
        tools
    }
}

/// The kind a tool's `_meta` gives it under [`KIND`], where it gives one.
fn kind_of(tool: &Tool) -> Option<&str> {
    let meta = tool.meta.as_ref()?;
    meta.0.get(KIND)?.as_str()
}

#[tool_handler(name = "lusid", router = self.tools())]
impl<V: DevVms> ServerHandler for Server<V> {
    /// Call a tool as the handler `rmcp` would write does (`rmcp-macros`
    /// 3.12.1, `src/tool_handler.rs`, `tool_handler`), and bound the
    /// answer: the one road every tool's answer takes to its caller.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let call = ToolCallContext::new(self, request, context);
        self.tools().call(call).await.map(bounded)
    }
}

#[cfg(test)]
mod tests {
    use lusid_apply_stdio::{
        AbortedAt, AbortedBy, Difference, EpochAsk, RunKind, SourcePosition, SourceSpan, Unapproved,
    };
    use lusid_operation::Operation;
    use lusid_operation::operations::file::FilePath;
    use lusid_operation::operations::systemd::SystemdOperation;
    use lusid_resource::file::{FileChange, FileResource};
    use lusid_resource::{Resource, ResourceChange};

    use super::*;
    use crate::tui::TuiError;
    use crate::worker::WorkerFailure;

    /// The events of a run that ended as `ending` says.
    fn ended(ending: RunEnding) -> Vec<AppUpdate> {
        vec![AppUpdate::ResourcesStart {}, AppUpdate::RunEnded(ending)]
    }

    /// The result of a run whose worker exited with `code`.
    fn exited(code: i32) -> Result<(), AppError> {
        Err(AppError::Tui(TuiError::Worker(WorkerFailure::Exited {
            code,
        })))
    }

    #[test]
    fn a_run_succeeded_only_where_its_final_event_and_its_worker_both_say_so() {
        let said_succeeded = ended(RunEnding::Succeeded { had_changes: false });
        let plan_error = ended(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Plan {
                    file: "plan.lusid".to_owned(),
                    span: Some(SourceSpan {
                        start: SourcePosition {
                            line: 7,
                            column: 14,
                        },
                        end: SourcePosition {
                            line: 7,
                            column: 22,
                        },
                    }),
                },
                message: "no such state".to_owned(),
            },
        });
        let aborted = ended(RunEnding::Aborted {
            resource_epoch: 2,
            at: AbortedAt::Ask,
            by: AbortedBy::No,
        });
        let needs_approval = ended(RunEnding::NeedsApproval {
            resource_epoch: 2,
            ask: EpochAsk::Unknown,
            differences: vec![Unapproved {
                atom: AtomKey::new("command", "web/migrate"),
                difference: Difference::WasUnknown {},
            }],
        });
        let failed_probe = ended(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Probe {
                    atom: AtomKey::new("command", "web/migrate"),
                },
                message: "no such program".to_owned(),
            },
        });
        let no_final_event = [AppUpdate::ResourcesStart {}];

        assert!(succeeded(&said_succeeded, Ok(())).is_ok());

        let cases = [
            (
                succeeded(&said_succeeded, exited(1)),
                "the run's final event says it succeeded, and the run failed: \
                 lusid-apply exited with code 1",
            ),
            (
                succeeded(&plan_error, exited(1)),
                "the run failed (plan): plan.lusid:7:14: no such state \
                 (lusid-apply exited with code 1)",
            ),
            (
                succeeded(&plan_error, Ok(())),
                "the run failed (plan): plan.lusid:7:14: no such state \
                 (lusid-apply exited with code 0)",
            ),
            (
                succeeded(&failed_probe, exited(1)),
                "the run failed (probe): atom command:web/migrate: no such program \
                 (lusid-apply exited with code 1)",
            ),
            // The stream counts an epoch from 0, and a tool's error from
            // 1, as the plain log does.
            (
                succeeded(&aborted, exited(130)),
                "the run was aborted at epoch 3 (lusid-apply exited with code 130)",
            ),
            (
                succeeded(&needs_approval, exited(4)),
                "the run needs approval at epoch 3: command:web/migrate would change, \
                 which the preview could not know (lusid-apply exited with code 4)",
            ),
            (
                succeeded(&no_final_event, exited(101)),
                "the run did not reach its final event: lusid-apply exited with code 101",
            ),
            (
                succeeded(&no_final_event, Ok(())),
                "the run ended with no final event",
            ),
        ];
        for (ending, words) in cases {
            let ending = ending.expect_err(words);
            assert_eq!(ending.to_string(), words);
        }
    }

    /// The atom that holds the file at `path` absent, for the item `item`.
    fn absent(path: &str, item: &str) -> Atom {
        let resource = Resource::File(FileResource::Absent {
            path: FilePath::new(path),
            sudo: false,
        });
        Atom::of(resource, item.parse().expect("the test's path is one"))
    }

    /// The file at `path` would be removed.
    fn remove(path: &str) -> ResourceChange {
        ResourceChange::File(FileChange::Remove {
            path: FilePath::new(path),
            sudo: false,
        })
    }

    fn reload(name: &str) -> Operation {
        Operation::Systemd(SystemdOperation::Reload {
            name: name.into(),
            user: false,
        })
    }

    #[test]
    fn a_client_can_be_asked_only_on_a_revision_that_has_the_ask_and_where_it_declares_a_form() {
        let declares = |capabilities: serde_json::Value| -> ClientCapabilities {
            serde_json::from_value(capabilities).expect("the capabilities read")
        };
        let newest = ProtocolVersion::V_2026_07_28;
        let earlier = ProtocolVersion::V_2025_06_18;
        let form = declares(json!({ "elicitation": { "form": {} } }));

        // A declaration that names no mode is one of form mode.
        for capabilities in [
            json!({ "elicitation": { "form": {} } }),
            json!({ "elicitation": { "form": {}, "url": {} } }),
            json!({ "elicitation": {} }),
        ] {
            let asked = can_be_asked(Some(&newest), Some(&declares(capabilities.clone())));
            assert_eq!(asked, Ok(()), "{capabilities}");
        }

        let none = declares(json!({}));
        let url_alone = declares(json!({ "elicitation": { "url": {} } }));
        let cases = [
            (Some(&newest), None, CannotAsk::NoForm),
            (Some(&newest), Some(&none), CannotAsk::NoForm),
            (Some(&newest), Some(&url_alone), CannotAsk::NoForm),
            (
                Some(&earlier),
                Some(&form),
                CannotAsk::Revision("2025-06-18".to_owned()),
            ),
            (None, Some(&form), CannotAsk::NoRevision),
        ];
        for (revision, capabilities, why) in cases {
            assert_eq!(can_be_asked(revision, capabilities), Err(why));
        }
    }

    #[test]
    fn a_client_that_declares_no_form_is_refused_with_the_protocol_s_error_and_one_on_another_revision_with_a_tool_error()
     {
        let refused = CannotAsk::NoForm.refusal("tool", "no form".to_owned());
        let error = refused.expect_err("the protocol's error");
        assert_eq!(error.code.0, -32021);
        assert_eq!(error.message, "no form");
        let required = json!({ "requiredCapabilities": { "elicitation": { "form": {} } } });
        assert_eq!(error.data, Some(required));

        for why in [
            CannotAsk::Revision("2025-06-18".to_owned()),
            CannotAsk::NoRevision,
        ] {
            let refused = why.refusal("tool", "no revision".to_owned());
            let result = refused.expect("a tool error");
            assert_eq!(result.is_error, Some(true), "{why:?}");
            let text = serde_json::to_value(&result.content).expect("the content encodes");
            assert_eq!(text[0]["text"], "no revision", "{why:?}");
        }
    }

    #[test]
    fn only_a_tool_error_s_text_is_cut_on_its_way_to_the_caller() {
        let long = "x".repeat(bound::MAX_ERROR_BYTES + 1);
        let text_of = |response: CallToolResponse| match response {
            CallToolResponse::Complete(result) => match result.content.as_slice() {
                [ContentBlock::Text(text)] => text.text.clone(),
                blocks => panic!("one text: {blocks:?}"),
            },
            other => panic!("a complete result: {other:?}"),
        };

        let error = CallToolResult::error(vec![ContentBlock::text(long.clone())]);
        assert_eq!(
            text_of(bounded(error.into())),
            bound::shorten_error(&long),
            "an error over the bound is cut"
        );
        assert_ne!(bound::shorten_error(&long), long);

        // A result that is no error holds its list twice, and the list's
        // own bound is the wider one.
        let result = CallToolResult::success(vec![ContentBlock::text(long.clone())]);
        assert_eq!(text_of(bounded(result.into())), long);
    }

    /// No tool carries a password, and neither does a form: every form
    /// the server sends is made by [`ask_requests`] over one of its two
    /// boxes, and holds that box alone, a boolean.
    #[test]
    fn each_form_of_the_server_has_one_field_a_box_to_tick_and_none_for_a_password() {
        for tick in [&APPLY_BOX, &CANCEL_BOX] {
            let requests = ask_requests("a message".to_owned(), tick).expect("a form");
            let requests = serde_json::to_value(&requests).expect("a form as JSON");
            let form = &requests[apply::ASK]["params"];
            let properties = form["requestedSchema"]["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("a form has properties: {requests}"));
            let fields: Vec<&String> = properties.keys().collect();
            assert_eq!(fields, [tick.field], "{requests}");
            assert_eq!(properties[tick.field]["type"], "boolean", "{requests}");
            assert!(!tick.field.contains("pass"), "{requests}");
        }
    }

    #[test]
    fn a_state_for_an_ask_is_32_hex_digits_and_no_two_are_one() {
        let one = ask_state().expect("the system gives bytes");
        let other = ask_state().expect("the system gives bytes");

        assert_eq!(one.len(), 32, "{one}");
        assert!(one.bytes().all(|byte| byte.is_ascii_hexdigit()), "{one}");
        assert_ne!(one, other);
    }

    #[test]
    fn a_preview_s_run_gives_the_one_change_set_its_stream_holds() {
        let change_set = ChangeSet::new(
            vec![AtomAnswer::new(&absent("/srv/www", "www"), false, None)],
            Vec::new(),
        );
        let sent = || AppUpdate::ChangeSet(change_set.clone());
        let succeeded = || AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false });

        let one = previewed(vec![AppUpdate::ResourcesStart {}, sent(), succeeded()]);
        let none = previewed(vec![AppUpdate::ResourcesStart {}, succeeded()]);
        let two = previewed(vec![sent(), sent(), succeeded()]);

        assert_eq!(
            one.map(|read| read.digest().to_owned()),
            Ok(change_set.digest().to_owned())
        );
        assert_eq!(
            none.map(|_| ()).map_err(|error| error.to_string()),
            Err("the run succeeded, and its stream lacks the change set".to_owned())
        );
        assert_eq!(
            two.map(|_| ()).map_err(|error| error.to_string()),
            Err("the run succeeded, and its stream holds more than one change set".to_owned())
        );
    }

    /// A failed probe's entry holds the probe's message, and an unknown
    /// atom's the keys it waits on. Both stand before what would not
    /// change, and the failed one is counted apart. A run that ended as
    /// a preview's that went on is told from every other failure.
    #[test]
    fn an_entry_holds_a_failed_probe_s_message_and_what_an_unknown_atom_waits_on() {
        let change_set = ChangeSet::new(
            vec![
                AtomAnswer::failed(&absent("/srv/a", "a"), false, "sudo: no".to_owned()),
                AtomAnswer::unknown(
                    &absent("/srv/b", "b"),
                    false,
                    vec![AtomKey::new("file", "/srv/a")],
                ),
            ],
            vec![],
        );

        let entries = serde_json::to_value(preview_entries(&change_set)).expect("entries");

        assert_eq!(entries[0]["answer"], "Failed");
        assert_eq!(entries[0]["error"], "sudo: no");
        assert_eq!(entries[0]["waits_on"], json!([]));
        assert_eq!(entries[1]["answer"], "Unknown");
        assert_eq!(entries[1]["error"], json!(null));
        assert_eq!(entries[1]["waits_on"], json!(["file:/srv/a"]));
        let counts = counts(&change_set);
        assert_eq!((counts.failed, counts.unknown), (1, 1));

        let ended = |kind| {
            AppUpdate::RunEnded(RunEnding::Failed {
                error: RunError {
                    kind,
                    message: "failed".to_owned(),
                },
            })
        };
        let probes = RunErrorKind::Probes {
            atoms: vec![AtomKey::new("file", "/srv/a")],
        };
        let probe = RunErrorKind::Probe {
            atom: AtomKey::new("file", "/srv/a"),
        };
        assert!(went_on_past_failed_probes(&[ended(probes)]));
        assert!(!went_on_past_failed_probes(&[ended(probe)]));
    }

    #[test]
    fn the_entries_are_what_may_change_then_the_handlers_then_what_would_not_change() {
        // In the order of the keys: `/srv/a` as the plan wants it, `/srv/b`
        // to remove, `/srv/c` unknown, `/srv/d` as the plan wants it.
        let change_set = ChangeSet::new(
            vec![
                AtomAnswer::new(&absent("/srv/a", "a"), false, None),
                AtomAnswer::new(&absent("/srv/b", "web/b"), false, Some(remove("/srv/b"))),
                AtomAnswer::unknown(&absent("/srv/c", "c"), true, Vec::new()),
                AtomAnswer::new(&absent("/srv/d", "d"), true, None),
            ],
            vec![FiredHandler {
                item: "web/b".parse().expect("a path"),
                atoms: vec![AtomKey::new("file", "/srv/b")],
                operations: vec![reload("nginx"), reload("php-fpm")],
                left_offline: vec![],
                owed: None,
            }],
        );

        let entries = preview_entries(&change_set);

        let atom =
            |path: &str, item: &str, follows_a_change, answer, kind, change: Option<&str>| {
                PreviewEntry::Atom {
                    key: AtomKey::new("file", path),
                    paths: vec![item.parse().expect("a path")],
                    resource_type: "file".to_owned(),
                    follows_a_change,
                    pulled_in: false,
                    answer,
                    waits_on: Vec::new(),
                    error: None,
                    kind,
                    change: change.map(str::to_owned),
                    left_offline: None,
                    shortened: Vec::new(),
                }
            };
        assert_eq!(
            entries,
            [
                atom(
                    "/srv/b",
                    "web/b",
                    false,
                    AnswerWord::Change,
                    Some(ChangeKind::Removed),
                    Some("File::Remove(path = /srv/b)")
                ),
                atom("/srv/c", "c", true, AnswerWord::Unknown, None, None),
                PreviewEntry::Handler {
                    item: "web/b".parse().expect("a path"),
                    atoms: vec![AtomKey::new("file", "/srv/b")],
                    operations: "Systemd::Reload(nginx)\nSystemd::Reload(php-fpm)".to_owned(),
                    left_offline: String::new(),
                    owed: None,
                    shortened: Vec::new(),
                },
                atom("/srv/a", "a", false, AnswerWord::NoChange, None, None),
                atom("/srv/d", "d", true, AnswerWord::NoChange, None, None),
            ]
        );
        assert_eq!(
            counts(&change_set),
            Counts {
                atoms: 4,
                would_change: 1,
                unknown: 1,
                failed: 0,
                handlers: 1,
                removals: 0,
            }
        );

        // A thing lusid made that an apply would remove is listed first,
        // counted, and said in the sentence of what the change set covers.
        let change = ResourceChange::File(FileChange::Remove {
            path: FilePath::new("/srv/old"),
            sudo: false,
        });
        let removed = RemovedChange::new(
            AtomKey::new("file", "/srv/old"),
            vec!["web/old".parse().expect("a path")],
            change,
        );
        let change_set = change_set.with_removals(vec![removed]);
        assert_eq!(
            preview_entries(&change_set)[0],
            PreviewEntry::Removed {
                key: AtomKey::new("file", "/srv/old"),
                paths: vec!["web/old".parse().expect("a path")],
                resource_type: "file".to_owned(),
                kind: ChangeKind::Removed,
                change: "File::Remove(path = /srv/old)".to_owned(),
                shortened: Vec::new(),
            }
        );
        assert_eq!(counts(&change_set).removals, 1);
        let covers = covers(&change_set);
        assert!(
            covers.contains("An apply would remove 1 thing(s) lusid made."),
            "{covers}"
        );
    }

    /// An atom that would not change, and of which an apply would leave
    /// something, is not as the plan wants it: it is listed before the
    /// handlers, with what is left.
    #[test]
    fn an_atom_and_a_handler_of_a_machine_that_is_not_booted_say_what_an_apply_would_leave() {
        let left = AtomAnswer {
            left_offline: Some(lusid_resource::Left::Start),
            ..AtomAnswer::new(&absent("/srv/b", "b"), false, None)
        };
        let change_set = ChangeSet::new(
            vec![AtomAnswer::new(&absent("/srv/a", "a"), false, None), left],
            vec![FiredHandler {
                item: "b".parse().expect("a path"),
                atoms: vec![AtomKey::new("file", "/srv/b")],
                operations: vec![reload("nginx")],
                left_offline: vec![reload("nginx")],
                owed: None,
            }],
        );
        let entries = preview_entries(&change_set);
        let said: Vec<(String, String)> = entries
            .iter()
            .map(|entry| match entry {
                PreviewEntry::Atom {
                    key, left_offline, ..
                } => (key.to_string(), left_offline.clone().unwrap_or_default()),
                PreviewEntry::Handler {
                    item,
                    operations,
                    left_offline,
                    ..
                } => (format!("{item} fires [{operations}]"), left_offline.clone()),
                PreviewEntry::Removed { key, .. } => panic!("the change set removes no {key}"),
            })
            .collect();
        let pair = |one: &str, other: &str| (one.to_owned(), other.to_owned());
        assert_eq!(
            said,
            [
                pair(
                    "file:/srv/b",
                    "not started: nothing can start on a machine that is not booted"
                ),
                pair("b fires [Systemd::Reload(nginx)]", "Systemd::Reload(nginx)"),
                pair("file:/srv/a", ""),
            ]
        );
    }

    /// What an upgrade item leaves is as long as the machine's
    /// packages: the preview's entry cuts it as it cuts a change.
    #[test]
    fn an_atom_s_entry_cuts_the_packages_an_upgrade_leaves_and_says_so() {
        let packages = (0..500).map(|at| lusid_resource::LeftPackage {
            package: format!("package-{at:05}:amd64"),
            at: "1.0".to_owned(),
            waits: "2.0".to_owned(),
            reason: None,
        });
        let left = lusid_resource::Left::Packages(packages.collect());
        let whole = left.to_string();
        let answer = AtomAnswer {
            left_offline: Some(left),
            ..AtomAnswer::new(&absent("/srv/a", "a"), false, None)
        };

        let PreviewEntry::Atom {
            left_offline,
            shortened,
            ..
        } = atom_entry(&answer)
        else {
            panic!("an answer makes an atom's entry");
        };

        assert_eq!(
            left_offline.as_deref(),
            Some(&whole[..bound::MAX_TEXT_BYTES])
        );
        let bytes = whole.len();
        let field = "left_offline";
        assert_eq!(shortened, [Shortened { field, bytes }]);
    }

    #[test]
    fn an_entry_cuts_a_long_text_and_says_which() {
        let path = "/srv/".to_owned() + &"w".repeat(bound::MAX_TEXT_BYTES);
        let atom = absent(&path, "www");
        let answer = AtomAnswer::new(&atom, false, Some(remove(&path)));
        let handler = FiredHandler {
            item: "www".parse().expect("a path"),
            atoms: vec![atom.key.clone()],
            operations: vec![reload(&path), reload("nginx")],
            left_offline: vec![],
            owed: None,
        };

        let PreviewEntry::Atom {
            key,
            paths,
            change,
            shortened: of_atom,
            ..
        } = atom_entry(&answer)
        else {
            panic!("an answer makes an atom's entry");
        };
        let PreviewEntry::Handler {
            atoms,
            operations,
            shortened: of_handler,
            ..
        } = handler_entry(&handler)
        else {
            panic!("a fired handler makes a handler's entry");
        };

        // A name is never cut.
        assert_eq!(key, AtomKey::new("file", path));
        assert_eq!(paths, atom.paths);
        assert_eq!(atoms, [atom.key]);
        assert_eq!(change.map(|text| text.len()), Some(bound::MAX_TEXT_BYTES));
        assert_eq!(operations.len(), bound::MAX_TEXT_BYTES);
        assert_eq!(
            of_atom,
            [Shortened {
                field: "change",
                bytes: "File::Remove(path = )".len() + 5 + bound::MAX_TEXT_BYTES
            }]
        );
        assert_eq!(
            of_handler,
            [Shortened {
                field: "operations",
                bytes: "Systemd::Reload()\nSystemd::Reload(nginx)".len()
                    + 5
                    + bound::MAX_TEXT_BYTES
            }]
        );
    }

    #[test]
    fn what_a_result_covers_says_what_was_found_and_what_the_digest_is_of() {
        // A change set of three atoms, of which `would_change` would
        // change and `unknown` are unknown.
        let of = |would_change: usize, unknown: usize| {
            let answers = (0..3)
                .map(|at| {
                    let path = format!("/srv/{at}");
                    let atom = absent(&path, "www");
                    if at < would_change {
                        AtomAnswer::new(&atom, false, Some(remove(&path)))
                    } else if at < would_change + unknown {
                        AtomAnswer::unknown(&atom, true, Vec::new())
                    } else {
                        AtomAnswer::new(&atom, false, None)
                    }
                })
                .collect();
            covers(&ChangeSet::new(answers, Vec::new()))
        };
        let whole = "The digest and the counts are of the whole change set, \
                     whatever was cut from the list.";

        assert_eq!(
            of(0, 0),
            format!(
                "The whole plan: an answer for each of its 3 atom(s). Nothing would change. {whole}"
            )
        );
        assert_eq!(
            of(2, 0),
            format!(
                "The whole plan: an answer for each of its 3 atom(s). 2 atom(s) would change. {whole}"
            )
        );
        assert_eq!(
            of(0, 3),
            format!(
                "The whole plan: an answer for each of its 3 atom(s). \
                 0 atom(s) would change, 3 unknown. {whole}"
            )
        );

        // No atom would change, and a handler left owed would fire: the
        // change set is one to apply.
        let answers = vec![AtomAnswer::new(&absent("/srv/0", "www"), false, None)];
        let owed = FiredHandler {
            item: "www".parse().expect("a path"),
            atoms: vec![AtomKey::new("file", "/srv/0")],
            operations: vec![],
            left_offline: vec![],
            owed: Some("20261206-023643-123-apply".parse().expect("a run's name")),
        };
        assert_eq!(
            covers(&ChangeSet::new(answers, vec![owed])),
            format!(
                "The whole plan: an answer for each of its 1 atom(s). \
                 No atom would change, and 1 handler(s) left owed would fire. {whole}"
            )
        );
    }

    #[test]
    fn what_a_result_of_a_selection_covers_names_it_and_counts_what_was_pulled_in() {
        let pulled_in = AtomAnswer {
            pulled_in: true,
            ..AtomAnswer::new(&absent("/srv/base", "base"), false, None)
        };
        let selected = AtomAnswer::new(
            &absent("/srv/base/conf", "conf"),
            false,
            Some(remove("/srv/base/conf")),
        );
        let names = vec!["conf".parse().expect("a path")];
        let change_set = ChangeSet::of_selection(names, vec![pulled_in, selected], Vec::new());

        assert_eq!(
            covers(&change_set),
            "The part of the plan that conf selects: an answer for each of its 2 atom(s), \
             1 of them pulled in because a selected atom requires them. \
             1 atom(s) would change. The digest and the counts are of the whole change set, \
             whatever was cut from the list."
        );
    }

    /// A change set of a run told a side answers for that side alone, and
    /// what it covers says so, with a selection and with none.
    #[test]
    fn what_a_change_set_of_a_side_covers_names_the_side_and_what_it_leaves() {
        use lusid_apply_stdio::Side;
        let answer = || {
            AtomAnswer::new(
                &absent("/srv/base/conf", "conf"),
                false,
                Some(remove("/srv/base/conf")),
            )
        };
        let whole = ChangeSet::new(vec![answer()], Vec::new()).of_side(Some(Side::Machine));
        assert_eq!(
            covers(&whole),
            "The plan's atoms of the machine's side: an answer for each of those 1 atom(s). \
             It is of the machine's side alone: it holds no answer for an atom of the user's \
             side, which an apply of it leaves. \
             1 atom(s) would change. The digest and the counts are of the whole change set, \
             whatever was cut from the list."
        );
        let names = vec!["conf".parse().expect("a path")];
        let part =
            ChangeSet::of_selection(names, vec![answer()], Vec::new()).of_side(Some(Side::User));
        let covers = covers(&part);
        assert!(
            covers.contains(
                "pulled in because a selected atom requires them. It is of the user's side alone"
            ),
            "{covers}"
        );
    }

    #[test]
    fn a_selection_s_names_are_read_as_the_command_reads_them_and_one_that_is_no_name_is_named() {
        let named = selection_named(vec!["web/conf".to_owned(), "apt:curl".to_owned()]);
        let refused = selection_named(vec!["web/conf".to_owned(), "web//conf".to_owned()]);

        let names: Vec<String> = named
            .expect("two names")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(names, ["web/conf", "apt:curl"]);
        let refused = refused.expect_err("an empty part is no path").to_string();
        assert!(
            refused.starts_with("\"web//conf\" is no name of a selection: "),
            "{refused:?}"
        );
    }

    /// A run's name, of the millisecond `at` of one second.
    fn run_at(at: usize, kind: &str) -> RunName {
        format!("20261206-023643-{at:03}-{kind}")
            .parse()
            .expect("a run's name")
    }

    /// A listing of the runs `names`, newest first, as the worker lists
    /// them, each as a record with no whole line.
    fn listing_of(mut names: Vec<RunName>) -> Runs {
        names.sort();
        let runs = names
            .into_iter()
            .rev()
            .map(|run| ListedRun {
                began: None,
                started: None,
                ended: None,
                in_flight: false,
                unread: None,
                run,
            })
            .collect();
        Runs { runs }
    }

    /// The names of the runs a result lists, in its order.
    fn listed_names(result: &serde_json::Value) -> Vec<RunName> {
        let rows = result["runs"].as_array().expect("an array");
        rows.iter()
            .map(|row| serde_json::from_value(row["run"].clone()).expect("a run's name"))
            .collect()
    }

    /// The cursor a result gives, and `None` for a whole list.
    fn next_of(result: &serde_json::Value) -> Option<RunName> {
        serde_json::from_value(result["next"].clone()).expect("a run's name, or null")
    }

    #[test]
    fn a_listing_over_the_bound_is_cut_at_a_whole_run_the_newest_first_and_says_so() {
        let listing = listing_of((0..300).map(|at| run_at(at, "apply")).collect());

        let whole = runs_listed(&listing, None, usize::MAX).expect("encode");
        let cut = runs_listed(&listing, None, bound::MAX_LIST_BYTES).expect("encode");

        assert_eq!(whole["cut"], json!(null));
        assert_eq!(whole["next"], json!(null));
        assert_eq!(whole["runs"].as_array().map(Vec::len), Some(300));
        let rows = cut["runs"].as_array().expect("an array");
        assert_eq!(cut["cut"], json!({ "returned": rows.len(), "total": 300 }));
        assert_eq!(rows[0]["run"], "20261206-023643-299-apply");
        assert_eq!(
            rows[..],
            whole["runs"].as_array().expect("an array")[..rows.len()]
        );
        let bytes = cut["runs"].to_string().len();
        assert!(bytes <= bound::MAX_LIST_BYTES, "{bytes} bytes");
        // The rows are of one length, so one more is as long as the last,
        // with its comma.
        let one_more = rows[0].to_string().len() + 1;
        assert!(bytes + one_more > bound::MAX_LIST_BYTES, "cut at the bound");
    }

    #[test]
    fn a_listing_that_was_cut_gives_its_last_run_as_the_cursor_and_asked_before_each_cursor_gives_every_run_once()
     {
        let listing = listing_of((0..300).map(|at| run_at(at, "apply")).collect());
        let every: Vec<RunName> = listing.runs.iter().map(|run| run.run.clone()).collect();

        let mut results = Vec::new();
        let mut before = None;
        loop {
            let result =
                runs_listed(&listing, before.as_ref(), bound::MAX_LIST_BYTES).expect("encode");
            let names = listed_names(&result);
            let next = next_of(&result);
            // A list that was cut names its last run, and a whole one none.
            assert_eq!(next.is_some(), !result["cut"].is_null(), "{result}");
            if next.is_some() {
                assert_eq!(next.as_ref(), names.last(), "the last run listed");
            }
            results.push(names);
            match next {
                Some(next) => before = Some(next),
                None => break,
            }
        }

        assert!(results.len() > 2, "{} result(s)", results.len());
        assert_eq!(results.concat(), every, "none missing and none twice");
        // The total is of the runs before the cursor.
        let from = results[0].len();
        let second = runs_listed(&listing, results[0].last(), bound::MAX_LIST_BYTES).unwrap();
        assert_eq!(
            second["cut"],
            json!({ "returned": results[1].len(), "total": 300 - from })
        );
    }

    #[test]
    fn a_cursor_is_held_to_the_order_of_the_names_whether_or_not_the_machine_keeps_its_run() {
        let listing = listing_of(vec![
            run_at(1, "apply"),
            run_at(3, "preview"),
            run_at(5, "apply"),
        ]);
        let names = |before: RunName| {
            let result = runs_listed(&listing, Some(&before), usize::MAX).expect("encode");
            assert_eq!(result["cut"], json!(null));
            assert_eq!(result["next"], json!(null));
            listed_names(&result)
        };

        // The run itself is left out.
        assert_eq!(
            names(run_at(5, "apply")),
            [run_at(3, "preview"), run_at(1, "apply")]
        );
        // No record is kept of the cursor's run.
        assert_eq!(
            names(run_at(4, "parse")),
            [run_at(3, "preview"), run_at(1, "apply")]
        );
        assert_eq!(names(run_at(9, "apply")).len(), 3);
        assert_eq!(names(run_at(1, "apply")), []);
        assert_eq!(names(run_at(0, "apply")), []);
    }

    #[test]
    fn a_run_that_begins_between_two_calls_is_in_no_later_list_and_the_lists_go_on_with_the_same_runs()
     {
        let kept: Vec<RunName> = (0..300).map(|at| run_at(at, "apply")).collect();
        let first = runs_listed(&listing_of(kept.clone()), None, bound::MAX_LIST_BYTES).unwrap();
        let mut read = listed_names(&first);
        let mut before = next_of(&first);
        assert!(before.is_some(), "the first list was cut");

        // Before each later call a run begins, named after every record
        // kept, and its record takes the place of the oldest.
        let mut kept = kept;
        let mut began = Vec::new();
        while let Some(cursor) = before {
            let newest = kept.iter().max().expect("a record");
            // As `RunName::after` names a run on a clock that stands still.
            let new = newest.later(RunKind::Apply).expect("a later name");
            kept.remove(0);
            kept.push(new.clone());
            began.push(new);

            let result = runs_listed(
                &listing_of(kept.clone()),
                Some(&cursor),
                bound::MAX_LIST_BYTES,
            )
            .unwrap();
            read.extend(listed_names(&result));
            before = next_of(&result);
        }

        assert!(began.len() >= 2, "{} later call(s)", began.len());
        // Every run kept from the first call to the last, newest first,
        // once each: none of those that began meanwhile, and none of the
        // oldest, whose records those took the place of.
        let throughout: Vec<RunName> = (began.len()..300)
            .rev()
            .map(|at| run_at(at, "apply"))
            .collect();
        assert_eq!(read, throughout);
    }

    /// The whole catalog is over the bound, so a call that names no type
    /// is cut at a whole type, and says which types it left out. Each of
    /// those is read by its id, whole.
    #[test]
    fn a_catalog_over_the_bound_is_cut_at_a_whole_type_and_names_each_type_it_left_out() {
        let bytes = |listed: &serde_json::Value| listed["resource_types"].to_string().len();
        let ids = |listed: &serde_json::Value, key: &str| -> Vec<String> {
            let list = listed[key].as_array().expect("a list");
            let id = |item: &serde_json::Value| match key {
                "others" => item.as_str().map(str::to_owned),
                _ => item["resource_type"].as_str().map(str::to_owned),
            };
            list.iter().map(|item| id(item).expect("an id")).collect()
        };
        let catalog = lusid_resource::catalog();
        let total = catalog.len();
        let every: Vec<&str> = catalog.iter().map(|entry| entry.resource_type).collect();

        let first = resource_types_listed(&[], bound::MAX_LIST_BYTES).expect("a list");
        assert!(bytes(&first) <= bound::MAX_LIST_BYTES);
        let returned = ids(&first, "resource_types");
        let others = ids(&first, "others");
        assert!(!others.is_empty(), "the whole catalog is over the bound");
        assert_eq!(
            first["cut"],
            json!({ "returned": returned.len(), "total": total })
        );
        // The first types, each whole, and every other type by its id.
        assert_eq!([returned.clone(), others.clone()].concat(), every);
        assert_eq!(
            first["resource_types"],
            serde_json::to_value(&catalog[..returned.len()]).expect("encode")
        );

        // The types a cut left out, asked for by id, are listed whole.
        let rest = resource_types_listed(&others, bound::MAX_LIST_BYTES).expect("a list");
        assert_eq!(rest["cut"], json!(null));
        assert_eq!(ids(&rest, "resource_types"), others);
        assert_eq!(ids(&rest, "others"), returned);
        assert_eq!(
            rest["resource_types"],
            serde_json::to_value(&catalog[returned.len()..]).expect("encode")
        );
    }

    /// The types asked for are listed in the order of the ids, whatever
    /// order they were asked in, once each. An id that is no type's is
    /// refused by name, with the ids that are, and nothing is listed.
    #[test]
    fn the_types_asked_for_by_id_are_listed_in_the_order_of_the_ids_and_an_id_of_no_type_is_refused()
     {
        let asked = |ids: &[&str]| {
            let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
            resource_types_listed(&ids, bound::MAX_LIST_BYTES)
        };
        let listed = asked(&["systemd", "file", "systemd"]).expect("a list");
        let ids: Vec<&str> = listed["resource_types"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|entry| entry["resource_type"].as_str().expect("an id"))
            .collect();
        assert_eq!(ids, ["file", "systemd"]);
        assert_eq!(listed["cut"], json!(null));
        let total = lusid_resource::catalog().len();
        assert_eq!(listed["others"].as_array().map(Vec::len), Some(total - 2));

        let error = asked(&["file", "@resource/file"]).expect_err("no such type");
        let message = error.to_string();
        assert!(
            message.starts_with("`@resource/file` is no resource type: the types are apt, "),
            "{message}"
        );
        assert!(message.contains(", file, "), "{message}");

        // A cut of the types asked for says so too, and names what it
        // left out among the others.
        let two = asked(&["file", "systemd"]).expect("a list");
        let short = two["resource_types"].to_string().len() - 1;
        let ids: Vec<String> = ["file", "systemd"].map(str::to_owned).to_vec();
        let cut = resource_types_listed(&ids, short).expect("a list");
        assert_eq!(cut["cut"], json!({ "returned": 1, "total": 2 }));
        let others = cut["others"].as_array().expect("a list");
        assert!(others.contains(&json!("systemd")), "{others:?}");
        assert!(!others.contains(&json!("file")), "{others:?}");
    }
}
