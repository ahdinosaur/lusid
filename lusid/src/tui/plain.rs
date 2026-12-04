//! Plain-log fallback for when ratatui is not appropriate (non-TTY stdout,
//! or `--no-tui` set on the CLI). Folds the same `AppUpdate` stream into the
//! same [`AppView`] as the ratatui mode, but emits a one-line digest per
//! event to the parent process's stderr instead of drawing.
//!
//! All output goes to stderr. Stdout is left empty: under `--json` it is
//! the worker's stream, which [`super::pass_through`] passes on with no
//! digest.

use std::future::Future;
use std::pin::Pin;

use lusid_apply_stdio::{
    AppUpdate, AppView, LeafState, Phase, RunEnding, RunErrorKind, StreamError, StreamReader,
};
use lusid_render::Render;
use lusid_resource::AtomKey;
use lusid_tree::Tree;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};

use super::{TuiError, kind_word, placed};

/// Drive plain-log mode. Same signature shape as [`super::tui`]: reads the
/// worker's stream from `stdout`, raw stderr lines from `stderr`, races the
/// `wait` future. Returns when the child exits and both streams drain, with
/// the worker's failure if it failed, and else with the reader's refusal of
/// a stream that ended with no final event. A stream that is refused while
/// it is read ends the run at once. Either refusal is a line of the digest
/// too, which starts with `run failed: `.
///
/// `stdin` mirrors [`super::tui`]'s parameter; plain mode has no interactive
/// confirm so it never writes acks.
pub async fn plain<Stdin, Stdout, Stderr, Wait, WaitError>(
    _stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
) -> Result<(), TuiError>
where
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Wait: Future<Output = Result<(), WaitError>>,
    WaitError: Into<TuiError>,
{
    let mut app = AppView::default();
    let mut reader = StreamReader::new();
    // What the reader said of the stream's end, once it was seen.
    let mut stream_end: Result<(), StreamError> = Ok(());
    let mut stdout_lines = BufReader::new(stdout).lines();
    let mut stderr_lines = BufReader::new(stderr).lines();
    let mut stdout_done = false;
    let mut stderr_done = false;
    let mut outcome: Option<Result<(), TuiError>> = None;

    tokio::pin!(wait);

    loop {
        if outcome.is_some() && stdout_done && stderr_done {
            break;
        }

        tokio::select! {
            result = &mut wait, if outcome.is_none() => {
                outcome = Some(result.map_err(Into::into));
            }

            line = stdout_lines.next_line(), if !stdout_done => {
                match line {
                    Ok(Some(line)) => {
                        let read = reader
                            .read(line.as_bytes())
                            .inspect_err(|refusal| eprintln!("{}", refusal_line(refusal)))?;
                        if let Some(sequenced) = read {
                            let update = sequenced.event;
                            // The digest is computed against pre-fold state.
                            // Every event whose digest references a leaf
                            // label only needs its `resource` field, which the
                            // fold never rewrites, so pre-fold is equivalent
                            // and avoids cloning the update.
                            if let Some(text) = digest(&update, &app) {
                                eprintln!("{text}");
                            }
                            app = app.update(update)?;
                        }
                    }
                    Ok(None) => {
                        stdout_done = true;
                        stream_end = reader.end();
                        if let Err(refusal) = &stream_end {
                            eprintln!("{}", refusal_line(refusal));
                        }
                    }
                    Err(err) => return Err(err.into()),
                }
            }

            line = stderr_lines.next_line(), if !stderr_done => {
                match line {
                    Ok(Some(line)) => {
                        if !line.trim().is_empty() {
                            eprintln!("{line}");
                        }
                    }
                    Ok(None) => stderr_done = true,
                    Err(err) => return Err(err.into()),
                }
            }
        }
    }

    // The worker's own failure comes first: it holds the exit code, and a
    // worker that failed is why its stream has no final event.
    match outcome {
        None => Ok(()),
        Some(result) => result.and(stream_end.map_err(Into::into)),
    }
}

