//! `lusid mcp`: a Model Context Protocol server over stdin and stdout, for
//! an agent to read a project through.
//!
//! Stdout carries the protocol and nothing else, so nothing here prints:
//! the log goes to stderr, as for every command.
//!
//! Every tool changes nothing a plan manages, and its description says so
//! in those words. A tool is a `#[tool]` method of [`Server`]. It bounds its
//! list through [`bound::fit`], and answers a failure of its own with
//! [`tool_error`]. One that reads the project reads it through
//! [`Server::project`].
//!
//! A tool that needs a machine's plan read runs the worker through
//! [`Server::run`], which returns the run's events, and reads how the run
//! ended through [`succeeded`]. A run here is a parse or a preview, and
//! neither asks for an approval or runs an operation. The reader of its
//! events is no front end that answers, so a run that asked would end as
//! one that needs approval, and that reader writes a no to an epoch that
//! asks all the same. So no tool can apply one.

mod bound;

use std::collections::BTreeMap;
use std::path::PathBuf;

use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock},
    schemars::JsonSchema,
    service::{QuitReason, ServerInitializeError},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;
use tokio::sync::Mutex;

use lusid_apply_stdio::{
    Answer, AppUpdate, AtomAnswer, ChangeSet, FiredHandler, RunEnding, RunError, RunErrorKind,
};
use lusid_plan::{Atom, PlanFlatTree, PlanFlatTreeNode, PlanMeta, PlanPath, PlanTree};
use lusid_render::{DiffOptions, Render, render_change};
use lusid_resource::{AtomKey, ChangeKind};

use crate::config::{Config, ConfigError};
use crate::reach::Mode;
use crate::tui::{kind_word, placed};
use crate::{AppError, Renderer, cmd_run, way_in_to};

/// Why `lusid mcp` ended, where it was not its client closing stdin.
#[derive(Error, Debug)]
pub enum McpError {
    /// The session never began: stdin held something other than a client's
    /// first request, or the answer to it could not be written. Start
    /// `lusid mcp` from an MCP client.
    #[error("the session did not start: {0}")]
    Start(#[source] Box<ServerInitializeError>),

    /// A task that serves the session panicked or was cancelled. The log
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
pub async fn serve(
    config: Config,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
) -> Result<(), McpError> {
    let server = Server {
        at_start: config,
        secrets_dir,
        identity_path,
        one_run: Mutex::new(()),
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
    match session.waiting().await {
        Ok(QuitReason::Closed) => {
            tracing::info!("MCP session ended: stdin closed");
            Ok(())
        }
        Ok(QuitReason::JoinError(error)) | Err(error) => Err(McpError::Task(error)),
        Ok(reason) => Err(McpError::Ended(format!("{reason:?}"))),
    }
}

/// The server's handler: one per session.
struct Server {
    /// The project as it stood when the server started, kept for its path.
    /// A session outlives edits to `lusid.toml`, so a tool reads
    /// [`Server::project`] and never this.
    at_start: Config,

    /// Where the project's secrets are, and the key that opens them, as
    /// every command that runs a worker is given them.
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,

    /// Held for the length of a worker's run, so that the session runs one
    /// at a time. A client may call two tools at once, and two runs would
    /// write the same file: the worker in the cache here.
    one_run: Mutex<()>,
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

    /// The resource epoch the atom runs in, and `None` for a branch.
    epoch: Option<usize>,
}

/// How far a tool's run goes.
#[derive(Debug, Clone, Copy)]
enum Extent {
    /// The worker parses the plan and no more.
    Parse,

    /// The worker's preview: it probes every atom of every epoch, runs no
    /// operation, and ends by sending the change set.
    Preview,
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

        /// Which of the three answers the change set gives for the atom.
        answer: AnswerWord,

        /// The kind of the change, and `None` unless the atom would change.
        kind: Option<ChangeKind>,

        /// The change, as lusid shows it to a person: a file's write as a
        /// diff of its text. `None` unless the atom would change.
        change: Option<String>,

        /// The `change`, where it was cut to fit [`bound::MAX_TEXT_BYTES`].
        shortened: Vec<Shortened>,
    },

    /// A plan item's `on_change` handlers, which would fire.
    Handler {
        /// The path of the plan item whose `on_change` this is.
        item: PlanPath,

        /// The keys of the atoms whose change would fire it.
        atoms: Vec<AtomKey>,

        /// The item's `on_change` operations, as lusid shows them to a
        /// person, with a newline between one and the next.
        operations: String,

        /// The `operations`, where they were cut to fit
        /// [`bound::MAX_TEXT_BYTES`].
        shortened: Vec<Shortened>,
    },
}

/// Which of its three answers a change set gives for an atom, by the name
/// the stream gives the answer ([`Answer`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
enum AnswerWord {
    NoChange,
    Change,
    Unknown,
}

/// What an entry says of a text of its own that was cut.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct Shortened {
    /// The key of the text in the entry.
    field: &'static str,

    /// The whole text's length.
    bytes: usize,
}

/// How much a change set holds, whatever a list of its entries was cut to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct Counts {
    /// How many atoms the change set answers for: every atom of the plan.
    atoms: usize,

