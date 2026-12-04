//! Pipeline orchestrator. Public surface: [`apply`] + [`ApplyOptions`].
//! See the crate README for the phase-by-phase pipeline.
//!
//! Stdout is reserved for the newline-delimited [`AppUpdate`] protocol;
//! human-facing output goes to stderr via `tracing`. The stream's first
//! line is its version, [`AppUpdate::StreamVersion`], every line carries a
//! sequence number, and the last line is the final event,
//! [`AppUpdate::RunEnded`], on every ending.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::mem::Discriminant;
use std::path::PathBuf;
use std::sync::LazyLock;

use lusid_apply_stdio::{
    AckAction, AppUpdate, ChangeLabel, ConflictPlace, EpochSummary, Phase, RunEnding, RunError,
    RunErrorKind, STREAM_VERSION, Sequenced, SourcePosition, SourceSpan,
};
use lusid_causality::{EpochError, compute_epochs};
use lusid_ctx::{Context, ContextError};
use lusid_operation::{Operation, OperationApplyError};
use lusid_params::ParamsContext;
use lusid_plan::{
    self, KeyConflict, PlanError, PlanFlatTree, PlanFlatTreeNode, PlanId, PlanMeta, PlanNodeId,
    PlanTree, SubItemScope, check_keys, item_atoms, map_plan_subitems, name_atoms, plan,
};
use lusid_resource::{
    HostPathValidationError, Resource, ResourceChangeTrait, ResourcePrepareError,
    ResourceStateError,
};
use lusid_secrets::{LoadError, Redactor, Secrets};
use lusid_store::Store;
use lusid_system::{GetSystemError, System};
use lusid_tree::{FlatTree, Tree};
use rimu::{SourceId, Span};
use rimu_interop::{ToRimuError, to_rimu};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// Inputs for [`apply`]. `root_path` is the lusid working-dir root passed to
/// [`Context::create`]; `plan_id` selects a plan; `params_json` is an
/// optional JSON object (validated against the plan's params schema).
///
/// Secrets: if `identity_path` is `Some`, `lusid-apply` loads that SSH
/// identity, reads `lusid-secrets.toml` from `secrets_dir` (defaulting to
/// `<root>/secrets`), matches the identity to an alias, and decrypts the
/// subset of `*.age` files declared for that alias. `None` skips secrets
/// entirely (plans that reference `@resource/secret` will fail at apply with a
/// missing-secret error).
///
/// `guest_mode` changes the secrets path for remote / dev-apply guests:
/// skip the `lusid-secrets.toml` lookup and just decrypt every `*.age`
/// under `secrets_dir` with the single identity we were given. The host
/// has already re-encrypted ciphertexts per-target, so whatever landed in
/// `secrets_dir` is exactly the subset this guest is supposed to see.
/// Requires `identity_path` to be set.
pub struct ApplyOptions {
    pub root_path: PathBuf,
    pub plan_id: PlanId,
    pub params_json: Option<String>,
    pub identity_path: Option<PathBuf>,
    pub secrets_dir: Option<PathBuf>,
    pub guest_mode: bool,
    /// Short-circuit after planning + validation: parse the plan, expand
    /// resource params, validate host-paths, build the atoms tree, hold
    /// that atoms of one key agree, and run `compute_epochs` to catch
    /// cyclic dependencies. No probes, no changes, no operations. Emits
    /// `ResourceParams`, `ResourcesStart`, `ResourcesNode`,
    /// `ResourcesComplete`, `PipelineInfo` and the final event, and exits
    /// without running the per-epoch loop.
    pub parse_only: bool,
    /// Skip the per-epoch confirm prompt: every epoch is treated as if the
    /// consumer had acked `Apply`. When `false`, the per-epoch loop emits
    /// [`AppUpdate::EpochReady`] before each non-empty epoch's ops and reads
    /// one line of [`AckAction`] JSON from stdin. Ignored when `parse_only`
    /// is set (no per-epoch loop runs).
    pub yes: bool,
}