/// Render one [`AppUpdate`] into its digest: one line, or two for the final
/// event of a run that failed on a probe, whose atom is reported failed
/// first. `None` for events the plain log intentionally suppresses
/// (`ResourcesStart`/`ResourcesComplete` only bracket the single tree event,
/// and `StreamVersion` is the reader's to check).
///
/// An event names an atom by its key, and so does its line. `app` is the
/// *pre-fold* view, used to put the atom's `resource` label after the key,
/// from the resources tree that arrived earlier.
pub(crate) fn digest(update: &AppUpdate, app: &AppView) -> Option<String> {
    match update {
        AppUpdate::ResourceParams { resource_params } => {
            let n = count_tree_leaves(resource_params);
            Some(format!("parsed plan: {n} items"))
        }
        AppUpdate::StreamVersion { .. }
        | AppUpdate::ResourcesStart {}
        | AppUpdate::ResourcesComplete {} => None,
        AppUpdate::ResourcesNode { tree, .. } => {
            let n = count_tree_leaves(tree);
            Some(format!("expanded to {n} atoms"))
        }
        AppUpdate::PipelineInfo {
            resource_epochs_total,
            ..
        } => Some(format!(
            "scheduled {resource_epochs_total} resource epoch(s)"
        )),
        AppUpdate::ResourceStatesNodeStart { atom } => {
            Some(format!("[probe] {}", atom_name(app, atom)))
        }
        AppUpdate::ResourceStatesNodeComplete { atom, state } => Some(format!(
            "[probed] {}: {}",
            atom_name(app, atom),
            state.render().to_plain_string()
        )),
        AppUpdate::ResourceChangesNode { atom, change } => {
            let name = atom_name(app, atom);
            match change {
                None => Some(format!("[ok] {name}: no change")),
                Some(change) => Some(format!(
                    "[change] {name}: {}",
                    change.render().to_plain_string()
                )),
            }
        }
        AppUpdate::OperationsNode { atom, operations } => {
            let n = count_tree_leaves(operations);
            Some(format!("[ops] {}: {n} operation(s)", atom_name(app, atom)))
        }
        AppUpdate::OperationsApplyEpochAdded {
            epoch_index,
            resource_epoch,
            phase,
            operations,
        } => {
            let phase_tag = match phase {
                Phase::Change => "change",
                Phase::OnChange => "on-change",
            };
            Some(format!(
                "[epoch] #{epoch_index} (resource {resource_epoch} phase {phase_tag}): {} operation(s)",
                operations.len()
            ))
        }
        AppUpdate::OperationApplyStart { index: (e, o) } => Some(format!("[op] {e}.{o} start")),
        AppUpdate::OperationApplyStdout {
            index: (e, o),
            stdout,
        } => Some(format!("[op {e}.{o}] {}", scrub_for_log(stdout))),
        AppUpdate::OperationApplyStderr {
            index: (e, o),
            stderr,
        } => Some(format!("[op {e}.{o} err] {}", scrub_for_log(stderr))),
        AppUpdate::OperationApplyComplete {
            index: (e, o),
            error,
        } => match error {
            None => Some(format!("[ok] op {e}.{o}")),
            Some(msg) => Some(format!("[err] op {e}.{o}: {msg}")),
        },
        AppUpdate::ResourceApplyFailed { atom, error } => {
            Some(format!("[failed] {}: {error}", atom_name(app, atom)))
        }
        // Plain mode auto-acks via --yes upstream (the CLI refuses non-TTY
        // apply without --yes), so a producer-side `EpochReady` here is
        // strictly informational; surface it as a one-liner.
        AppUpdate::EpochReady {
            resource_epoch,
            summary,
        } => Some(format!(
            "[epoch {} ready] {} atom(s), {} changed, {} handler(s) pending",
            resource_epoch + 1,
            summary.atoms_total,
            summary.atoms_changed,
            summary.handlers_pending,
        )),
        // A preview's last word before the final event. Each atom that
        // would change has its `[change]` line above.
        AppUpdate::ChangeSet(change_set) => {
            let answers = change_set.answers();
            let changing = answers.iter().filter(|answer| answer.is_change()).count();
            Some(format!(
                "[change set] {}: {changing} of {} atom(s) would change, {} handler(s) would fire",
                change_set.digest(),
                answers.len(),
                change_set.handlers().len(),
            ))
        }
        AppUpdate::RunEnded(ending) => {
            let line = ending_line(ending, app);
            Some(match failed_probe_line(ending, app) {
                Some(failed) => format!("{failed}\n{line}"),
                None => line,
            })
        }
    }
}