    /// How many of them would change.
    would_change: usize,

    /// How many of them the preview could not know of.
    unknown: usize,

    /// How many plan items would run their `on_change` handlers.
    handlers: usize,
}

impl Server {
    /// The project as `lusid.toml` stands now.
    async fn project(&self) -> Result<Config, ConfigError> {
        self.at_start.reload().await
    }

    /// Run the worker for the machine `machine_id` names, or for its dev
    /// VM where `dev` is set, as far as `extent` says. The way in is the
    /// one its entry gives ([`way_in_to`]). Returns the events the worker
    /// wrote, which hold the final event of a run that failed too, and how
    /// the run ended.
    ///
    /// Neither extent asks for an approval or runs an operation, and no
    /// run here is told `--yes` or `--answers`, so one that asked would
    /// end as one that needs approval. The reader of the run's events
    /// writes a no to an epoch that asks all the same
    /// ([`Renderer::Events`]). Nothing here can say yes.
    async fn run(
        &self,
        config: Config,
        machine_id: String,
        dev: bool,
        extent: Extent,
    ) -> (Vec<AppUpdate>, Result<(), AppError>) {
        let _one_run = self.one_run.lock().await;
        let mut events = Vec::new();
        let renderer = Renderer::<tokio::io::Sink>::Events(&mut events);
        let secrets_dir = self.secrets_dir.clone();
        let identity_path = self.identity_path.clone();
        let mode = match extent {
            Extent::Parse => Mode::Parse,
            // No tool takes a selection: a preview here is of the whole
            // plan.
            Extent::Preview => Mode::Preview {
                selection: Vec::new(),
            },
        };
        let result = match way_in_to(&config, &machine_id, dev) {
            Ok(way) => {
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
            Err(error) => Err(error.into()),
        };
        // What every tool reads its run's ending from, as it was read.
        let worker = worker_end(result.as_ref().err());
        match events.last() {
            Some(AppUpdate::RunEnded(ending)) => tracing::info!(
                ending = ending_word(ending),
                event = ?ending,
                %worker,
                "a tool's run ended"
            ),
            _ => tracing::warn!(%worker, "a tool's run ended with no final event"),
        }
        (events, result)
    }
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

    /// The final event says the run stopped at an epoch's confirm.
    #[error("the run was aborted at epoch {resource_epoch} ({})", worker_end(.worker.as_deref()))]
    Aborted {
        resource_epoch: usize,
        #[source]
        worker: Option<Box<AppError>>,
    },

    /// The final event says the run stopped at an epoch that holds a
    /// change the preview could not know, with nobody watching to approve
    /// it. `differences` names each such change.
    #[error(
        "the run needs approval at epoch {resource_epoch}: {differences} ({})",
        worker_end(.worker.as_deref())
    )]
    NeedsApproval {
        resource_epoch: usize,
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
/// error's place in its file, and the key of the atom whose probe failed,
/// as the plan tree tool gives that atom's.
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
        (Some(RunEnding::Aborted { resource_epoch }), result) => Err(NotSucceeded::Aborted {
            resource_epoch: *resource_epoch,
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
            resource_epoch: *resource_epoch,
            differences: ask.unanswered(differences),
            worker: result.err().map(Box::new),
        }),
        (None, Err(error)) => Err(NotSucceeded::NoFinalEvent(Box::new(error))),
        (None, Ok(())) => Err(NotSucceeded::Silent),
    }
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
                epoch: atom.and_then(|atom| atom_epoch.get(&atom.key).copied()),
            }
        })
        .collect()
}

