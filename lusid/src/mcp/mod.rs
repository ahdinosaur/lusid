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
//! [`Server::parse`], which returns the run's events, and reads how the run
//! ended through [`succeeded`].

mod bound;

use std::collections::HashMap;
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

use lusid_apply_stdio::{AppUpdate, RunEnding, RunError};
use lusid_plan::{PlanFlatTree, PlanFlatTreeNode, PlanMeta, PlanTree};
use lusid_resource::Resource;

use crate::config::{Config, ConfigError};
use crate::tui::{kind_word, placed};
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

/// What the plan tree tool takes.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct PlanTreeArgs {
    /// The machine's id in `lusid.toml`, as `machines_list` gives it.
    machine: String,

    /// The way to reach the machine.
    via: Via,
}

/// One node of a plan's tree, as the plan tree tool lists it.
#[derive(Debug, Serialize)]
struct TreeNode<'tree> {
    /// The node's place in the tree's arena, which is how the stream names
    /// it.
    index: usize,

    /// The index of the branch that holds the node, and `None` for the
    /// root.
    parent: Option<usize>,

    meta: &'tree PlanMeta,

    /// The atom, and `None` for a branch.
    atom: Option<&'tree Resource>,

    /// The resource epoch the atom runs in, and `None` for a branch.
    epoch: Option<usize>,
}

impl Server {
    /// The project as `lusid.toml` stands now.
    async fn project(&self) -> Result<Config, ConfigError> {
        self.at_start.reload().await
    }

    /// Run the worker for the machine `machine_id` names, reached `via`,
    /// to parse its plan and no more. Returns the events the worker wrote,
    /// which hold the final event of a run that failed too, and how the
    /// run ended.
    ///
    /// The worker is not told `--yes`. Should one ever go on past the
    /// parse, it asks before its first operation, and the reader of its
    /// events says no ([`Renderer::Events`]).
    async fn parse(
        &self,
        config: Config,
        machine_id: String,
        via: Via,
    ) -> (Vec<AppUpdate>, Result<(), AppError>) {
        let _one_run = self.one_run.lock().await;
        let mut events = Vec::new();
        let renderer = Renderer::<tokio::io::Sink>::Events(&mut events);
        let secrets_dir = self.secrets_dir.clone();
        let identity_path = self.identity_path.clone();
        let (parse_only, yes) = (true, false);
        let result = match via {
            Via::Local => match config.this_machine(&machine_id) {
                Ok(machine) => {
                    crate::cmd_local_apply(
                        config,
                        machine,
                        secrets_dir,
                        identity_path,
                        parse_only,
                        renderer,
                        yes,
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
                    parse_only,
                    renderer,
                    yes,
                )
                .await
            }
            Via::Remote => {
                crate::cmd_remote_apply(
                    config,
                    machine_id,
                    secrets_dir,
                    identity_path,
                    parse_only,
                    renderer,
                    yes,
                )
                .await
            }
        };
        (events, result)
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
    /// before its message.
    #[error(
        "the run failed ({}): {} ({})",
        kind_word(&.error.kind),
        placed(&.error.kind, &.error.message),
        worker_end(.worker)
    )]
    Failed {
        error: RunError,
        #[source]
        worker: Option<Box<AppError>>,
    },

    /// The final event says the run stopped at an epoch's confirm.
    #[error("the run was aborted at epoch {resource_epoch} ({})", worker_end(.worker))]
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

/// How a run's worker ended, in words, for an error that holds the run's
/// own failure as `worker`.
fn worker_end(worker: &Option<Box<AppError>>) -> String {
    match worker {
        None => "lusid-apply exited with code 0".to_owned(),
        Some(error) => error.to_string(),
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
            error: error.clone(),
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
/// by its index. `None` for events that lack either.
fn parsed_tree(events: Vec<AppUpdate>) -> Option<(PlanTree<Resource>, AtomEpochs)> {
    let mut tree = None;
    let mut atom_epoch = None;
    for event in events {
        match event {
            // The worker sends the whole tree once, at the root.
            AppUpdate::ResourcesNode { index: 0, tree: at } => tree = Some(at),
            AppUpdate::PipelineInfo { atom_epoch: of, .. } => atom_epoch = Some(of),
            _ => {}
        }
    }
    tree.zip(atom_epoch)
}

/// The resource epoch of each atom, by the atom's index.
type AtomEpochs = HashMap<usize, usize>;

/// The nodes of `tree` in the order of their indices. The worker numbers
/// the nodes as this arena does, from the root down, so a node comes after
/// its parent.
fn tree_nodes<'tree>(
    tree: &'tree PlanFlatTree<Resource>,
    atom_epoch: &AtomEpochs,
) -> Vec<TreeNode<'tree>> {
    let parent_of = tree.parent_of();
    // A list cut to its bound must hold the parent of each node it holds.
    debug_assert!(parent_of.iter().all(|(child, parent)| parent < child));
    tree.nodes_indexed()
        .map(|(index, node)| {
            let (meta, atom) = match node {
                PlanFlatTreeNode::Branch { meta, .. } => (meta, None),
                PlanFlatTreeNode::Leaf { meta, node } => (meta, Some(node)),
            };
            TreeNode {
                index,
                parent: parent_of.get(&index).copied(),
                meta,
                atom,
                epoch: atom_epoch.get(&index).copied(),
            }
        })
        .collect()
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
            Returns `nodes`, in the tree's own order: for each node its `index`, which is how \
            lusid's event stream names it, its `parent`'s index, or null for the root, \
            and its `meta`, the `id`, `requires`, `required_by` and `handlers` the plan gives it. \
            An atom has the `atom` itself and the `epoch` it runs in, and both are null \
            for a branch. \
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
        Parameters(PlanTreeArgs { machine, via }): Parameters<PlanTreeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let config = match self.project().await {
            Ok(config) => config,
            Err(error) => return Ok(tool_error("plan_tree", error)),
        };
        let (events, result) = self.parse(config, machine, via).await;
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
}

#[tool_handler(name = "lusid")]
impl ServerHandler for Server {}

#[cfg(test)]
mod tests {
    use lusid_apply_stdio::{RunErrorKind, SourcePosition, SourceSpan};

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
}