/// The `[failed]` line for the atom whose probe ended the run, as
/// `ResourceApplyFailed` gives one to an atom whose operation failed. A
/// failed probe has no event of its own: the final event's error names its
/// atom. `None` for every other ending.
fn failed_probe_line(ending: &RunEnding, app: &AppView) -> Option<String> {
    let RunEnding::Failed { error } = ending else {
        return None;
    };
    let RunErrorKind::Probe { atom } = &error.kind else {
        return None;
    };
    Some(format!(
        "[failed] {}: {}",
        atom_name(app, atom),
        error.message
    ))
}

/// The line for the final event, which says how the run ended. It starts
/// with `run `, as [`refusal_line`]'s does and no other line of this log,
/// so a reader can find it among the worker's own log lines: the worker logs
/// a failed run's error after its last event, and that line is passed
/// through beside this one, before it or after.
///
/// A failed operation names its atoms as a `[failed]` line does, by key
/// and label, and so does a failed probe its one atom. A plan error says
/// where it is, as `<file>:<line>:<column>`, or its file alone where it has
/// no span.
fn ending_line(ending: &RunEnding, app: &AppView) -> String {
    match ending {
        RunEnding::Succeeded { had_changes } => {
            let n = count_changed_leaves(app);
            // Producer is authoritative on the boolean; the count is a hint.
            // When the count is 0 but `had_changes` is true (e.g. an event
            // got dropped), surface the boolean rather than misreporting
            // zero.
            if *had_changes && n > 0 {
                format!("run succeeded: {n} change(s)")
            } else if *had_changes {
                "run succeeded: changes applied".to_string()
            } else {
                "run succeeded: no changes".to_string()
            }
        }
        RunEnding::Aborted { resource_epoch } => {
            format!("run aborted at epoch {}", resource_epoch + 1)
        }
        RunEnding::Failed { error } => {
            let kind = kind_word(&error.kind);
            let message = &error.message;
            match &error.kind {
                RunErrorKind::Operation { atoms } if !atoms.is_empty() => {
                    let atoms: Vec<String> =
                        atoms.iter().map(|atom| atom_name(app, atom)).collect();
                    format!("run failed ({kind}): {}: {message}", atoms.join(", "))
                }
                RunErrorKind::Probe { atom } => {
                    format!("run failed ({kind}): {}: {message}", atom_name(app, atom))
                }
                _ => format!("run failed ({kind}): {}", placed(&error.kind, message)),
            }
        }
    }
}

/// The line for a stream the reader refused, at a line or at its end,
/// which says the run failed. A stream ends with no final event when the
/// worker could not write one, as when it is killed.
fn refusal_line(refusal: &StreamError) -> String {
    format!("run failed: {refusal}")
}

/// Maximum length of an operation-output line in the plain-mode digest.
/// Long lines (e.g. progress meters that pack many control sequences into
/// one event) get truncated with an ellipsis so they don't flood the log.
const SCRUB_MAX_LEN: usize = 240;

/// Strip ANSI control sequences and bare `\r` characters from a byte slice,
/// then truncate to `SCRUB_MAX_LEN` chars for plain-log display. The
/// terminal-emulator path in the TUI interprets these bytes; the plain
/// renderer just writes lines to stderr, so a noisy `pacman -S` with cursor
/// moves and colour escapes would otherwise dump literal `\x1b[31m` runs.
/// Non-UTF-8 bytes pass through as U+FFFD via `from_utf8_lossy`.
fn scrub_for_log(bytes: &[u8]) -> String {
    let lossy = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(lossy.len());
    let mut chars = lossy.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                // CSI sequence: ESC '[' params... final-byte. The final
                // byte is 0x40..=0x7E. Two-char sequences (ESC + non-`[`)
                // are dropped by simply consuming the next char without
                // emitting it.
                if let Some('[') = chars.next() {
                    for inner in chars.by_ref() {
                        if matches!(inner, '\x40'..='\x7e') {
                            break;
                        }
                    }
                }
            }
            // CR/LF are chunk terminators kept on the wire for the TUI
            // pane; the plain log writes one line per event via `eprintln!`,
            // so re-emitting them here would produce blank lines or
            // mid-line breaks. Bell is just noise.
            '\r' | '\n' | '\x07' => {}
            _ => out.push(c),
        }
    }
    if out.chars().count() > SCRUB_MAX_LEN {
        let truncated: String = out.chars().take(SCRUB_MAX_LEN).collect();
        format!("{truncated}…")
    } else {
        out
    }
}