/// Why a run that succeeded as a preview's does gave no change set. Its
/// message is a tool error's text.
#[derive(Error, Debug, PartialEq, Eq)]
enum NoChangeSet {
    /// The stream holds none. A preview that succeeds sends one, on the
    /// line before its final event.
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
        handlers: change_set.handlers().len(),
    }
}

/// The entries of `change_set` in the order the preview tool lists them:
/// each atom that would change or is unknown, in the order of the keys,
/// then each handler that would fire, in the order of the items' paths,
/// then each atom that would not change, in the order of the keys.
///
/// So a list cut to its bound loses first what a reader needs least: the
/// atoms that are as the plan wants them.
fn preview_entries(change_set: &ChangeSet) -> Vec<PreviewEntry> {
    let (settled, open): (Vec<&AtomAnswer>, Vec<&AtomAnswer>) = change_set
        .answers()
        .iter()
        .partition(|answer| matches!(answer.answer, Answer::NoChange {}));
    let handlers = change_set.handlers().iter().map(handler_entry);
    let open = open.into_iter().map(atom_entry);
    let settled = settled.into_iter().map(atom_entry);
    open.chain(handlers).chain(settled).collect()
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
        Answer::Unknown {} => (AnswerWord::Unknown, None, None),
    };
    let mut shortened = Vec::new();
    let change = change.map(|text| shorten("change", &text, &mut shortened));
    PreviewEntry::Atom {
        key: answer.atom.clone(),
        paths: answer.paths.clone(),
        resource_type: answer.resource_type.clone(),
        follows_a_change: answer.follows_a_change,
        answer: word,
        kind,
        change,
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
    let mut shortened = Vec::new();
    let operations = shorten("operations", &operations.join("\n"), &mut shortened);
    PreviewEntry::Handler {
        item: handler.item.clone(),
        atoms: handler.atoms.clone(),
        operations,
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
/// plan, what was found, and that the digest and the counts are of the
/// whole change set, which a list cut to its bound is not.
fn covers(counts: Counts) -> String {
    let found = match (counts.would_change, counts.unknown) {
        (0, 0) => "Nothing would change.".to_owned(),
        (changes, 0) => format!("{changes} atom(s) would change."),
        (changes, unknown) => format!("{changes} atom(s) would change, {unknown} unknown."),
    };
    format!(
        "The whole plan: an answer for each of its {} atom(s). {found} \
         The digest and the counts are of the whole change set, \
         whatever was cut from the list.",
        counts.atoms
    )
}

/// The catalog as the resource types tool returns it: each resource type,
/// as many as make a list of at most `max_bytes`, and the cut.
///
/// Note(cc): the tool takes no argument, so a type that is cut cannot be
/// asked for. The whole catalog fits the bound today, which a test here
/// holds. When a new type puts it over, the tool takes the ids of the types
/// to list.
fn resource_types_listed(max_bytes: usize) -> Result<serde_json::Value, serde_json::Error> {
    let (resource_types, cut) = bound::fit(&lusid_resource::catalog(), max_bytes)?;
    Ok(json!({ "resource_types": resource_types, "cut": cut }))
}

/// A tool's failure, as a result its caller reads. A protocol error would
/// reach most callers without its message (`rmcp` 3.12.1, `src/model.rs`,
/// the doc of `CallToolResult::error`).
fn tool_error(tool: &str, error: impl std::fmt::Display) -> CallToolResult {
    tracing::warn!(tool, %error, "a tool failed");
    CallToolResult::error(vec![ContentBlock::text(error.to_string())])
}

#[tool_router]
impl Server {
    #[tool(
        name = "machines_list",
        description = "List the machines of this lusid project, as `lusid.toml` declares them now. \
            Returns `machines`, the array `lusid machines list --json` prints: for each machine \
            its `id`, `plan` file, `hostname`, `arch`, `os`, and `remote`, which is how lusid reaches it \
            over SSH, or null for a machine reached on this one. Reads `lusid.toml` and nothing else. \
            Changes nothing a plan manages. \
            A list over 24 KiB is cut at a whole machine: `cut` is then `returned` and `total`, \
            how many of how many machines the list holds, and is null for a whole list.",
        annotations(read_only_hint = true)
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
        description = "Show the tree a machine's plan makes: every node of the tree of atoms \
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
            An atom has the `atom` itself and the `epoch` it runs in, and both are null \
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
            What reaching the machine does, by the way. \
            On this machine, the run writes lusid's worker into lusid's cache directory here. \
            In the dev VM, it boots the machine's VM where it is not running, \
            as `lusid preview <machine> --dev` does, \
            and copies into it the worker, and into a directory of the run's own \
            the plan directory, what the plan reads of the project outside that directory, \
            and the plan's secrets where it has any. \
            The secrets go with the VM's own key, which reads them. \
            The run removes its directory at its end, and the worker stays. \
            A VM that does not exist yet is made first, from a cloud image lusid downloads, \
            and the VM is left running. \
            Over SSH, it connects to the machine and stages lusid's own files \
            under /var/lib/lusid there, with sudo for a user other than root: \
            the worker, and in a directory of the run's own the plan directory, \
            what the plan reads of the project outside that directory, \
            and the plan's secrets where it has any. \
            The run removes its directory at its end, and the worker stays. \
            A host key seen for the first time is added to ~/.ssh/known_hosts here. \
            A plan error is a tool error that holds the plan file, the line and the column \
            where the error has a place in the file, and the message. \
            In the dev VM and over SSH the file is the copy on the machine. \
            A list over 24 KiB is cut at a whole node: `cut` is then `returned` and `total`, \
            how many of how many nodes the list holds, and is null for a whole list.",
        annotations(read_only_hint = false)
    )]
    async fn plan_tree(
        &self,
        Parameters(MachineArgs { machine, dev }): Parameters<MachineArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("plan_tree", error)),
        };
        let (events, result) = self.run(config, machine, dev, Extent::Parse).await;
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
            Ok((nodes, cut)) => CallToolResult::structured(json!({ "nodes": nodes, "cut": cut })),
            Err(error) => tool_error(
                "plan_tree",
                format!("failed to encode the tree as JSON: {error}"),
            ),
        })
    }

    #[tool(
        name = "plan_preview",
        description = "Preview what applying a machine's plan would change: \
            the change set of the whole plan, with nothing applied. \
            Takes `machine`, the machine's id in `lusid.toml`, and `dev`, \
            true to run in the machine's dev VM in place of the machine, false where it is not given. \
            How the machine is reached is read from its entry, as `lusid preview <machine>` reads it: \
            over SSH where the entry has a `remote`, and else on this machine, \
            which must then be the machine named. \
            Returns `entries`, the change set as one list. \
            An entry whose `entry` is `atom` is what the preview found for one atom: \
            its `key` and its `paths`, which name the atom as `plan_tree` does, \
            its `resource_type`, and its `answer`, `Change`, `NoChange` or `Unknown`. \
            A `Change` has its `kind`, `Added`, `Removed` or `Modified`, and the `change` as \
            lusid shows it to a person, a file's write as a diff of its text. \
            Both are null for any other answer. \
            `Unknown` is an atom that cannot be probed until something it requires is applied, \
            such as a program its probe runs: nothing says whether it would change. \
            `follows_a_change` is true where an apply would probe the atom after a change \
            of an earlier epoch. The answer is then a prediction, which that change may alter. \
            An entry whose `entry` is `handler` is a plan item whose `on_change` handlers \
            would fire: its `item`, the item's path, the `atoms` whose change fires it, \
            by their keys, and its `operations` as lusid shows them to a person, \
            with a newline between one and the next. \
            The list holds each atom that would change or is unknown, in the order of the keys, \
            then each handler, in the order of the items' paths, \
            then each atom that would not change. \
            `digest` names the change set, as `sha256:` and 64 hex digits: \
            the digest `lusid preview <machine>` gives for the same plan and the same machine, \
            with `--dev` where `dev` is true. \
            `counts` holds how many `atoms` the plan has, how many `would_change`, \
            how many are `unknown`, and how many `handlers` would fire. \
            The digest and the counts are of the whole change set, whatever was cut \
            from the list, and `covers` says so in a sentence. \
            The run is a preview: it probes every atom of every epoch and runs no operation. \
            A probe reads the machine, and the probe of a `@resource/command` atom runs \
            the command the plan gives it as `is_installed`. \
            The run asks for no approval, and this tool can give none. \
            Changes nothing a plan manages. \
            What reaching the machine does, by the way. \
            On this machine, the run writes lusid's worker into lusid's cache directory here. \
            In the dev VM, it boots the machine's VM where it is not running, \
            as `lusid preview <machine> --dev` does, \
            and copies into it the worker, and into a directory of the run's own \
            the plan directory, what the plan reads of the project outside that directory, \
            and the plan's secrets where it has any. \
            The secrets go with the VM's own key, which reads them. \
            The run removes its directory at its end, and the worker stays. \
            A VM that does not exist yet is made first, from a cloud image lusid downloads, \
            and the VM is left running. \
            Over SSH, it connects to the machine and stages lusid's own files \
            under /var/lib/lusid there, with sudo for a user other than root: \
            the worker, and in a directory of the run's own the plan directory, \
            what the plan reads of the project outside that directory, \
            and the plan's secrets where it has any. \
            The run removes its directory at its end, and the worker stays. \
            A host key seen for the first time is added to ~/.ssh/known_hosts here. \
            A file's diff holds the text the file has on the machine and the text the plan \
            would write. A file whose contents are a secret is shown by its length and its hash. \
            A run that failed is a tool error that holds the message: a plan error with its \
            place in the plan file, and a failed probe with its atom's key. \
            A text that is over 4 KiB as a JSON string, a `change` or an `operations`, \
            is cut to its first 4 KiB, \
            and the entry's `shortened` then holds its `field` and its whole length in `bytes`. \
            A list over 24 KiB is cut at a whole entry: `cut` is then `returned` and `total`, \
            how many of how many entries the list holds, and is null for a whole list.",
        annotations(read_only_hint = false)
    )]
    async fn plan_preview(
        &self,
        Parameters(MachineArgs { machine, dev }): Parameters<MachineArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("plan_preview", error)),
        };
        let (events, result) = self.run(config, machine, dev, Extent::Preview).await;
        if let Err(ending) = succeeded(&events, result) {
            return Ok(tool_error("plan_preview", ending));
        }
        let change_set = match previewed(events) {
            Ok(change_set) => change_set,
            Err(error) => return Ok(tool_error("plan_preview", error)),
        };
        let counts = counts(&change_set);
        let entries = preview_entries(&change_set);
        Ok(match bound::fit(&entries, bound::MAX_LIST_BYTES) {
            Ok((entries, cut)) => CallToolResult::structured(json!({
                "entries": entries,
                "cut": cut,
                "digest": change_set.digest(),
                "counts": counts,
                "covers": covers(counts),
            })),
            Err(error) => tool_error(
                "plan_preview",
                format!("failed to encode the change set as JSON: {error}"),
            ),
        })
    }

    #[tool(
        name = "resource_types",
        description = "List the resource types a lusid plan can declare, each with the params it takes. \
            Takes no argument, reaches no machine and reads no project: \
            the list is lusid's own, the same for every project. \
            Returns `resource_types`, in the order of their ids: for each its `resource_type`, \
            the id a plan item names as `module: \"@resource/<id>\"`, \
            its `means`, what the type manages, and its `shapes`. \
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
            how many of how many types the list holds, and is null for a whole list.",
        annotations(read_only_hint = true)
    )]
    async fn resource_types(&self) -> Result<CallToolResult, ErrorData> {
        Ok(match resource_types_listed(bound::MAX_LIST_BYTES) {
            Ok(listed) => CallToolResult::structured(listed),
            Err(error) => tool_error(
                "resource_types",
                format!("failed to encode the resource types as JSON: {error}"),
            ),
        })
    }
}

