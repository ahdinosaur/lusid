//! `lusid mcp`: a Model Context Protocol server over stdin and stdout, for
//! an agent to read a project through.
//!
//! Stdout carries the protocol and nothing else, so nothing here prints:
//! the log goes to stderr, as for every command.
//!
//! Every tool changes nothing a plan manages, and its description says so
//! in those words. A tool is a `#[tool]` method of [`Server`]. It reads the
//! project through [`Server::project`], bounds its list through
//! [`bound::fit`], and answers a failure of its own with [`tool_error`].
//!
//! A tool that needs a machine's plan read runs the worker through
//! [`Server::run`], which returns the run's events, and reads how the run
//! ended through [`succeeded`]. No run is told `--yes`, and the reader of
//! its events answers an epoch that asks with an abort, so no tool can
//! apply one.

mod bound;

use std::collections::{BTreeMap, HashMap};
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

use lusid_apply_stdio::{AppUpdate, RunEnding, RunError, RunErrorKind};
use lusid_plan::{Atom, PlanFlatTree, PlanFlatTreeNode, PlanMeta, PlanPath, PlanTree};
use lusid_render::{DiffOptions, render_change};
use lusid_resource::{AtomKey, ChangeKind, ResourceChange, ResourceChangeTrait};

use crate::config::{Config, ConfigError};
use crate::reach::{Approval, Mode};
use crate::tui::{TuiError, kind_word, placed};
use crate::worker::WorkerFailure;
use crate::{AppError, Renderer};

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
    /// write the same files: the worker in the cache here, and what a
    /// remote run stages on its machine.
    one_run: Mutex<()>,
}

/// How a tool reaches a machine, by the word of the `lusid` command that
/// reaches it that way.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "lowercase")]
enum Via {
    /// Run on this machine, which must be the machine named.
    Local,

    /// Run in the machine's dev VM.
    Dev,

    /// Run on the machine itself, over SSH.
    Remote,
}

/// What a tool that reaches a machine takes.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct MachineArgs {
    /// The machine's id in `lusid.toml`, as `machines_list` gives it.
    machine: String,

    /// The way to reach the machine.
    via: Via,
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

    /// The worker goes on as an apply does, epoch by epoch, to the first
    /// epoch that asks to be applied, where it is told no. A plan with no
    /// such epoch is probed to its end.
    FirstAsk,
}

/// One atom a preview's epoch would change.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct PreviewedChange {
    /// The atom's key, as the plan tree tool gives it. A name is whole or
    /// it is no name, so neither it nor a path is ever cut: an item they
    /// put over the list's bound is left out, as [`bound::fit`] says.
    key: AtomKey,

    /// The path of each plan item that declares the atom.
    paths: Vec<PlanPath>,

    /// The atom, as lusid shows it to a person.
    atom: String,

    kind: ChangeKind,

    /// The change, as lusid shows it to a person: a file's write as a diff
    /// of its text.
    change: String,

    /// Each text above that was cut to fit [`bound::MAX_TEXT_BYTES`].
    shortened: Vec<Shortened>,
}

/// What an item says of a text of its own that was cut.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct Shortened {
    /// The key of the text in the item.
    field: &'static str,

    /// The whole text's length.
    bytes: usize,
}

/// What a preview's run found.
#[derive(Debug, PartialEq, Eq)]
struct Preview {
    /// The first changing epoch, which is the one that asked, and `None`
    /// where no epoch asked: nothing would change.
    epoch: Option<usize>,

    /// How many epochs the plan has.
    epochs_total: usize,

    /// How many plan items would run their `on_change` handlers at the end
    /// of `epoch`.
    handlers_pending: usize,

    /// The atoms `epoch` would change, in the tree's order.
    changes: Vec<PreviewedChange>,
}

impl Server {
    /// The project as `lusid.toml` stands now.
    async fn project(&self) -> Result<Config, ConfigError> {
        self.at_start.reload().await
    }