/// How a line names the atom of `key`: the key, then the resource's
/// `Display` rendering, as `file:/etc/motd FilePresent(/etc/motd)`. The
/// key alone where the view holds no such atom, as before the resources
/// tree arrived.
fn atom_name(app: &AppView, key: &AtomKey) -> String {
    match app.state_of_atom(key) {
        Some(state) => format!("{key} {}", state.resource().render().to_plain_string()),
        None => key.to_string(),
    }
}

/// Count leaves in any `lusid_tree::Tree`. Works on `PlanTree<ResourceParams>`,
/// `PlanTree<Atom>`, and `PlanTree<Operation>` since they all alias to
/// `Tree<N, PlanMeta>`.
fn count_tree_leaves<N, M>(tree: &Tree<N, M>) -> usize {
    match tree {
        Tree::Leaf { .. } => 1,
        Tree::Branch { children, .. } => children.iter().map(count_tree_leaves).sum(),
    }
}

/// Count leaves whose computed diff was non-empty: `LeafState::Changed`
/// and `LeafState::Failed` (the latter had a change the apply attempted
/// but couldn't complete).
fn count_changed_leaves(app: &AppView) -> usize {
    let Some(tree) = app.resources.as_ref() else {
        return 0;
    };
    tree.leaves()
        .filter(|state| matches!(state, LeafState::Changed { .. } | LeafState::Failed { .. }))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lusid_apply_stdio::{
        AppUpdate, AtomAnswer, ChangeSet, RunError, SourcePosition, SourceSpan,
    };
    use lusid_operation::operations::file::FilePath;
    use lusid_plan::{Atom, PlanMeta, PlanTree};
    use lusid_resource::{
        Resource, ResourceChange, ResourceParams, ResourceState,
        apt::{AptChange, AptParams},
        file::{FileResource, FileState},
    };

    /// The key of the atom [`resource_leaf`] makes for `path`.
    fn key(path: &str) -> AtomKey {
        AtomKey::new("file", path)
    }

    fn resource_leaf(path: &str) -> PlanTree<Atom> {
        let resource = Resource::File(FileResource::Present {
            path: FilePath::new(path),
            sudo: false,
        });
        PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: Atom::of(resource, "item".parse().expect("the test's path is one")),
        }
    }

    fn params_tree(n: usize) -> PlanTree<ResourceParams> {
        let children = (0..n)
            .map(|i| PlanTree::Leaf {
                meta: PlanMeta::default(),
                node: ResourceParams::Apt(AptParams::Package {
                    package: format!("pkg-{i}"),
                }),
            })
            .collect();
        PlanTree::Branch {
            meta: PlanMeta::default(),
            children,
        }
    }

    fn folded(updates: Vec<AppUpdate>) -> AppView {
        let mut v = AppView::default();
        for u in updates {
            v = v.update(u).expect("update should succeed");
        }
        v
    }

    #[test]
    fn digest_parsed_plan_counts_items() {
        let update = AppUpdate::ResourceParams {
            resource_params: params_tree(3),
        };
        let line = digest(&update, &AppView::default()).unwrap();
        assert_eq!(line, "parsed plan: 3 items");
    }

    #[test]
    fn digest_resources_node_counts_atoms() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/a"), resource_leaf("/b")],
        };
        let update = AppUpdate::ResourcesNode { tree };
        let line = digest(&update, &AppView::default()).unwrap();
        assert_eq!(line, "expanded to 2 atoms");
    }

    #[test]
    fn digest_brackets_are_suppressed() {
        let app = AppView::default();
        assert!(digest(&AppUpdate::ResourcesStart {}, &app).is_none());
        assert!(digest(&AppUpdate::ResourcesComplete {}, &app).is_none());
    }

    #[test]
    fn digest_probe_lifecycle_emits_atom_label() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/etc/foo"), resource_leaf("/etc/bar")],
        };
        // Apply the tree-arrival event first; subsequent digests read leaf
        // labels from this folded state.
        let app = folded(vec![
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode { tree },
        ]);

        let start = AppUpdate::ResourceStatesNodeStart {
            atom: key("/etc/foo"),
        };
        let line = digest(&start, &app).unwrap();
        assert_eq!(line, "[probe] file:/etc/foo FilePresent(/etc/foo)");

        let complete = AppUpdate::ResourceStatesNodeComplete {
            atom: key("/etc/foo"),
            state: ResourceState::File(FileState::Absent),
        };
        let line = digest(&complete, &app).unwrap();
        assert_eq!(line, "[probed] file:/etc/foo FilePresent(/etc/foo): Absent");

        // An atom the view does not hold is named by its key alone.
        let line = digest(&start, &AppView::default()).unwrap();
        assert_eq!(line, "[probe] file:/etc/foo");
    }

    #[test]
    fn digest_no_change_and_change_paths_differ() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/a"), resource_leaf("/b")],
        };
        let app = folded(vec![
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode { tree },
            AppUpdate::ResourceStatesNodeStart { atom: key("/a") },
            AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: ResourceState::File(FileState::Absent),
            },
        ]);

        let no_change = AppUpdate::ResourceChangesNode {
            atom: key("/a"),
            change: None,
        };
        let line = digest(&no_change, &app).unwrap();
        assert!(line.contains("no change"));

        let change = AppUpdate::ResourceChangesNode {
            atom: key("/a"),
            change: Some(ResourceChange::Apt(AptChange::Install {
                package: "nginx".into(),
            })),
        };
        let line = digest(&change, &app).unwrap();
        assert!(line.contains("[change]"));
        assert!(line.contains("nginx"));
    }

    /// A view whose one atom, the file `/a`, is folded as far as `Changed`.
    fn changed_leaf_view() -> AppView {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/a")],
        };
        folded(vec![
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode { tree },
            AppUpdate::ResourceStatesNodeStart { atom: key("/a") },
            AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: ResourceState::File(FileState::Absent),
            },
            AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: Some(ResourceChange::Apt(AptChange::Install {
                    package: "nginx".into(),
                })),
            },
        ])
    }

    fn ended(ending: RunEnding) -> AppUpdate {
        AppUpdate::RunEnded(ending)
    }

    #[test]
    fn digest_change_set_counts_what_would_change_and_gives_the_digest() {
        let answer = |path: &str, change: Option<ResourceChange>| {
            let PlanTree::Leaf { node: atom, .. } = resource_leaf(path) else {
                unreachable!("`resource_leaf` makes a leaf");
            };
            AtomAnswer::new(&atom, false, change)
        };
        let install = ResourceChange::Apt(AptChange::Install {
            package: "nginx".into(),
        });
        let change_set = ChangeSet::new(
            vec![answer("/a", Some(install)), answer("/b", None)],
            vec![],
        );
        let digest_of_set = change_set.digest().to_string();

        let line = digest(&AppUpdate::ChangeSet(change_set), &AppView::default()).unwrap();

        assert_eq!(
            line,
            format!(
                "[change set] {digest_of_set}: 1 of 2 atom(s) would change, 0 handler(s) would fire"
            )
        );
    }

    #[test]
    fn digest_succeeded_branches_on_had_changes() {
        // No fold yet -> the count helper returns 0, so we fall back to
        // the boolean-only summary.
        let line = digest(
            &ended(RunEnding::Succeeded { had_changes: true }),
            &AppView::default(),
        )
        .unwrap();
        assert_eq!(line, "run succeeded: changes applied");

        let line = digest(
            &ended(RunEnding::Succeeded { had_changes: false }),
            &AppView::default(),
        )
        .unwrap();
        assert_eq!(line, "run succeeded: no changes");
    }

    #[test]
    fn digest_succeeded_reports_count_when_changes_are_visible() {
        let line = digest(
            &ended(RunEnding::Succeeded { had_changes: true }),
            &changed_leaf_view(),
        )
        .unwrap();
        assert_eq!(line, "run succeeded: 1 change(s)");
    }

    #[test]
    fn digest_aborted_names_the_epoch_one_based() {
        let line = digest(
            &ended(RunEnding::Aborted { resource_epoch: 0 }),
            &AppView::default(),
        )
        .unwrap();
        assert_eq!(line, "run aborted at epoch 1");
    }

    #[test]
    fn digest_failed_gives_the_kind_and_the_message() {
        let line = digest(
            &ended(RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::Secrets,
                    message: "no alias for identity".into(),
                },
            }),
            &AppView::default(),
        )
        .unwrap();
        assert_eq!(line, "run failed (secrets): no alias for identity");
    }

    /// A plan error's line gives where it is before the message: the file,
    /// then the line and the column where the error has a span.
    #[test]
    fn digest_failed_plan_gives_the_file_and_the_place() {
        let failed = |span| {
            let error = RunError {
                kind: RunErrorKind::Plan {
                    file: "/project/plan.lusid".into(),
                    span,
                },
                message: "Failed to load plan source".into(),
            };
            digest(&ended(RunEnding::Failed { error }), &AppView::default()).unwrap()
        };
        let span = SourceSpan {
            start: SourcePosition {
                line: 7,
                column: 14,
            },
            end: SourcePosition {
                line: 7,
                column: 22,
            },
        };
        assert_eq!(
            failed(Some(span)),
            "run failed (plan): /project/plan.lusid:7:14: Failed to load plan source"
        );
        assert_eq!(
            failed(None),
            "run failed (plan): /project/plan.lusid: Failed to load plan source"
        );
    }

    #[test]
    fn digest_failed_operation_names_each_atom() {
        let app = changed_leaf_view();

        let line = digest(
            &ended(RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::Operation {
                        atoms: vec![key("/a")],
                    },
                    message: "command failed".into(),
                },
            }),
            &app,
        )
        .unwrap();
        assert_eq!(
            line,
            "run failed (operation): file:/a FilePresent(/a): command failed"
        );
    }

    /// A failed probe has no event of its own, so the final event's digest
    /// reports its atom failed, as a `[failed]` line, and then says how the
    /// run ended, naming the atom the same way.
    #[test]
    fn digest_failed_probe_reports_its_atom_failed_and_names_it() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/a")],
        };
        let app = folded(vec![
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode { tree },
            AppUpdate::ResourceStatesNodeStart { atom: key("/a") },
        ]);
        let digest = digest(
            &ended(RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::Probe { atom: key("/a") },
                    message: "no such program".into(),
                },
            }),
            &app,
        )
        .unwrap();
        assert_eq!(
            digest.lines().collect::<Vec<_>>(),
            [
                "[failed] file:/a FilePresent(/a): no such program",
                "run failed (probe): file:/a FilePresent(/a): no such program",
            ]
        );
    }

    /// A stream the reader refuses is a failed run: the renderer says so
    /// in a line of its own, which starts as the final event's line does.
    #[test]
    fn a_refused_stream_is_a_failed_run() {
        // A stream that ends with no final event, as when the worker is
        // killed.
        assert_eq!(
            refusal_line(&StreamError::NoFinalEvent),
            "run failed: the worker's stream ended with no final event",
        );
        assert_eq!(
            refusal_line(&StreamError::UnknownVersion { read: 2, known: 1 }),
            "run failed: the worker's stream is version 2, and this lusid reads version 1",
        );
    }

    #[test]
    fn digest_counts_nested_plan_items() {
        let tree: PlanTree<ResourceParams> = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                PlanTree::Leaf {
                    meta: PlanMeta::default(),
                    node: ResourceParams::Apt(AptParams::Package {
                        package: "a".into(),
                    }),
                },
                PlanTree::Branch {
                    meta: PlanMeta::default(),
                    children: vec![
                        PlanTree::Leaf {
                            meta: PlanMeta::default(),
                            node: ResourceParams::Apt(AptParams::Package {
                                package: "b".into(),
                            }),
                        },
                        PlanTree::Leaf {
                            meta: PlanMeta::default(),
                            node: ResourceParams::Apt(AptParams::Package {
                                package: "c".into(),
                            }),
                        },
                    ],
                },
            ],
        };
        let update = AppUpdate::ResourceParams {
            resource_params: tree,
        };
        let line = digest(&update, &AppView::default()).unwrap();
        assert_eq!(line, "parsed plan: 3 items");
    }

    #[test]
    fn scrub_strips_csi_sequences_and_cr() {
        // Colour and cursor sequences disappear; the plain text survives.
        assert_eq!(
            scrub_for_log(b"\x1b[31mred\x1b[0m \x1b[Hhome\rover"),
            "red homeover",
        );
    }

    #[test]
    fn scrub_truncates_long_lines() {
        let huge: Vec<u8> = (0..(SCRUB_MAX_LEN + 50)).map(|_| b'x').collect();
        let scrubbed = scrub_for_log(&huge);
        assert_eq!(scrubbed.chars().count(), SCRUB_MAX_LEN + 1); // + ellipsis
        assert!(scrubbed.ends_with('…'));
    }

    #[test]
    fn scrub_passes_non_utf8_through_as_replacement_char() {
        // The lossy decode replaces `\xff` with U+FFFD; the scrub leaves
        // it in place because the replacement is a normal character.
        let scrubbed = scrub_for_log(b"a\xffb");
        assert!(scrubbed.starts_with('a'));
        assert!(scrubbed.ends_with('b'));
    }
}