#[tool_handler(name = "lusid")]
impl ServerHandler for Server {}

#[cfg(test)]
mod tests {
    use lusid_apply_stdio::{Difference, EpochAsk, SourcePosition, SourceSpan, Unapproved};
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
        let aborted = ended(RunEnding::Aborted { resource_epoch: 2 });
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
            (
                succeeded(&aborted, exited(130)),
                "the run was aborted at epoch 2 (lusid-apply exited with code 130)",
            ),
            (
                succeeded(&needs_approval, exited(4)),
                "the run needs approval at epoch 2: command:web/migrate would change, \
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

    #[test]
    fn the_entries_are_what_may_change_then_the_handlers_then_what_would_not_change() {
        // In the order of the keys: `/srv/a` as the plan wants it, `/srv/b`
        // to remove, `/srv/c` unknown, `/srv/d` as the plan wants it.
        let change_set = ChangeSet::new(
            vec![
                AtomAnswer::new(&absent("/srv/a", "a"), false, None),
                AtomAnswer::new(&absent("/srv/b", "web/b"), false, Some(remove("/srv/b"))),
                AtomAnswer::unknown(&absent("/srv/c", "c"), true),
                AtomAnswer::new(&absent("/srv/d", "d"), true, None),
            ],
            vec![FiredHandler {
                item: "web/b".parse().expect("a path"),
                atoms: vec![AtomKey::new("file", "/srv/b")],
                operations: vec![reload("nginx"), reload("php-fpm")],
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
                    answer,
                    kind,
                    change: change.map(str::to_owned),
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
                handlers: 1
            }
        );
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
        let of = |would_change, unknown| {
            covers(Counts {
                atoms: 7,
                would_change,
                unknown,
                handlers: 0,
            })
        };
        let whole = "The digest and the counts are of the whole change set, \
                     whatever was cut from the list.";

        assert_eq!(
            of(0, 0),
            format!(
                "The whole plan: an answer for each of its 7 atom(s). Nothing would change. {whole}"
            )
        );
        assert_eq!(
            of(2, 0),
            format!(
                "The whole plan: an answer for each of its 7 atom(s). 2 atom(s) would change. {whole}"
            )
        );
        assert_eq!(
            of(0, 3),
            format!(
                "The whole plan: an answer for each of its 7 atom(s). \
                 0 atom(s) would change, 3 unknown. {whole}"
            )
        );
    }

    #[test]
    fn the_whole_catalog_is_within_the_bound_and_a_cut_catalog_says_so() {
        let bytes = |listed: &serde_json::Value| listed["resource_types"].to_string().len();
        let total = lusid_resource::catalog().len();

        let whole = resource_types_listed(bound::MAX_LIST_BYTES).expect("encode");
        // One byte less than the whole list takes.
        let short = bytes(&whole) - 1;
        let cut = resource_types_listed(short).expect("encode");

        assert_eq!(whole["cut"], json!(null));
        assert_eq!(
            whole["resource_types"].as_array().map(Vec::len),
            Some(total)
        );
        assert!(
            bytes(&whole) <= bound::MAX_LIST_BYTES,
            "the whole catalog is {} bytes",
            bytes(&whole)
        );
        assert_eq!(
            cut["cut"],
            json!({ "returned": total - 1, "total": total }),
            "the last type is left out, and the result says so"
        );
        let types = |listed: &serde_json::Value| listed["resource_types"].as_array().cloned();
        assert_eq!(
            types(&cut),
            types(&whole).map(|types| types[..total - 1].to_vec()),
            "the first types, each whole"
        );
        assert!(bytes(&cut) <= short);
    }
}