    /// Run the worker for the machine `machine_id` names, reached `via`,
    /// as far as `extent` says. Returns the events the worker wrote, which
    /// hold the final event of a run that failed too, and how the run
    /// ended.
    ///
    /// The worker is never told `--yes`, so it asks before the first
    /// operation of any epoch, and the reader of its events says no
    /// ([`Renderer::Events`]). Nothing here can say yes.
    async fn run(
        &self,
        config: Config,
        machine_id: String,
        via: Via,
        extent: Extent,
    ) -> (Vec<AppUpdate>, Result<(), AppError>) {
        let _one_run = self.one_run.lock().await;
        let mut events = Vec::new();
        let renderer = Renderer::<tokio::io::Sink>::Events(&mut events);
        let secrets_dir = self.secrets_dir.clone();
        let identity_path = self.identity_path.clone();
        let mode = match extent {
            Extent::Parse => Mode::Parse,
            Extent::FirstAsk => Mode::Apply {
                approval: Approval::Asked {
                    selection: Vec::new(),
                },
            },
        };
        let result = match via {
            Via::Local => match config.this_machine(&machine_id) {
                Ok(machine) => {
                    crate::cmd_local_apply(
                        config,
                        machine,
                        secrets_dir,
                        identity_path,
                        mode,
                        renderer,
                    )
                    .await
                }
                Err(error) => Err(error.into()),
            },
            Via::Dev => {
                crate::cmd_dev_apply(
                    config,
                    machine_id,
                    secrets_dir,
                    identity_path,
                    mode,
                    renderer,
                )
                .await
            }
            Via::Remote => {
                crate::cmd_remote_apply(
                    config,
                    machine_id,
                    secrets_dir,
                    identity_path,
                    mode,
                    renderer,
                )
                .await
            }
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
    }
}

/// The code a worker exits with when it was told no at an epoch's confirm
/// (`lusid-apply/src/main.rs`, `exit_code`).
const WORKER_TOLD_NO: i32 = 130;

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

/// The epoch a preview's run was told no at, read from its final event
/// and from how its worker ended, `result`: both must say so. `None` is a
/// run that succeeded, where no epoch asked.
///
/// A run that the reader of its events told no is the preview that worked:
/// its final event says it was aborted, and its worker exited
/// [`WORKER_TOLD_NO`]. Any ending but these two is an `Err`.
fn told_no_at(
    events: &[AppUpdate],
    result: Result<(), AppError>,
) -> Result<Option<usize>, NotSucceeded> {
    match succeeded(events, result) {
        Ok(()) => Ok(None),
        Err(NotSucceeded::Aborted {
            resource_epoch,
            worker: Some(worker),
        }) if matches!(
            *worker,
            AppError::Tui(TuiError::Worker(WorkerFailure::Exited {
                code: WORKER_TOLD_NO
            }))
        ) =>
        {
            Ok(Some(resource_epoch))
        }
        Err(ending) => Err(ending),
    }
}

/// Why a run that ended as a preview's does gave no preview. Its message
/// is a tool error's text.
#[derive(Error, Debug)]
enum NoPreview {
    /// The run went to its end and says it changed the machine. No run of
    /// a tool is told `--yes`, so no worker should get that far.
    #[error(
        "the run ended as succeeded and says the plan changed the machine, \
         though no epoch of it was approved"
    )]
    Changed,

    /// The stream holds no such event.
    #[error("the run ended as a preview's does, and its stream lacks {0}")]
    Lacks(&'static str),
}