#[derive(Error, Debug)]
pub enum ApplyError {
    #[error(transparent)]
    Context(#[from] ContextError),

    #[error("failed to get system: {0}")]
    GetSystem(#[from] GetSystemError),

    #[error("failed to parse JSON parameters: {0}")]
    JsonParameters(#[source] serde_json::Error),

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

    #[error(transparent)]
    Plan(#[from] PlanError),

    /// Two or more items declare one thing and want different things for
    /// it. Raised once the tree of atoms is built, before any probe.
    #[error(transparent)]
    KeyConflict(#[from] KeyConflict),

    #[error(transparent)]
    Epoch(#[from] EpochError<PlanNodeId>),

    /// An atom's state could not be probed. `atom` is the arena index of
    /// the atom, already sent a `ResourceStatesNodeStart`.
    #[error("{error}")]
    ResourceState {
        #[source]
        error: ResourceStateError,
        atom: usize,
    },

    /// An operation failed. `atoms` are the arena indices of the atoms it
    /// was run for, each already sent a `ResourceApplyFailed`.
    #[error("{error}")]
    OperationApply {
        #[source]
        error: OperationApplyError,
        atoms: Vec<usize>,
    },

    #[error(transparent)]
    Secrets(#[from] LoadError),

    #[error("host-path validation failed: {0}")]
    HostPathValidation(#[from] HostPathValidationError),

    #[error("resource preparation failed: {0}")]
    ResourcePrepare(#[from] ResourcePrepareError),

    /// Operator rejected the per-epoch confirm prompt (sent `{"action": "abort"}`),
    /// or stdin closed / produced a malformed ack. The producer treats any of
    /// these as an abort and exits without running the in-progress epoch's ops.
    /// Earlier epochs that have already run on the target stay applied; the
    /// message advises a re-run to retry from this epoch.
    #[error(
        "{}",
        format_aborted_by_user(*resource_epoch, *total)
    )]
    AbortedByUser { resource_epoch: usize, total: usize },
}

/// Build the operator-facing message for [`ApplyError::AbortedByUser`]. The
/// "earlier epochs ran" suffix is dropped at epoch 0 so the message doesn't
/// claim work happened when none did; at epoch 1 only one prior epoch ran,
/// so we singularise to avoid the "epochs 1 through 1" awkwardness.
fn format_aborted_by_user(resource_epoch: usize, total: usize) -> String {
    let one_based = resource_epoch + 1;
    let prior_summary = match resource_epoch {
        0 => "no earlier epochs ran".to_string(),
        1 => "epoch 1 has already been applied to the target".to_string(),
        prior_count => {
            format!("epochs 1 through {prior_count} have already been applied to the target")
        }
    };
    format!(
        "aborted at resource epoch {one_based} of {total}; {prior_summary}. \
         Re-run to retry from this epoch."
    )
}

/// Run the full apply pipeline, streaming [`AppUpdate`]s to stdout as it
/// goes. The stream opens with its version, [`AppUpdate::StreamVersion`],
/// and ends with the final event, [`AppUpdate::RunEnded`], which says how
/// the run ended. Returns `Ok(())` on success (including the
/// "no changes" case after every epoch is processed, and a `parse_only`
/// run) or the first fatal error. On operation failure, an
/// `OperationApplyComplete { error: Some(..) }` is emitted before the error
/// propagates so the TUI can show which operation failed. A failed probe has
/// no such event: the final event's error names its atom.
///
/// The final event is written once, on every ending this function returns
/// from. A panic, or a signal that ends the process, writes none.
pub async fn apply(options: ApplyOptions) -> Result<(), ApplyError> {
    let plan_id = options.plan_id.clone();
    // The version opens the stream, before anything of the plan is read,
    // so a reader knows what it reads however the run goes on.
    let opened = emit(AppUpdate::StreamVersion {
        version: STREAM_VERSION,
    })
    .await;
    let result = match opened {
        Ok(()) => run(options).await,
        Err(error) => Err(error),
    };
    let ending = run_ending(&result, &plan_id, read_plan_source);
    let written = emit(AppUpdate::RunEnded(ending)).await;
    // The run's own error is the one to return, ahead of a final event that
    // could not be written. A run that broke on its stdout fails here again.
    result.and(written)
}

/// How a run that returned `result` ended, as the final event says it. An
/// `Ok` holds whether the run changed anything. Kept as an exhaustive
/// `match` so a new error variant is given its kind on purpose. The kinds
/// follow the exit codes (`exit_code` in `main.rs`): `Environment` is every
/// error that exits 2, and an abort is no failure.
///
/// A plan error says where it is. `plan_id` is the plan the run was given,
/// and `read_source` returns the text of the plan file a span names, which
/// turns the span's offsets into lines and columns.
fn run_ending(
    result: &Result<bool, ApplyError>,
    plan_id: &PlanId,
    read_source: impl Fn(&str) -> Option<String>,
) -> RunEnding {
    let error = match result {
        Ok(had_changes) => {
            return RunEnding::Succeeded {
                had_changes: *had_changes,
            };
        }
        Err(error) => error,
    };
    let kind = match error {
        ApplyError::AbortedByUser { resource_epoch, .. } => {
            return RunEnding::Aborted {
                resource_epoch: *resource_epoch,
            };
        }

        ApplyError::Context(_)
        | ApplyError::GetSystem(_)
        | ApplyError::JsonParameters(_)
        | ApplyError::RimuParameters(_)
        | ApplyError::JsonOutput(_)
        | ApplyError::ReadOperationStdio(_)
        | ApplyError::WriteStdout(_)
        | ApplyError::FlushStdout(_) => RunErrorKind::Environment,

        ApplyError::Plan(error) => plan_error_kind(error, plan_id, read_source),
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
        ApplyError::Epoch(_) => RunErrorKind::Dependencies,
        ApplyError::Secrets(_) => RunErrorKind::Secrets,
        ApplyError::HostPathValidation(_) => RunErrorKind::HostPath,
        ApplyError::ResourcePrepare(_) => RunErrorKind::ResourcePrepare,
        ApplyError::ResourceState { atom, .. } => RunErrorKind::Probe { atom: *atom },
        ApplyError::OperationApply { atoms, .. } => RunErrorKind::Operation {
            atoms: atoms.clone(),
        },
    };
    RunEnding::Failed {
        error: RunError {
            kind,
            message: error.to_string(),
        },
    }
}

/// The kind of a plan error, which holds where the error is: the plan file,
/// and the span in it where the error carries one. The file is the one the
/// span names, and for an error with no span the plan it arose in.
///
/// A span whose file `read_source` cannot give has offsets nothing can turn
/// into a line, so that error names its file alone.
fn plan_error_kind(
    error: &PlanError,
    plan_id: &PlanId,
    read_source: impl Fn(&str) -> Option<String>,
) -> RunErrorKind {
    let Some(span) = error.span() else {
        let source = SourceId::from(error.plan_id(plan_id).clone());
        return RunErrorKind::Plan {
            file: source.to_string(),
            span: None,
        };
    };
    let file = span.source().to_string();
    let span = read_source(&file).map(|source| source_span(&source, &span));
    RunErrorKind::Plan { file, span }
}

/// `span` in `source`, as lines and columns.
///
/// Rimu marks the end of input with an empty span at the source's count of
/// characters (rimu-parse e46bbe0, `src/lib.rs`, `parse_block`), where its
/// other offsets count a line's start in bytes. After a multi-byte
/// character that count falls short of the source's end, so such a span is
/// read as the end of the source.
// TODO(cc): drop this once rimu counts its end of input as it counts its
// tokens. Until then an empty span that only happens to sit at the
// character count is read as the end of the source too.
fn source_span(source: &str, span: &Span) -> SourceSpan {
    let (start, end) = if span.is_empty() && span.start() == source.chars().count() {
        (source.len(), source.len())
    } else {
        (span.start(), span.end())
    };
    SourceSpan {
        start: source_position(source, start),
        end: source_position(source, end),
    }
}

/// The text of the plan file `file`, read again to place an error in it.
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

/// The line and column of `offset` in `source`, each counted from 1.
///
/// A rimu token's offset is the byte offset of its line's start plus the
/// count of characters into the line (rimu-parse e46bbe0,
/// `src/lexer/lines.rs`, `LinesLexer::get_space`, and `src/lexer/line.rs`,
/// `tokenize_spanned_line`), and the end of a line is its byte length. So
/// the line is found by bytes and the column counted in characters, held to
/// one past the line's last, which is where a multi-byte line's end would
/// overshoot.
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
    SourcePosition {
        line,
        column: (offset - line_start).min(text.chars().count()) + 1,
    }
}

/// The pipeline itself, without the final event. `Ok` holds whether the run
/// changed anything, which a `parse_only` run never does.
async fn run(options: ApplyOptions) -> Result<bool, ApplyError> {
    info!("starting");
    let ApplyOptions {
        root_path,
        plan_id,
        params_json,
        identity_path,
        secrets_dir,
        guest_mode,
        parse_only,
        yes,
    } = options;

    let mut ctx = Context::create(&root_path)?;
    let mut store = Store::new(ctx.paths().cache_dir());
    let system = System::get().await?;

    // Resolve secrets_dir to <root>/secrets by default. Only consulted when
    // an identity is supplied - without one, there's no key to decrypt with
    // so the directory's existence is irrelevant.
    let secrets_dir = secrets_dir.unwrap_or_else(|| root_path.join("secrets"));
    // The is_secret tag on file resources compares against this dir by
    // lexical prefix; the comparison only works if both sides are absolute
    // and free of `.`/`..`. Canonicalise here so a relative `--root` or
    // missing canonicalisation upstream doesn't silently void redaction.
    // Falls through unchanged when the dir doesn't exist yet - no file
    // source can lie under a missing directory anyway.
    let secrets_dir_for_mark = match tokio::fs::canonicalize(&secrets_dir).await {
        Ok(p) => p,
        Err(_) => secrets_dir.clone(),
    };
    // Built alongside `Secrets` so it can be cloned into per-operation
    // stdout/stderr scrubbing below. Holds `Arc` clones of the plaintexts,
    // so constructing it here and then moving `secrets` into `ctx` is safe.
    let secrets = Secrets::load(&secrets_dir, identity_path.as_deref(), guest_mode).await?;
    let redactor: Redactor = secrets.redactor();
    ctx.set_secrets(secrets);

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
    //
    // In guest mode we refuse that fallback: the operator's root path
    // doesn't exist on this target, so synthesising a path there would
    // surface as a confusing "host-path not found" downstream. See
    // `ParamsContext::forbid_cli_relative_host_paths` for the TODO on
    // future upload+rewrite support.
    let params_ctx = if guest_mode {
        ParamsContext::new(root_path.clone()).forbid_cli_relative_host_paths()
    } else {
        ParamsContext::new(root_path.clone())
    };

    // Parse + evaluate to a tree of resource params.
    let resource_params = plan(plan_id, param_values, &params_ctx, &mut store, &system).await?;
    debug!("Resource params: {resource_params:?}");
    emit(AppUpdate::ResourceParams {
        resource_params: resource_params.clone(),
    })
    .await?;
    let resource_params_flat = FlatTree::from(resource_params);

    // Validate `host-path` sources up front so a typo doesn't surface as a
    // confusing apply-time symlink/copy failure. Only `@resource/file` and
    // `@resource/directory` "sourced" / "linked" variants currently have a
    // host-path source to validate; everything else is a no-op. The probes
    // are independent `lstat`/`stat` calls, so we fan them out - on a
    // network filesystem a serial walk would multiply round-trips by the
    // leaf count.
    let validations = resource_params_flat
        .leaves()
        .map(|params| params.validate_host_paths());
    futures_util::future::try_join_all(validations).await?;

    // Post-validation preparation. Today only `@resource/podman` compose
    // variants do work here (reading the compose files to compute the
    // declared config hash). Other variants pass through. We thread this in
    // owned-self form via `map_result_async` so the hash lands on the
    // ResourceParams before `resources()` expansion sees them.
    let resource_params_flat = resource_params_flat
        .map_result_async(
            |params| async move { params.prepare().await.map_err(ApplyError::ResourcePrepare) },
            |_idx| async { Ok::<(), ApplyError>(()) },
            |_idx, _node| async { Ok::<(), ApplyError>(()) },
        )
        .await?;

    // Expand each ResourceParams into a tree of Resource atoms. Hand the
    // resolved secrets dir down so file sources rooted under it are tagged
    // `is_secret` and downstream state/change ship redacted Content.
    let secrets_dir_ref = secrets_dir_for_mark.as_path();
    let resources = resource_params_flat
        .map_tree(
            |node, meta| {
                let path = meta
                    .item_path()
                    .expect("every leaf of a planned tree is a plan item")
                    .clone();
                let atoms = map_plan_subitems(SubItemScope::Atoms(path), node, |n| {
                    n.resources(secrets_dir_ref)
                });
                PlanTree::branch(meta, atoms)
            },
            |_index, _tree| async { Ok::<(), ApplyError>(()) },
        )
        .await?;
    let atoms_nested: PlanTree<Resource> = resources.into();
    debug!("Atoms tree: {atoms_nested:?}");

    // Two items that manage one thing must agree on it. Checked before the
    // tree is sent and the epochs are computed, so before any probe.
    check_keys(&atoms_nested)?;

    emit(AppUpdate::ResourcesStart {}).await?;
    emit(AppUpdate::ResourcesNode {
        index: 0,
        tree: name_atoms(atoms_nested.clone()),
    })
    .await?;
    emit(AppUpdate::ResourcesComplete {}).await?;

    // Which atom of which plan item each leaf is, by arena index: what the
    // ids of an atom's operations are scoped by.
    let item_atom_of = item_atoms(&atoms_nested);

    // Build the arena once. `FlatTree::from` walks in pre-order, matching
    // `item_atoms` above, `enumerate_atoms` below and the indices the
    // consumer's `ResourcesTree` assigns when it folds the
    // `ResourcesNode { index: 0, tree }` event above.
    let atoms_flat: PlanFlatTree<Resource> = atoms_nested.clone().into();
    debug_assert!(
        item_atom_of
            .keys()
            .all(|&index| matches!(atoms_flat.get(index), Ok(PlanFlatTreeNode::Leaf { .. }))),
        "`item_atoms` numbers the leaves as the arena does",
    );
    let parent_of: HashMap<usize, usize> = atoms_flat.parent_of();

    // Tag each leaf with its arena index so the per-epoch loop can carry
    // `(arena_index, atom)` pairs through `compute_epochs`.
    let indexed_atoms: PlanTree<(usize, Resource)> = enumerate_atoms(atoms_nested);
    let atom_epochs = compute_epochs(indexed_atoms.map(Some).map_meta(PlanMeta::to_causality))?;
    let epochs_count = atom_epochs.len();
    info!(epochs = epochs_count, "scheduled resource epochs");

    emit(AppUpdate::PipelineInfo {
        resource_epochs_total: epochs_count,
        atom_epoch: build_atom_epoch_map(&atom_epochs),
    })
    .await?;

    if parse_only {
        info!("parse-only: skipping per-epoch apply loop");
        return Ok(false);
    }

    // For each handler-bearing plan-item branch, the latest resource epoch
    // any of its descendant atoms appears in. The on-change phase fires that
    // branch's handlers at the end of its latest epoch. BTreeMap so the
    // on-change phase's iteration order is stable across runs.
    let latest_epoch_by_branch: BTreeMap<usize, usize> =
        build_latest_epoch_by_branch(&atom_epochs, &parent_of, &atoms_flat);

    // Per-epoch confirm: a reader over stdin that produces one [`AckAction`]
    // per `EpochReady`. With `yes` we skip both the emit and the read.
    let mut ack_reader = AckReader::new(yes);

    // Process each resource epoch in causality order.
    //
    // Within each epoch:
    //   - Change phase: probe state for atoms (after prior epochs' ops have
    //     already been applied, so probes see fresh-from-disk state),
    //     compute changes, and apply the change ops. Atoms that change record
    //     their arena index under their nearest handler-bearing ancestor in
    //     `changed_atoms_by_branch`. Tracking *which* atoms changed (not just
    //     which branches) lets handler-op failures attribute back to the exact
    //     leaves whose changes triggered the handler.
    //   - On-change phase: for every handler-bearing branch whose latest
    //     epoch is this one and which has at least one changed atom recorded,
    //     apply its on_change operations. The on-change phase runs after the
    //     change phase's ops complete and before the next epoch's change phase
    //     begins, so handlers fire strictly after the resource atoms they
    //     watch and strictly before any dependent's atoms.
    let mut changed_atoms_by_branch: HashMap<usize, BTreeSet<usize>> = HashMap::new();
    let mut had_changes = false;
    let mut op_epoch_counter: usize = 0;

    for (resource_epoch_idx, atoms) in atom_epochs.into_iter().enumerate() {
        info!(
            epoch = resource_epoch_idx,
            total = epochs_count,
            "processing resource epoch"
        );

        let atoms_total = atoms.len();

        // Change phase: probe states in parallel, then walk results
        // sequentially to emit events, compute changes, collect op subtrees,
        // and mark each changed atom's nearest handler-bearing ancestor.
        let probes = atoms.into_iter().map(|(idx, resource)| {
            let mut ctx = ctx.clone();
            async move {
                emit(AppUpdate::ResourceStatesNodeStart { index: idx }).await?;
                // The error carries its atom: the join below returns the
                // first failure alone, with nothing to say whose it was.
                let state = resource
                    .state(&mut ctx)
                    .await
                    .map_err(|error| ApplyError::ResourceState { error, atom: idx })?;
                Ok::<_, ApplyError>((idx, resource, state))
            }
        });
        let probed = futures_util::future::try_join_all(probes).await?;

        let mut atom_op_subtrees: Vec<(BTreeSet<usize>, PlanTree<Operation>)> = Vec::new();
        let mut change_labels: Vec<ChangeLabel> = Vec::new();
        for (idx, resource, state) in probed {
            emit(AppUpdate::ResourceStatesNodeComplete {
                index: idx,
                state: state.clone(),
            })
            .await?;

            let change = resource.change(&state);

            if let Some(change) = &change {
                had_changes = true;
                if let Some(branch_idx) = nearest_handler_ancestor(idx, &parent_of, &atoms_flat) {
                    changed_atoms_by_branch
                        .entry(branch_idx)
                        .or_default()
                        .insert(idx);
                }
                change_labels.push(ChangeLabel {
                    atom_id: resource.to_string(),
                    kind: change.kind(),
                    summary: change.to_string(),
                });
            }

            emit(AppUpdate::ResourceChangesNode {
                index: idx,
                change: change.clone(),
            })
            .await?;

            if let Some(change) = change {
                let item_atom = item_atom_of
                    .get(&idx)
                    .expect("every atom stands under the plan item that made it")
                    .clone();
                let scoped: Vec<PlanTree<Operation>> =
                    map_plan_subitems(SubItemScope::Operations(item_atom), change, |c| {
                        c.operations()
                    })
                    .collect();

                emit(AppUpdate::OperationsNode {
                    index: idx,
                    operations: PlanTree::Branch {
                        meta: PlanMeta::default(),
                        children: scoped.clone(),
                    },
                })
                .await?;

                let source_atoms: BTreeSet<usize> = BTreeSet::from([idx]);
                atom_op_subtrees.extend(scoped.into_iter().map(|s| (source_atoms.clone(), s)));
            }
        }

        // Count handler-bearing plan-item branches whose latest atom landed
        // in this epoch and which have at least one descendant change marked
        // (possibly from an earlier epoch). These are the on-change-phase
        // handlers queued for after the change phase.
        let handlers_pending = latest_epoch_by_branch
            .iter()
            .filter(|(branch_idx, latest)| {
                **latest == resource_epoch_idx && changed_atoms_by_branch.contains_key(branch_idx)
            })
            .count();

        let atoms_changed = change_labels.len();

        // Per-epoch confirm gate. Empty epochs (no atom changes AND no
        // handlers pending) skip the prompt to reduce fatigue: nothing in
        // them mutates the target, so the operator never has to ack a no-op.
        if atoms_changed > 0 || handlers_pending > 0 {
            let summary =
                build_epoch_summary(atoms_total, atoms_changed, handlers_pending, change_labels);
            emit(AppUpdate::EpochReady {
                resource_epoch: resource_epoch_idx,
                summary,
            })
            .await?;

            match ack_reader.next_ack().await {
                AckAction::Apply => {}
                AckAction::Abort => {
                    info!(epoch = resource_epoch_idx, "aborted by user");
                    return Err(ApplyError::AbortedByUser {
                        resource_epoch: resource_epoch_idx,
                        total: epochs_count,
                    });
                }
            }
        }

        apply_op_phase(
            atom_op_subtrees,
            resource_epoch_idx,
            Phase::Change,
            &mut op_epoch_counter,
            &mut ctx,
            &redactor,
        )
        .await?;

        // On-change phase: collect handlers for branches whose latest epoch
        // is this one and which had at least one atom change. Each handler
        // is attributed to its branch's triggering atoms so a failure marks
        // only those, not unchanged siblings under the same branch.
        let mut handler_leaves: Vec<(BTreeSet<usize>, PlanTree<Operation>)> = Vec::new();
        for (branch_idx, latest) in &latest_epoch_by_branch {
            if *latest != resource_epoch_idx || !changed_atoms_by_branch.contains_key(branch_idx) {
                continue;
            }
            // Take the entry as we fire so any unintended re-entry fails
            // loudly under the debug_assert below.
            let trigger_atoms = changed_atoms_by_branch
                .remove(branch_idx)
                .expect("checked contains_key above");
            debug_assert!(
                !trigger_atoms.is_empty(),
                "on-change phase fired without any triggering atoms",
            );

            let handlers = match atoms_flat.get(*branch_idx) {
                Ok(PlanFlatTreeNode::Branch { meta, .. }) => &meta.handlers,
                _ => unreachable!("latest_epoch_by_branch only contains handler-bearing branches"),
            };
            handler_leaves.extend(handlers.iter().cloned().map(|op| {
                (
                    trigger_atoms.clone(),
                    PlanTree::Leaf {
                        meta: PlanMeta::default(),
                        node: op,
                    },
                )
            }));
        }
        apply_op_phase(
            handler_leaves,
            resource_epoch_idx,
            Phase::OnChange,
            &mut op_epoch_counter,
            &mut ctx,
            &redactor,
        )
        .await?;
    }

    if !had_changes {
        info!("No changes to apply");
    } else {
        info!("Apply completed");
    }

    Ok(had_changes)
}

/// Apply a batch of operation subtrees: compute their internal operation
/// epochs, merge same-family ops within each, and execute sequentially.
/// `op_epoch_counter` advances per internal op-epoch so the change and
/// on-change phases within the same resource epoch keep emitting
/// strictly-increasing `OperationsApplyEpochAdded.epoch_index` values.
/// `resource_epoch` and `phase` are stamped on every emitted
/// `OperationsApplyEpochAdded` so the consumer can group ops by outer epoch
/// and separate change-phase ops from on-change-phase handlers.
///
/// Each subtree carries the atom arena indices that produced it - one atom
/// for change-phase subtrees, the branch's triggering atoms for on-change
/// handlers. Merging unions atom sets within a family, so a merged op's
/// failure maps back to every contributing atom.
///
/// Returns early on the first operation failure, emitting
/// `OperationApplyComplete { error: Some(..) }` and one
/// `ResourceApplyFailed` per attributed atom before propagating. An
/// operation that cannot be started, such as a program that is not there,
/// fails the same way as one that starts and then fails.
async fn apply_op_phase(
    subtrees: Vec<(BTreeSet<usize>, PlanTree<Operation>)>,
    resource_epoch: usize,
    phase: Phase,
    op_epoch_counter: &mut usize,
    ctx: &mut Context,
    redactor: &Redactor,
) -> Result<(), ApplyError> {
    if subtrees.is_empty() {
        return Ok(());
    }

    // Tag each operation leaf with its source-atom set so attributions ride
    // alongside the op all the way through `compute_epochs` and merge.
    let tagged_children: Vec<PlanTree<(BTreeSet<usize>, Operation)>> = subtrees
        .into_iter()
        .map(|(atoms, subtree)| tag_subtree_with_atoms(&atoms, subtree))
        .collect();
    let combined: PlanTree<(BTreeSet<usize>, Operation)> = PlanTree::Branch {
        meta: PlanMeta::default(),
        children: tagged_children,
    };
    let op_epochs = compute_epochs(combined.map(Some).map_meta(PlanMeta::to_causality))?;
    debug!(
        ?phase,
        resource_epoch,
        op_epochs = op_epochs.len(),
        "phase produced internal op epochs"
    );

    for ops_in_epoch in op_epochs {
        let merged_with_atoms = merge_with_attributions(ops_in_epoch);
        let merged: Vec<Operation> = merged_with_atoms.iter().map(|(_, op)| op.clone()).collect();

        emit(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: *op_epoch_counter,
            resource_epoch,
            phase,
            operations: merged.clone(),
        })
        .await?;

        for (op_idx, (op_atoms, operation)) in merged_with_atoms.iter().enumerate() {
            let index = (*op_epoch_counter, op_idx);
            emit(AppUpdate::OperationApplyStart { index }).await?;

            debug_assert!(
                !op_atoms.is_empty(),
                "an operation ran for no atom, so its failure would name none",
            );
            let operation_failed = |error| ApplyError::OperationApply {
                error,
                atoms: op_atoms.iter().copied().collect(),
            };
            let result = match operation.apply(ctx).await {
                Err(error) => Err(operation_failed(error)),
                Ok((output, stdout, stderr)) => {
                    let output_task = async { output.await.map_err(operation_failed) };

                    let stdout_task =
                        stream_operation_chunks(stdout, redactor.clone(), move |data| {
                            AppUpdate::OperationApplyStdout {
                                index,
                                stdout: data,
                            }
                        });

                    let stderr_task =
                        stream_operation_chunks(stderr, redactor.clone(), move |data| {
                            AppUpdate::OperationApplyStderr {
                                index,
                                stderr: data,
                            }
                        });

                    drive_operation(output_task, stdout_task, stderr_task).await
                }
            };

            if let Err(error) = result {
                let error_message = error.to_string();
                emit(AppUpdate::OperationApplyComplete {
                    index,
                    error: Some(error_message.clone()),
                })
                .await?;
                for &atom_idx in op_atoms {
                    emit(AppUpdate::ResourceApplyFailed {
                        index: atom_idx,
                        error: error_message.clone(),
                    })
                    .await?;
                }
                return Err(error);
            } else {
                emit(AppUpdate::OperationApplyComplete { index, error: None }).await?;
            }
        }

        *op_epoch_counter += 1;
    }

    Ok(())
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
async fn drive_operation(
    output: impl Future<Output = Result<(), ApplyError>>,
    stdout: impl Future<Output = Result<(), ApplyError>>,
    stderr: impl Future<Output = Result<(), ApplyError>>,
) -> Result<(), ApplyError> {
    let (output, stdout, stderr) = tokio::join!(output, stdout, stderr);
    output.and(stdout).and(stderr)
}

/// Read one operation pipe chunk-at-a-time as raw bytes, redact, and emit
/// each chunk via `make_update`. Used by `apply_op_phase` for both stdout
/// and stderr - the only thing that differs is which event variant the
/// bytes get wrapped in.
///
/// Why bytes instead of `lines()`: ANSI escape sequences (colour, cursor
/// moves) and any non-UTF-8 bytes must survive verbatim so the consumer
/// can render them through a terminal emulator. `BufReader::lines()`
/// returns `String`, which lossily replaces invalid UTF-8 and strips the
/// delimiter.
///
/// Chunks are delimited by `\r` or `\n`, whichever comes first; the
/// terminator stays in the buffer. A `\r\n` pair ships as two adjacent
/// chunks (`b"...\r"` then `b"\n"`); vt100 reconstructs identical screen
/// state. The `\r` delimiter is what lets bare-`\r` progress bars (apt,
/// curl, dd, docker pull) stream live instead of buffering until EOF.
///
/// Redaction stays chunk-bounded (same safety bar as before): we feed
/// each complete chunk through `String::from_utf8_lossy` -> `redactor.redact`
/// and re-encode. Terminator bytes (`\r`, `\n`) are 7-bit ASCII not
/// present in real secret plaintexts, so passing them through the
/// substring matcher is safe. A secret straddling a terminator was not
/// caught by the prior `\n`-only path either, so this is no regression.
async fn stream_operation_chunks<R, F>(
    reader: R,
    redactor: Redactor,
    make_update: F,
) -> Result<(), ApplyError>
where
    R: tokio::io::AsyncRead + Unpin,
    F: Fn(Vec<u8>) -> AppUpdate,
{
    let mut reader = BufReader::new(reader);
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    loop {
        buf.clear();
        let got = read_chunk(&mut reader, &mut buf)
            .await
            .map_err(ApplyError::ReadOperationStdio)?;
        if !got {
            break;
        }
        let redacted = redactor.redact(&String::from_utf8_lossy(&buf));
        emit(make_update(redacted.into_bytes())).await?;
    }
    Ok(())
}

/// Read bytes from `reader` into `buf` until the first `\r` or `\n`, or
/// EOF. Returns `true` if a chunk (with or without terminator) was read,
/// `false` on a clean EOF before any bytes arrived. The terminator byte,
/// when present, is included in `buf`.
async fn read_chunk<R>(reader: &mut R, buf: &mut Vec<u8>) -> std::io::Result<bool>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(!buf.is_empty());
        }
        match available.iter().position(|&b| b == b'\r' || b == b'\n') {
            None => {
                let n = available.len();
                buf.extend_from_slice(available);
                reader.consume(n);
            }
            Some(i) => {
                buf.extend_from_slice(&available[..=i]);
                reader.consume(i + 1);
                return Ok(true);
            }
        }
    }
}

/// Walk a `PlanTree<Operation>` and tag every leaf with `atoms`, preserving
/// branch metadata. Used by `apply_op_phase` to thread per-subtree atom
/// attributions through `compute_epochs` without changing the causality
/// types.
fn tag_subtree_with_atoms(
    atoms: &BTreeSet<usize>,
    subtree: PlanTree<Operation>,
) -> PlanTree<(BTreeSet<usize>, Operation)> {
    match subtree {
        Tree::Leaf { meta, node } => Tree::Leaf {
            meta,
            node: (atoms.clone(), node),
        },
        Tree::Branch { meta, children } => Tree::Branch {
            meta,
            children: children
                .into_iter()
                .map(|c| tag_subtree_with_atoms(atoms, c))
                .collect(),
        },
    }
}

/// Merge an op-epoch's worth of attributed ops, preserving each merged op's
/// source-atom attribution.
///
/// `Operation::merge` partitions inputs by family and produces outputs of
/// the same family, so we record the per-family atom-set union pre-merge
/// and look it back up per merged op. Distinct ops within a family (e.g.
/// `apt install` vs `apt remove`) all inherit that family-wide union -
/// over-attribution that is acceptable since apply halts on the first
/// failure anyway.
fn merge_with_attributions(
    ops: Vec<(BTreeSet<usize>, Operation)>,
) -> Vec<(BTreeSet<usize>, Operation)> {
    let mut atoms_per_family: HashMap<Discriminant<Operation>, BTreeSet<usize>> = HashMap::new();
    let plain_ops: Vec<Operation> = ops
        .into_iter()
        .map(|(atoms, op)| {
            atoms_per_family
                .entry(std::mem::discriminant(&op))
                .or_default()
                .extend(atoms);
            op
        })
        .collect();

    Operation::merge(plain_ops)
        .into_iter()
        .map(|op| {
            let atoms = atoms_per_family
                .get(&std::mem::discriminant(&op))
                .cloned()
                .unwrap_or_default();
            (atoms, op)
        })
        .collect()
}

/// Walk up `parent_of` from `leaf_idx` until we hit a branch whose
/// `meta.handlers` is non-empty. Returns that branch's arena index, or
/// `None` if no ancestor has handlers.
fn nearest_handler_ancestor(
    leaf_idx: usize,
    parent_of: &HashMap<usize, usize>,
    flat: &PlanFlatTree<Resource>,
) -> Option<usize> {
    let mut cur = parent_of.get(&leaf_idx).copied();
    while let Some(idx) = cur {
        if let Ok(PlanFlatTreeNode::Branch { meta, .. }) = flat.get(idx)
            && !meta.handlers.is_empty()
        {
            return Some(idx);
        }
        cur = parent_of.get(&idx).copied();
    }
    None
}

/// Flatten `compute_epochs` output to a `leaf_arena_index -> resource_epoch`
/// map for the wire's `PipelineInfo` payload. Only leaves are keys; branch
/// arena slots are absent. Every leaf in the original atoms tree appears
/// exactly once, since `compute_epochs` partitions the leaves across epochs.
fn build_atom_epoch_map(epochs: &[Vec<(usize, Resource)>]) -> HashMap<usize, usize> {
    epochs
        .iter()
        .enumerate()
        .flat_map(|(epoch_idx, atoms)| {
            atoms
                .iter()
                .map(move |(atom_idx, _)| (*atom_idx, epoch_idx))
        })
        .collect()
}

/// For every handler-bearing plan-item branch reachable from any leaf in
/// `epochs`, record the max resource-epoch any descendant atom appears in.
/// Used by the on-change phase to decide when to fire each branch's handlers.
fn build_latest_epoch_by_branch(
    epochs: &[Vec<(usize, Resource)>],
    parent_of: &HashMap<usize, usize>,
    flat: &PlanFlatTree<Resource>,
) -> BTreeMap<usize, usize> {
    let mut latest: BTreeMap<usize, usize> = BTreeMap::new();
    for (epoch_idx, atoms) in epochs.iter().enumerate() {
        for (atom_idx, _) in atoms {
            if let Some(branch_idx) = nearest_handler_ancestor(*atom_idx, parent_of, flat) {
                latest
                    .entry(branch_idx)
                    .and_modify(|e| *e = (*e).max(epoch_idx))
                    .or_insert(epoch_idx);
            }
        }
    }
    latest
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

/// Cap on the number of [`ChangeLabel`]s the producer includes in an
/// [`EpochSummary`]. Beyond this the count survives via
/// `truncated_count`, so the consumer can show "and N more". Sized for a
/// reasonable terminal screen of "what's about to apply".
const MAX_CHANGE_LABELS: usize = 16;

/// Build an [`EpochSummary`] for the confirm prompt, truncating
/// `change_labels` at [`MAX_CHANGE_LABELS`] so a wide-fanout epoch can't
/// produce an unbounded wire payload.
fn build_epoch_summary(
    atoms_total: usize,
    atoms_changed: usize,
    handlers_pending: usize,
    mut change_labels: Vec<ChangeLabel>,
) -> EpochSummary {
    let truncated_count = change_labels.len().saturating_sub(MAX_CHANGE_LABELS);
    if change_labels.len() > MAX_CHANGE_LABELS {
        change_labels.truncate(MAX_CHANGE_LABELS);
    }
    EpochSummary {
        atoms_total,
        atoms_changed,
        handlers_pending,
        change_labels,
        truncated_count,
    }
}

/// Source of [`AckAction`]s for the per-epoch confirm prompt. `yes` mode
/// short-circuits every read to `Apply`; otherwise the next line on the
/// wrapped reader is parsed. EOF, parse failure, or any IO error returns
/// `Abort` so the producer treats a broken / closed channel as a deliberate
/// refusal.
///
/// Generic over its line source so tests can drive it from in-memory bytes
/// instead of process-wide [`tokio::io::stdin`]; the production constructor
/// wraps stdin.
struct AckReader<R> {
    yes: bool,
    lines: tokio::io::Lines<R>,
}

impl AckReader<BufReader<tokio::io::Stdin>> {
    fn new(yes: bool) -> Self {
        AckReader::from_reader(yes, BufReader::new(tokio::io::stdin()))
    }
}

impl<R> AckReader<R>
where
    R: AsyncBufReadExt + Unpin,
{
    fn from_reader(yes: bool, reader: R) -> Self {
        Self {
            yes,
            lines: reader.lines(),
        }
    }

    async fn next_ack(&mut self) -> AckAction {
        if self.yes {
            return AckAction::Apply;
        }
        match self.lines.next_line().await {
            Ok(Some(line)) => parse_ack(&line),
            // EOF or read failure: parent closed stdin or the channel
            // collapsed. Treat as deliberate abort - never assume consent.
            Ok(None) | Err(_) => AckAction::Abort,
        }
    }
}

/// Parse a single ack line. Malformed JSON or an unknown action becomes
/// `Abort`; spec is "explicit consent required, anything else is no".
///
/// Surfaces the rejection at `warn!` so an operator wondering "why did my
/// apply abort?" can grep the stderr for the malformed line; without this
/// the producer would silently treat garbage as a deliberate no.
fn parse_ack(line: &str) -> AckAction {
    let trimmed = line.trim();
    match serde_json::from_str::<AckAction>(trimmed) {
        Ok(action) => action,
        Err(err) => {
            warn!(line = %trimmed, error = %err, "unrecognized ack on stdin, treating as Abort");
            AckAction::Abort
        }
    }
}

/// The sequence number of the next line of the stream, behind the lock that
/// serializes access to stdout across the apply. Operation stdout/stderr are
/// drained concurrently via `tokio::try_join!`, so without a mutex two
/// `emit()` calls can interleave - one task's JSON can land between another's
/// JSON and its trailing newline, which the TUI reads as a single line with
/// trailing characters. Pipe writes are only atomic up to `PIPE_BUF` (4 KiB);
/// AppUpdates with large trees exceed that easily.
///
/// The count is the process's, as stdout is: one process writes one stream.
static NEXT_SEQ: LazyLock<Mutex<u64>> = LazyLock::new(|| Mutex::new(0));

/// Write `update` as the next line of the stream: one JSON line on stdout,
/// numbered, then a flush.
///
/// The line is numbered under the lock it is written under, so the numbers
/// rise in the order of the lines. A line whose write fails has used its
/// number, since how much of it reached the reader is not known.
///
/// The flush is load-bearing: the TUI reads line-by-line with
/// `AsyncBufRead::lines()`, so buffering would make progress updates
/// invisible to the reader even though the work completed long before.
async fn emit(update: AppUpdate) -> Result<(), ApplyError> {
    let mut next_seq = NEXT_SEQ.lock().await;
    let sequenced = Sequenced {
        seq: *next_seq,
        event: update,
    };
    let mut line = serde_json::to_vec(&sequenced).map_err(ApplyError::JsonOutput)?;
    line.push(b'\n');
    *next_seq += 1;

    let mut stdout = tokio::io::stdout();

    stdout
        .write_all(&line)
        .await
        .map_err(ApplyError::WriteStdout)?;

    stdout.flush().await.map_err(ApplyError::FlushStdout)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lusid_apply_stdio::ChangeKind;
    use lusid_operation::operations::command::{CommandExecutor, CommandOperation};
    use lusid_operation::operations::file::FilePath;
    use lusid_resource::file::FileResource;
    use lusid_system::{Arch, Hostname, Linux, Os, User};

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

    /// The operation's own error is the one reported, ahead of a stream's.
    #[tokio::test]
    async fn the_operation_error_comes_before_a_stream_error() {
        let output = async { Err(ApplyError::ReadOperationStdio(std::io::Error::other("op"))) };
        let stderr = async { Err(ApplyError::WriteStdout(std::io::Error::other("stream"))) };

        let result = drive_operation(output, async { Ok(()) }, stderr).await;

        assert!(matches!(result, Err(ApplyError::ReadOperationStdio(_))));
    }

    /// Each kind of error a run can end on maps to its kind in the final
    /// event, with the error's own message. An abort and a clean end are no
    /// failure.
    #[test]
    fn run_ending_gives_each_error_its_kind() {
        use lusid_operation::operations::file::FileApplyError;
        use lusid_plan::ItemPlace;
        use lusid_resource::file::FileStateError;
        use lusid_resource::podman_compose::PodmanComposePrepareError;

        let span = || Span::new(SourceId::empty(), 0, 0);
        let io_error = || std::io::Error::other("pipe closed");
        let plan_id = PlanId::Path(PathBuf::from("/project/plan.lusid"));
        let cases: Vec<(ApplyError, RunErrorKind)> = vec![
            (
                PlanError::InvalidUtf8(String::from_utf8(vec![0xff]).unwrap_err()).into(),
                RunErrorKind::Plan {
                    file: "/project/plan.lusid".into(),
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
                            plan_id: PlanId::Path(PathBuf::from("/project/web.lusid")),
                        },
                    ],
                }
                .into(),
                RunErrorKind::KeyConflict {
                    key: "file:/etc/motd".parse().unwrap(),
                    places: vec![
                        ConflictPlace {
                            path: "motd".parse().unwrap(),
                            file: "/project/plan.lusid".into(),
                        },
                        ConflictPlace {
                            path: "web/motd".parse().unwrap(),
                            file: "/project/web.lusid".into(),
                        },
                    ],
                },
            ),
            (
                EpochError::CycleDetected { remaining: 2 }.into(),
                RunErrorKind::Dependencies,
            ),
            (LoadError::NoAliasForIdentity.into(), RunErrorKind::Secrets),
            (
                HostPathValidationError::FileSourceMissing {
                    path: PathBuf::from("/missing"),
                    span: span(),
                }
                .into(),
                RunErrorKind::HostPath,
            ),
            (
                ResourcePrepareError::PodmanCompose(PodmanComposePrepareError::ComposeFileRead {
                    path: PathBuf::from("/missing.yml"),
                    span: span(),
                    index: 0,
                    source: io_error(),
                })
                .into(),
                RunErrorKind::ResourcePrepare,
            ),
            (
                ApplyError::ResourceState {
                    error: ResourceStateError::File(FileStateError::MissingSecret {
                        name: "key".into(),
                    }),
                    atom: 3,
                },
                RunErrorKind::Probe { atom: 3 },
            ),
            (
                ApplyError::OperationApply {
                    error: OperationApplyError::File(FileApplyError::MissingSecret {
                        name: "key".into(),
                    }),
                    atoms: vec![2, 5],
                },
                RunErrorKind::Operation { atoms: vec![2, 5] },
            ),
            (
                ApplyError::ReadOperationStdio(io_error()),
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
        ];
        for (error, kind) in cases {
            let message = error.to_string();
            assert!(!message.is_empty());
            assert_eq!(
                run_ending(&Err(error), &plan_id, no_source),
                RunEnding::Failed {
                    error: RunError { kind, message }
                },
            );
        }

        assert_eq!(
            run_ending(
                &Err(ApplyError::AbortedByUser {
                    resource_epoch: 1,
                    total: 3,
                }),
                &plan_id,
                no_source,
            ),
            RunEnding::Aborted { resource_epoch: 1 },
        );
        assert_eq!(
            run_ending(&Ok(true), &plan_id, no_source),
            RunEnding::Succeeded { had_changes: true },
        );
        assert_eq!(
            run_ending(&Ok(false), &plan_id, no_source),
            RunEnding::Succeeded { had_changes: false },
        );
    }

    /// A reader of plan sources for an error that names none.
    fn no_source(_file: &str) -> Option<String> {
        None
    }

    /// A scratch plan directory, planned as the worker plans it.
    struct ScratchPlans {
        dir: tempfile::TempDir,
    }

    impl ScratchPlans {
        /// Write each `(name, source)` of `files` into a fresh directory.
        fn new(files: &[(&str, &str)]) -> Self {
            let dir = tempfile::TempDir::new().expect("create the scratch plan directory");
            for (name, source) in files {
                std::fs::write(dir.path().join(name), source).expect("write a plan file");
            }
            Self { dir }
        }

        /// The path of the file `name`, as a plan error names it.
        fn file(&self, name: &str) -> String {
            self.dir.path().join(name).display().to_string()
        }

        /// Plan `plan.lusid` with no parameters, and return the kind of the
        /// error in the final event of the run that the plan's error ends.
        /// The system is a fixed one, which no plan here reads.
        async fn failed_kind(&self) -> RunErrorKind {
            let plan_id = PlanId::Path(self.dir.path().join("plan.lusid"));
            let system = System {
                hostname: Hostname::from("scratch".to_string()),
                arch: Arch::X86_64,
                os: Os::Linux(Linux::Debian { version: 13 }),
                user: User {
                    name: "scratch".into(),
                    home: "/home/scratch".into(),
                    primary_group: "scratch".into(),
                },
            };
            let error = plan(
                plan_id.clone(),
                None,
                &ParamsContext::new(self.dir.path()),
                &mut Store::new(&self.dir.path().join("cache")),
                &system,
            )
            .await
            .expect_err("the plan has a mistake");
            match run_ending(&Err(error.into()), &plan_id, read_plan_source) {
                RunEnding::Failed { error } => error.kind,
                other => panic!("a plan error fails the run, got {other:?}"),
            }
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
                file: plans.file("plan.lusid"),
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
    /// marks the end of input by a count of characters, 26 here, which
    /// falls short of the file's 27 bytes. The place is the file's end:
    /// line 3, past its 6 characters.
    #[tokio::test]
    async fn a_parse_error_at_the_end_of_input_is_placed_at_the_file_s_end() {
        let plan = "# é\nname: \"scratch\"\nsetup:";
        assert_placed(plan, (3, 7), (3, 7)).await;
    }

    /// A plan file that cannot be read has no place in it to point at, and
    /// the error still names the file.
    #[tokio::test]
    async fn a_plan_error_with_no_span_names_the_file() {
        let plans = ScratchPlans::new(&[]);
        assert_eq!(
            plans.failed_kind().await,
            RunErrorKind::Plan {
                file: plans.file("plan.lusid"),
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
                file: plans.file("nested.lusid"),
                span: None,
            },
            "a nested plan file that is not there",
        );

        let plans = ScratchPlans::new(&[("plan.lusid", root), ("nested.lusid", nested)]);
        assert_eq!(
            plans.failed_kind().await,
            RunErrorKind::Plan {
                file: plans.file("nested.lusid"),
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
                file: plans.file("nested.lusid"),
                span: spanning((5, 5), (9, 1)),
            },
        );
    }

    /// Rimu's offsets are a line's first byte plus characters into the
    /// line. A position counts lines and characters from 1, a multi-byte
    /// character as one, and an offset past the end of its line or of the
    /// source lands just past the last character.
    #[test]
    fn a_position_counts_lines_and_characters_from_one() {
        let position = |line, column| SourcePosition { line, column };
        // "é" is two bytes: line 2 starts at byte 4, line 3 at byte 10.
        let source = "aé\nb: c\r\nd";
        assert_eq!(source_position(source, 0), position(1, 1));
        assert_eq!(source_position(source, 2), position(1, 3));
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

    fn handler_op() -> Operation {
        Operation::Command(CommandOperation {
            command: "true".to_string(),
            executor: CommandExecutor::Shell,
            sudo: false,
        })
    }

    fn resource_leaf(path: &str) -> PlanTree<Resource> {
        PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: Resource::File(FileResource::Present {
                path: FilePath::new(path),
                sudo: false,
            }),
        }
    }

    fn handler_branch(children: Vec<PlanTree<Resource>>) -> PlanTree<Resource> {
        PlanTree::Branch {
            meta: PlanMeta {
                handlers: vec![handler_op()],
                ..PlanMeta::default()
            },
            children,
        }
    }

    fn plain_branch(children: Vec<PlanTree<Resource>>) -> PlanTree<Resource> {
        PlanTree::Branch {
            meta: PlanMeta::default(),
            children,
        }
    }

    /// Pre-order arena layout: root branch is 0; its handler-bearing child
    /// branch is 1; that branch's two leaves are 2 and 3.
    #[test]
    fn parent_of_records_each_node_pointing_at_its_branch() {
        let tree = plain_branch(vec![handler_branch(vec![
            resource_leaf("/a"),
            resource_leaf("/b"),
        ])]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        assert_eq!(parent_of.get(&0), None, "root has no parent entry");
        assert_eq!(
            parent_of.get(&1),
            Some(&0),
            "handler branch's parent is root"
        );
        assert_eq!(
            parent_of.get(&2),
            Some(&1),
            "leaf /a's parent is handler branch"
        );
        assert_eq!(
            parent_of.get(&3),
            Some(&1),
            "leaf /b's parent is handler branch"
        );
    }

    #[test]
    fn nearest_handler_ancestor_skips_intermediate_no_handler_branches() {
        // root (no handlers) -> handler-bearing branch -> no-handler branch -> leaf.
        // The leaf's nearest handler ancestor is the handler-bearing branch
        // (two parent hops), not the immediate no-handler parent.
        let tree = plain_branch(vec![handler_branch(vec![plain_branch(vec![
            resource_leaf("/a"),
        ])])]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        // Arena layout: 0=root, 1=handler-branch, 2=no-handler-branch, 3=leaf.
        let leaf_idx = 3;
        let handler_branch_idx = 1;
        assert_eq!(
            nearest_handler_ancestor(leaf_idx, &parent_of, &flat),
            Some(handler_branch_idx),
        );
    }

    #[test]
    fn nearest_handler_ancestor_returns_nearest_not_outermost() {
        // outer (handlers) -> inner (handlers) -> leaf. The innermost
        // handler-bearing branch wins regardless of how deep the nesting is.
        let tree = plain_branch(vec![handler_branch(vec![handler_branch(vec![
            resource_leaf("/a"),
        ])])]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        // Arena layout: 0=root, 1=outer-handler, 2=inner-handler, 3=leaf.
        let leaf_idx = 3;
        let inner_handler_idx = 2;
        assert_eq!(
            nearest_handler_ancestor(leaf_idx, &parent_of, &flat),
            Some(inner_handler_idx),
        );
    }

    #[test]
    fn nearest_handler_ancestor_returns_none_when_no_ancestor_has_handlers() {
        let tree = plain_branch(vec![resource_leaf("/a")]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        assert_eq!(nearest_handler_ancestor(1, &parent_of, &flat), None);
    }

    #[test]
    fn build_latest_epoch_records_max_epoch_per_handler_branch() {
        // Two leaves under one handler-bearing branch, placed in epochs 0 and 2.
        let tree = plain_branch(vec![handler_branch(vec![
            resource_leaf("/a"),
            resource_leaf("/b"),
        ])]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        // Arena layout: 0=root, 1=handler-branch, 2=leaf /a, 3=leaf /b.
        let epochs = vec![
            vec![(
                2,
                Resource::File(FileResource::Present {
                    path: FilePath::new("/a"),
                    sudo: false,
                }),
            )],
            vec![],
            vec![(
                3,
                Resource::File(FileResource::Present {
                    path: FilePath::new("/b"),
                    sudo: false,
                }),
            )],
        ];

        let latest = build_latest_epoch_by_branch(&epochs, &parent_of, &flat);
        assert_eq!(latest.get(&1), Some(&2), "branch's latest epoch is 2");
        assert_eq!(
            latest.len(),
            1,
            "only the handler-bearing branch is tracked"
        );
    }

    #[test]
    fn build_latest_epoch_skips_branches_without_handlers() {
        let tree = plain_branch(vec![resource_leaf("/a")]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        let epochs = vec![vec![(
            1,
            Resource::File(FileResource::Present {
                path: FilePath::new("/a"),
                sudo: false,
            }),
        )]];
        let latest = build_latest_epoch_by_branch(&epochs, &parent_of, &flat);
        assert!(latest.is_empty());
    }

    fn file_resource(path: &str) -> Resource {
        Resource::File(FileResource::Present {
            path: FilePath::new(path),
            sudo: false,
        })
    }

    #[test]
    fn build_atom_epoch_map_records_each_leaf_with_its_epoch() {
        // Two leaves in epoch 0, one in epoch 2, empty epoch 1.
        let epochs: Vec<Vec<(usize, Resource)>> = vec![
            vec![(2, file_resource("/a")), (3, file_resource("/b"))],
            vec![],
            vec![(5, file_resource("/c"))],
        ];

        let map = build_atom_epoch_map(&epochs);

        assert_eq!(map.len(), 3, "every leaf is represented exactly once");
        assert_eq!(map.get(&2), Some(&0));
        assert_eq!(map.get(&3), Some(&0));
        assert_eq!(map.get(&5), Some(&2));
        assert!(!map.contains_key(&0), "branch indices are not keys");
    }

    #[test]
    fn build_atom_epoch_map_is_empty_for_no_epochs() {
        let epochs: Vec<Vec<(usize, Resource)>> = vec![];
        assert!(build_atom_epoch_map(&epochs).is_empty());
    }

    #[test]
    fn parse_ack_accepts_apply_and_abort() {
        assert_eq!(parse_ack(r#"{"action":"apply"}"#), AckAction::Apply);
        assert_eq!(parse_ack(r#"{"action":"abort"}"#), AckAction::Abort);
        // Trailing whitespace must not break parsing (newline-delimited
        // protocol leaves a `\n` only if the producer didn't strip it).
        assert_eq!(parse_ack(r#" {"action":"apply"} "#), AckAction::Apply);
    }

    #[test]
    fn parse_ack_treats_malformed_input_as_abort() {
        // Anything that isn't a recognized ack falls to Abort; the producer
        // never assumes consent from a garbled line.
        for bad in &[
            "",
            "{}",
            r#"{"action":"maybe"}"#,
            "apply",
            "{not json",
            r#"{"action":42}"#,
        ] {
            assert_eq!(parse_ack(bad), AckAction::Abort, "input: {bad:?}");
        }
    }

    #[tokio::test]
    async fn ack_reader_yes_always_returns_apply() {
        // With yes=true the reader returns Apply without ever inspecting
        // its line source - empty buffer here would otherwise EOF to Abort,
        // so this assertion checks the yes short-circuit is honored.
        let empty: &[u8] = b"";
        let mut reader = AckReader::from_reader(true, empty);
        assert_eq!(reader.next_ack().await, AckAction::Apply);
        assert_eq!(reader.next_ack().await, AckAction::Apply);
    }

    #[tokio::test]
    async fn ack_reader_reads_each_line_in_order() {
        let input: &[u8] = b"{\"action\":\"apply\"}\n{\"action\":\"abort\"}\n";
        let mut reader = AckReader::from_reader(false, input);
        assert_eq!(reader.next_ack().await, AckAction::Apply);
        assert_eq!(reader.next_ack().await, AckAction::Abort);
        // Past EOF -> Abort.
        assert_eq!(reader.next_ack().await, AckAction::Abort);
    }

    #[tokio::test]
    async fn ack_reader_eof_returns_abort() {
        // Parent closed stdin without sending any ack: treat as abort
        // rather than block forever or assume consent.
        let empty: &[u8] = b"";
        let mut reader = AckReader::from_reader(false, empty);
        assert_eq!(reader.next_ack().await, AckAction::Abort);
    }

    #[tokio::test]
    async fn ack_reader_malformed_line_returns_abort_then_continues() {
        // A garbage line aborts that prompt; the reader stays usable for
        // subsequent prompts (a follow-up apply ack still parses cleanly).
        let input: &[u8] = b"garbage\n{\"action\":\"apply\"}\n";
        let mut reader = AckReader::from_reader(false, input);
        assert_eq!(reader.next_ack().await, AckAction::Abort);
        assert_eq!(reader.next_ack().await, AckAction::Apply);
    }

    #[test]
    fn build_epoch_summary_truncates_long_change_lists() {
        let labels: Vec<ChangeLabel> = (0..MAX_CHANGE_LABELS + 5)
            .map(|i| ChangeLabel {
                atom_id: format!("/etc/foo-{i}"),
                kind: ChangeKind::Modified,
                summary: "modify".into(),
            })
            .collect();
        let total_labels = labels.len();
        let summary = build_epoch_summary(20, total_labels, 0, labels);
        assert_eq!(summary.change_labels.len(), MAX_CHANGE_LABELS);
        assert_eq!(summary.truncated_count, 5);
        // atoms_changed mirrors the producer's count, not the truncated
        // list length, so the consumer can report "5 changes (showing 16)".
        assert_eq!(summary.atoms_changed, total_labels);
    }

    #[test]
    fn build_epoch_summary_under_cap_keeps_everything() {
        let labels = vec![ChangeLabel {
            atom_id: "/etc/foo".into(),
            kind: ChangeKind::Modified,
            summary: "modify".into(),
        }];
        let summary = build_epoch_summary(1, 1, 0, labels);
        assert_eq!(summary.change_labels.len(), 1);
        assert_eq!(summary.truncated_count, 0);
    }

    #[test]
    fn format_aborted_by_user_handles_epoch_zero() {
        // Abort at the first epoch: don't claim earlier work happened.
        let msg = format_aborted_by_user(0, 3);
        assert!(msg.contains("resource epoch 1 of 3"));
        assert!(msg.contains("no earlier epochs ran"));
        assert!(!msg.contains("epochs 1"));
    }

    #[test]
    fn format_aborted_by_user_singularises_single_prior_epoch() {
        // Abort at epoch 1 (0-indexed) of 3: exactly one prior epoch ran,
        // so the message is singular rather than "epochs 1 through 1".
        let msg = format_aborted_by_user(1, 3);
        assert!(msg.contains("resource epoch 2 of 3"));
        assert!(msg.contains("epoch 1 has already been applied"));
        assert!(!msg.contains("through"));
    }

    #[test]
    fn format_aborted_by_user_lists_prior_epochs() {
        // Abort at epoch 2 (0-indexed) of 4: epochs 1 and 2 (one-based)
        // already ran. Use "through" for prose clarity rather than `..`.
        let msg = format_aborted_by_user(2, 4);
        assert!(msg.contains("resource epoch 3 of 4"));
        assert!(msg.contains("epochs 1 through 2"));
    }

    fn shell_op(cmd: &str) -> Operation {
        Operation::Command(CommandOperation {
            command: cmd.to_string(),
            executor: CommandExecutor::Shell,
            sudo: false,
        })
    }

    #[test]
    fn tag_subtree_attaches_atoms_to_every_leaf() {
        // Branch with two leaves: every descendant leaf inherits the same
        // atom set; branch metadata is preserved.
        let subtree: PlanTree<Operation> = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                PlanTree::Leaf {
                    meta: PlanMeta::default(),
                    node: shell_op("echo a"),
                },
                PlanTree::Leaf {
                    meta: PlanMeta::default(),
                    node: shell_op("echo b"),
                },
            ],
        };
        let atoms: BTreeSet<usize> = [3, 4].into_iter().collect();
        let tagged = tag_subtree_with_atoms(&atoms, subtree);
        let leaves = collect_leaves(&tagged);
        assert_eq!(leaves.len(), 2);
        for (leaf_atoms, _) in &leaves {
            assert_eq!(leaf_atoms, &atoms);
        }
    }

    fn collect_leaves<T: Clone>(tree: &PlanTree<T>) -> Vec<T> {
        match tree {
            Tree::Leaf { node, .. } => vec![node.clone()],
            Tree::Branch { children, .. } => children.iter().flat_map(collect_leaves).collect(),
        }
    }

    #[test]
    fn merge_with_attributions_unions_atoms_across_dedup() {
        // Two identical Command ops from different atoms collapse to one
        // merged op carrying the union of their atom sets.
        let op = shell_op("reload nginx");
        let merged = merge_with_attributions(vec![
            (BTreeSet::from([1]), op.clone()),
            (BTreeSet::from([7]), op),
        ]);
        assert_eq!(merged.len(), 1);
        let (atoms, _) = &merged[0];
        assert_eq!(atoms, &BTreeSet::from([1, 7]));
    }

    #[test]
    fn merge_with_attributions_keeps_distinct_ops_separate_but_unions_family() {
        // Two distinct Command ops won't dedup, but both inherit the family
        // union - this is the conservative over-attribution noted in the
        // function's doc-comment.
        let merged = merge_with_attributions(vec![
            (BTreeSet::from([1]), shell_op("echo a")),
            (BTreeSet::from([2]), shell_op("echo b")),
        ]);
        assert_eq!(merged.len(), 2);
        for (atoms, _) in &merged {
            assert_eq!(atoms, &BTreeSet::from([1, 2]));
        }
    }

    #[test]
    fn merge_with_attributions_empty_input_is_empty_output() {
        let merged = merge_with_attributions(Vec::new());
        assert!(merged.is_empty());
    }

    /// Drain `input` through `read_chunk` and return one `Vec<u8>` per
    /// chunk. EOF returns the final non-terminated tail as its own
    /// chunk; a clean EOF after a terminator returns nothing.
    async fn drain_chunks(input: &[u8]) -> Vec<Vec<u8>> {
        let mut reader = tokio::io::BufReader::new(input);
        let mut chunks = Vec::new();
        loop {
            let mut buf = Vec::new();
            let got = read_chunk(&mut reader, &mut buf).await.unwrap();
            if !got {
                break;
            }
            chunks.push(buf);
        }
        chunks
    }

    #[tokio::test]
    async fn read_chunk_splits_on_lf() {
        let chunks = drain_chunks(b"hello\nworld\n").await;
        assert_eq!(chunks, vec![b"hello\n".to_vec(), b"world\n".to_vec()]);
    }

    #[tokio::test]
    async fn read_chunk_splits_on_bare_cr() {
        let chunks = drain_chunks(b"hello\rworld\r").await;
        assert_eq!(chunks, vec![b"hello\r".to_vec(), b"world\r".to_vec()]);
    }

    #[tokio::test]
    async fn read_chunk_treats_crlf_as_two_chunks() {
        // CR and LF are independent delimiters; CRLF input ships as
        // `b"...\r"` then `b"\n"`. vt100 on the consumer reconstructs
        // identical screen state.
        let chunks = drain_chunks(b"hello\r\nworld\r\n").await;
        assert_eq!(
            chunks,
            vec![
                b"hello\r".to_vec(),
                b"\n".to_vec(),
                b"world\r".to_vec(),
                b"\n".to_vec(),
            ],
        );
    }

    #[tokio::test]
    async fn read_chunk_mixed_delimiters() {
        let chunks = drain_chunks(b"a\rb\nc\r\nd").await;
        assert_eq!(
            chunks,
            vec![
                b"a\r".to_vec(),
                b"b\n".to_vec(),
                b"c\r".to_vec(),
                b"\n".to_vec(),
                b"d".to_vec(),
            ],
        );
    }

    #[tokio::test]
    async fn read_chunk_eof_tail_without_terminator() {
        let chunks = drain_chunks(b"hello").await;
        assert_eq!(chunks, vec![b"hello".to_vec()]);
    }

    #[tokio::test]
    async fn read_chunk_empty_input_yields_no_chunks() {
        let chunks = drain_chunks(b"").await;
        assert!(chunks.is_empty());
    }
}