/// What a preview's run found, read from its events. `told_no_at` is the
/// epoch the run was told no at ([`told_no_at`]).
fn preview(events: Vec<AppUpdate>, told_no_at: Option<usize>) -> Result<Preview, NoPreview> {
    let mut tree = None;
    let mut epochs_total = None;
    let mut asked = None;
    let mut changed = Vec::new();
    let mut said_changed = false;
    let mut atom_epoch = AtomEpochs::new();
    for event in events {
        match event {
            // The worker sends the whole tree once.
            AppUpdate::ResourcesNode { tree: at } => tree = Some(at),
            AppUpdate::PipelineInfo {
                resource_epochs_total,
                atom_epoch: of,
            } => {
                epochs_total = Some(resource_epochs_total);
                atom_epoch = of;
            }
            AppUpdate::ResourceChangesNode {
                atom,
                change: Some(change),
            } => changed.push((atom, change)),
            AppUpdate::EpochReady {
                resource_epoch,
                summary,
            } => asked = Some((resource_epoch, summary.handlers_pending)),
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes }) => said_changed = had_changes,
            _ => {}
        }
    }
    let tree = PlanFlatTree::from(tree.ok_or(NoPreview::Lacks("the tree of its atoms"))?);
    let epochs_total = epochs_total.ok_or(NoPreview::Lacks("the count of its epochs"))?;

    // An epoch that would change nothing does not ask, so every change the
    // stream holds is the asking epoch's.
    let (epoch, handlers_pending) = match (told_no_at, asked) {
        (None, _) if said_changed || !changed.is_empty() => return Err(NoPreview::Changed),
        (None, _) => (None, 0),
        (Some(told_no_at), Some((epoch, handlers_pending))) if epoch == told_no_at => {
            (Some(epoch), handlers_pending)
        }
        (Some(_), _) => return Err(NoPreview::Lacks("the epoch that asked to be applied")),
    };
    debug_assert!(
        changed
            .iter()
            .all(|(atom, _)| atom_epoch.get(atom).copied() == epoch),
        "a change of an atom outside epoch {epoch:?}, the one that asked",
    );

    // A change names its atom by key. The tree holds the atom, and gives
    // the changes their order: where each atom stands in it.
    let atoms: HashMap<&AtomKey, (usize, &Atom)> = tree
        .nodes_indexed()
        .filter_map(|(index, node)| match node {
            PlanFlatTreeNode::Leaf { node: atom, .. } => Some((&atom.key, (index, atom))),
            PlanFlatTreeNode::Branch { .. } => None,
        })
        .collect();
    let mut changed: Vec<(usize, &Atom, ResourceChange)> = changed
        .into_iter()
        .map(|(key, change)| {
            let (index, atom) = atoms
                .get(&key)
                .ok_or(NoPreview::Lacks("the atom of a change"))?;
            Ok((*index, *atom, change))
        })
        .collect::<Result<_, _>>()?;
    changed.sort_by_key(|(index, _, _)| *index);
    let changes = changed
        .into_iter()
        .map(|(_, atom, change)| previewed_change(atom, &change))
        .collect();
    Ok(Preview {
        epoch,
        epochs_total,
        handlers_pending,
        changes,
    })
}

/// `change`, which `atom` would make, as a preview lists it: the atom's
/// key and its paths whole, and each of its texts cut to
/// [`bound::MAX_TEXT_BYTES`].
fn previewed_change(atom: &Atom, change: &ResourceChange) -> PreviewedChange {
    let texts = [
        ("atom", atom.resource.to_string()),
        (
            "change",
            render_change(change, DiffOptions::default()).to_plain_string(),
        ),
    ];
    let mut shortened = Vec::new();
    let [atom_text, change_text] = texts.map(|(field, text)| {
        let (text, whole) = bound::shorten(&text, bound::MAX_TEXT_BYTES);
        shortened.extend(whole.map(|bytes| Shortened { field, bytes }));
        text
    });
    PreviewedChange {
        key: atom.key.clone(),
        paths: atom.paths.clone(),
        atom: atom_text,
        kind: change.kind(),
        change: change_text,
        shortened,
    }
}

/// What a preview covers, in a sentence for its reader: the first changing
/// epoch `epoch` of `epochs_total` and nothing after it, or the whole plan
/// where nothing would change.
fn covers(epoch: Option<usize>, epochs_total: usize) -> String {
    match epoch {
        Some(epoch) => format!(
            "The first changing epoch only: epoch {epoch} of the plan's {epochs_total}, \
             counted from 0. \
             Every epoch before it was probed and would change nothing. \
             No epoch after it was probed, since what it would change \
             depends on this one being applied."
        ),
        None => format!(
            "The whole plan: every atom of every epoch was probed, {epochs_total} in all, \
             and nothing would change."
        ),
    }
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
            its `id`, `plan` file, `hostname`, `arch`, `os`, and `remote`, which is how a remote \
            command reaches it, or null. Reads `lusid.toml` and nothing else. \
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
            Takes `machine`, the machine's id in `lusid.toml`, and `via`, the way to reach it: \
            `local`, `dev` or `remote`. \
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
            `local` runs lusid's worker on this machine, \
            and writes the worker into lusid's cache directory here. \
            The machine named must be this one. \
            `dev` boots the machine's VM where it is not running, as `lusid dev parse` does, \
            and copies into it the worker, the plan directory, \
            and the plan's secrets where it has any, which stay there. \
            The secrets go with the VM's own key, which reads them. \
            A VM that does not exist yet is made first, from a cloud image lusid downloads, \
            and the VM is left running. \
            `remote` connects to the machine over SSH and stages lusid's own files \
            under /var/lib/lusid there, with sudo for a user other than root: \
            the worker, the plan directory, and the plan's secrets where it has any. \
            The secrets are cleared afterwards, and the worker and the plan directory stay. \
            A host key seen for the first time is added to ~/.ssh/known_hosts here. \
            A plan error is a tool error that holds the plan file, the line and the column \
            where the error has a place in the file, and the message. \
            On `dev` and `remote` the file is the copy on the machine. \
            A list over 24 KiB is cut at a whole node: `cut` is then `returned` and `total`, \
            how many of how many nodes the list holds, and is null for a whole list.",
        annotations(read_only_hint = false)
    )]
    async fn plan_tree(
        &self,
        Parameters(MachineArgs { machine, via }): Parameters<MachineArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("plan_tree", error)),
        };
        let (events, result) = self.run(config, machine, via, Extent::Parse).await;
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
        description = "Preview what applying a machine's plan would change first: \
            the changes of the plan's first changing epoch, with nothing applied. \
            Takes `machine`, the machine's id in `lusid.toml`, and `via`, the way to reach it: \
            `local`, `dev` or `remote`. \
            Returns `changes`, in the order of their atoms in the tree: for each atom that epoch \
            would change its `key` and its `paths`, which name the atom as `plan_tree` does, \
            the `atom` as lusid shows it to a person, \
            the `kind` of change, `Added`, `Removed` or `Modified`, and the `change` as lusid \
            shows it to a person, a file's write as a diff of its text. \
            `epoch` is the first changing epoch, counted from 0, `epochs_total` how many epochs \
            the plan has, and `handlers_pending` how many plan items would run their `on_change` \
            handlers at that epoch's end. \
            `covers` says in a sentence what the result covers: that epoch only. \
            No later epoch is probed, since what it would change depends on that one \
            being applied. \
            Where nothing would change, `changes` is empty, `epoch` is null, \
            and `covers` says that the whole plan was probed. \
            The run probes the machine and runs no operation: \
            it is told no at the first epoch that asks to be applied, and ends there. \
            A probe reads the machine, and the probe of a `@resource/command` atom runs \
            the command the plan gives it as `is_installed`. \
            Changes nothing a plan manages. \
            What reaching the machine does, by the way. \
            `local` runs lusid's worker on this machine, \
            and writes the worker into lusid's cache directory here. \
            The machine named must be this one. \
            `dev` boots the machine's VM where it is not running, as `lusid dev apply` does, \
            and copies into it the worker, the plan directory, \
            and the plan's secrets where it has any, which stay there. \
            The secrets go with the VM's own key, which reads them. \
            A VM that does not exist yet is made first, from a cloud image lusid downloads, \
            and the VM is left running. \
            `remote` connects to the machine over SSH and stages lusid's own files \
            under /var/lib/lusid there, with sudo for a user other than root: \
            the worker, the plan directory, and the plan's secrets where it has any. \
            The secrets are cleared afterwards, and the worker and the plan directory stay. \
            A host key seen for the first time is added to ~/.ssh/known_hosts here. \
            A file's diff holds the text the file has on the machine and the text the plan \
            would write. A file whose contents are a secret is shown by its length and its hash. \
            A run that failed is a tool error that holds the message: a plan error with its \
            place in the plan file, and a failed probe with its atom's key. \
            A text that is over 4 KiB as a JSON string, an `atom` or a `change`, \
            is cut to its first 4 KiB, \
            and the item's `shortened` then holds its `field` and its whole length in `bytes`. \
            A list over 24 KiB is cut at a whole change: `cut` is then `returned` and `total`, \
            how many of how many changes the list holds, and is null for a whole list.",
        annotations(read_only_hint = false)
    )]
    async fn plan_preview(
        &self,
        Parameters(MachineArgs { machine, via }): Parameters<MachineArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("plan_preview", error)),
        };
        let (events, result) = self.run(config, machine, via, Extent::FirstAsk).await;
        let told_no_at = match told_no_at(&events, result) {
            Ok(told_no_at) => told_no_at,
            Err(ending) => return Ok(tool_error("plan_preview", ending)),
        };
        let preview = match preview(events, told_no_at) {
            Ok(preview) => preview,
            Err(error) => return Ok(tool_error("plan_preview", error)),
        };
        Ok(match bound::fit(&preview.changes, bound::MAX_LIST_BYTES) {
            Ok((changes, cut)) => CallToolResult::structured(json!({
                "changes": changes,
                "cut": cut,
                "epoch": preview.epoch,
                "epochs_total": preview.epochs_total,
                "handlers_pending": preview.handlers_pending,
                "covers": covers(preview.epoch, preview.epochs_total),
            })),
            Err(error) => tool_error(
                "plan_preview",
                format!("failed to encode the changes as JSON: {error}"),
            ),
        })
    }
}

#[tool_handler(name = "lusid")]
impl ServerHandler for Server {}

#[cfg(test)]
mod tests {
    use lusid_apply_stdio::{EpochSummary, SourcePosition, SourceSpan};
    use lusid_operation::operations::file::FilePath;
    use lusid_resource::Resource;
    use lusid_resource::file::{FileChange, FileResource};

    use super::*;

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
                    file: "/project/plan.lusid".to_owned(),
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
                "the run failed (plan): /project/plan.lusid:7:14: no such state \
                 (lusid-apply exited with code 1)",
            ),
            (
                succeeded(&plan_error, Ok(())),
                "the run failed (plan): /project/plan.lusid:7:14: no such state \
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

    /// The events of a run over a plan of two epochs and one atom, the
    /// file `/srv/www` held absent, with `rest` after its tree.
    fn probed(rest: Vec<AppUpdate>) -> Vec<AppUpdate> {
        let resource = Resource::File(FileResource::Absent {
            path: FilePath::new("/srv/www"),
            sudo: false,
        });
        let atom = PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: Atom::of(resource, "www".parse().expect("the test's path is one")),
        };
        let mut events = vec![
            AppUpdate::ResourcesNode {
                tree: PlanTree::Branch {
                    meta: PlanMeta::default(),
                    children: vec![atom],
                },
            },
            AppUpdate::PipelineInfo {
                resource_epochs_total: 2,
                atom_epoch: BTreeMap::from([(www(), 0)]),
            },
        ];
        events.extend(rest);
        events
    }

    /// The key of the atom of [`probed`].
    fn www() -> AtomKey {
        AtomKey::new("file", "/srv/www")
    }

    /// The atom of [`probed`] would be removed.
    fn would_remove() -> AppUpdate {
        AppUpdate::ResourceChangesNode {
            atom: www(),
            change: Some(ResourceChange::File(FileChange::Remove {
                path: FilePath::new("/srv/www"),
                sudo: false,
            })),
        }
    }

    /// Epoch 0 asks to be applied.
    fn asks() -> AppUpdate {
        AppUpdate::EpochReady {
            resource_epoch: 0,
            summary: EpochSummary {
                atoms_total: 1,
                atoms_changed: 1,
                handlers_pending: 1,
                change_labels: Vec::new(),
                truncated_count: 0,
            },
        }
    }

    fn told_no() -> AppUpdate {
        AppUpdate::RunEnded(RunEnding::Aborted { resource_epoch: 0 })
    }

    /// What the preview tool makes of a run: its preview, or the text of
    /// its tool error.
    fn previewed(events: Vec<AppUpdate>, result: Result<(), AppError>) -> Result<Preview, String> {
        let told_no_at = told_no_at(&events, result).map_err(|ending| ending.to_string())?;
        preview(events, told_no_at).map_err(|error| error.to_string())
    }

    #[test]
    fn a_run_told_no_at_the_epoch_that_asked_is_the_preview_of_that_epoch() {
        let events = probed(vec![would_remove(), asks(), told_no()]);

        let preview = previewed(events, exited(WORKER_TOLD_NO)).expect("a preview");

        assert_eq!(
            preview,
            Preview {
                epoch: Some(0),
                epochs_total: 2,
                handlers_pending: 1,
                changes: vec![PreviewedChange {
                    key: www(),
                    paths: vec!["www".parse().expect("the test's path is one")],
                    atom: "FileAbsent(/srv/www)".to_owned(),
                    kind: ChangeKind::Removed,
                    change: "File::Remove(path = /srv/www)".to_owned(),
                    shortened: Vec::new(),
                }],
            }
        );
    }

    #[test]
    fn a_run_that_ended_with_no_change_is_a_preview_of_nothing() {
        let events = probed(vec![AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: false,
        })]);

        let preview = previewed(events, Ok(())).expect("a preview");

        assert_eq!(
            preview,
            Preview {
                epoch: None,
                epochs_total: 2,
                handlers_pending: 0,
                changes: Vec::new(),
            }
        );
    }

    #[test]
    fn a_run_that_ended_any_other_way_is_no_preview() {
        let aborted = || probed(vec![would_remove(), asks(), told_no()]);
        let cases = [
            // Aborted, by a worker that did not exit as one told no.
            (
                previewed(aborted(), exited(1)),
                "the run was aborted at epoch 0 (lusid-apply exited with code 1)",
            ),
            (
                previewed(aborted(), Ok(())),
                "the run was aborted at epoch 0 (lusid-apply exited with code 0)",
            ),
            // Aborted, at an epoch that never asked.
            (
                previewed(
                    probed(vec![would_remove(), told_no()]),
                    exited(WORKER_TOLD_NO),
                ),
                "the run ended as a preview's does, \
                 and its stream lacks the epoch that asked to be applied",
            ),
            // Run to its end, with a change made.
            (
                previewed(
                    probed(vec![AppUpdate::RunEnded(RunEnding::Succeeded {
                        had_changes: true,
                    })]),
                    Ok(()),
                ),
                "the run ended as succeeded and says the plan changed the machine, \
                 though no epoch of it was approved",
            ),
            // No tree to name a change's atom by.
            (
                previewed(
                    vec![would_remove(), asks(), told_no()],
                    exited(WORKER_TOLD_NO),
                ),
                "the run ended as a preview's does, and its stream lacks the tree of its atoms",
            ),
        ];
        for (preview, words) in cases {
            assert_eq!(preview.expect_err(words), words);
        }
    }

    #[test]
    fn a_previewed_change_cuts_a_long_text_and_says_which() {
        let path = "/srv/".to_owned() + &"w".repeat(bound::MAX_TEXT_BYTES);
        let resource = Resource::File(FileResource::Absent {
            path: FilePath::new(path.clone()),
            sudo: false,
        });
        let atom = Atom::of(resource, "www".parse().expect("the test's path is one"));
        let change = ResourceChange::File(FileChange::Remove {
            path: FilePath::new(path.clone()),
            sudo: false,
        });

        let previewed = previewed_change(&atom, &change);

        // A name is never cut.
        assert_eq!(previewed.key, AtomKey::new("file", path));
        assert_eq!(previewed.paths, atom.paths);
        assert_eq!(previewed.atom.len(), bound::MAX_TEXT_BYTES);
        assert_eq!(previewed.change.len(), bound::MAX_TEXT_BYTES);
        assert_eq!(
            previewed.shortened,
            [
                Shortened {
                    field: "atom",
                    bytes: "FileAbsent()".len() + 5 + bound::MAX_TEXT_BYTES
                },
                Shortened {
                    field: "change",
                    bytes: "File::Remove(path = )".len() + 5 + bound::MAX_TEXT_BYTES
                },
            ]
        );
    }
}
