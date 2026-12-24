//! Plain-log fallback for when ratatui is not appropriate (non-TTY stdout,
//! or `--no-tui` set on the CLI). Folds the same `AppUpdate` stream into the
//! same [`AppView`] as the ratatui mode, but emits a one-line digest per
//! event to the parent process's stderr instead of drawing.
//!
//! All output goes to stderr. Stdout is left empty: under `--json` it is
//! the worker's stream, which [`super::pass_through`] passes on with no
//! digest.

use std::future::Future;
use std::io::Write;
use std::pin::Pin;

use lusid_apply::{Gone, reader_gone};
use lusid_apply_stdio::{
    AbortedAt, Answer, AppUpdate, AppView, AtomAnswer, Carried, CarriedOn, ChangeKind, ChangeSet,
    Covered, EpochAsk, EpochSummary, FiredHandler, LeafState, ListedRun, OutputStream, Phase,
    RecordNotRead, RunEnding, RunErrorKind, RunKind, RunName, Side, StreamError, StreamReader,
    ToldBy, VersionLists,
};
use lusid_plan::{PlanPath, SelectionName};
use lusid_render::Render;
use lusid_resource::AtomKey;
use lusid_tree::Tree;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};

use super::{TuiError, kind_word, placed};
use crate::worker::WorkerFailure;

/// Drive plain-log mode. Same signature shape as [`super::tui`]: reads the
/// worker's stream from `stdout`, raw stderr lines from `stderr`, races the
/// `wait` future. Returns when the child exits and both streams drain, with
/// the worker's failure if it failed, and else with the reader's refusal of
/// a stream that ended with no final event. A stream that is refused while
/// it is read ends the run at once. Either refusal is a line of the digest
/// too, which starts with `run failed: `.
///
/// `stdin` mirrors [`super::tui`]'s parameter; plain mode has no interactive
/// confirm so it never writes acks. `label` is what the renderer calls the
/// run (`Job::label`), which the log reads the machine off where it says
/// how to attach to the run ([`waits_for_the_password_line`]).
pub async fn plain<Stdin, Stdout, Stderr, Wait, WaitError>(
    label: &str,
    stdin: Stdin,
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
    let gone = reader_gone(std::io::stderr());
    plain_log(
        label,
        stdin,
        stdout,
        stderr,
        wait,
        StreamOf::LiveRun,
        &mut None,
        gone,
    )
    .await
}

/// As [`plain`], over the record of a run, which a worker in its reading
/// mode writes on `stdout`, and where it follows the run, each line as the
/// run writes it. `shown` is set to how the run ended, which the final
/// event says, as soon as the digest has printed that event's line.
///
/// A record that ends with no final event is no failed read. Where the
/// worker that read it ended cleanly, the digest then ends with
/// [`NOT_ENDED_LINE`] and `shown` is left as `None`. Where that worker
/// failed, nothing says how the run ended, and its failure is returned.
pub async fn plain_of_record<Stdin, Stdout, Stderr, Wait, WaitError>(
    label: &str,
    stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
    shown: &mut Option<RunEnding>,
) -> Result<(), TuiError>
where
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Wait: Future<Output = Result<(), WaitError>>,
    WaitError: Into<TuiError>,
{
    let gone = reader_gone(std::io::stderr());
    let stream_of = StreamOf::Record;
    plain_log(label, stdin, stdout, stderr, wait, stream_of, shown, gone).await
}

/// Write `line` as the plain log's next line, on stderr. A stderr that
/// does not take it is a reader that has gone, and ends the log with
/// [`TuiError::PassStderr`]: `eprintln!` would panic there, and take
/// `lusid` down with a panic's code while its run goes on.
fn say(line: impl std::fmt::Display) -> Result<(), TuiError> {
    writeln!(std::io::stderr(), "{line}").map_err(TuiError::PassStderr)
}

/// What the plain log reads: the stream of a run as it runs, or the record
/// of one, read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamOf {
    LiveRun,
    Record,
}

/// The digest's last line for a record that holds no final event, read to
/// its end by a worker that followed its run: the run is over, since the
/// worker returned, and did not end.
pub(super) const NOT_ENDED_LINE: &str = "run did not end: its record holds no final event";

/// `shown` is set to how the run ended, as its final event said, once that
/// event's line is printed, and is left as it was for a stream that holds
/// none.
///
/// `gone` resolves once the log's reader has gone. Where it does before
/// the final event's line is printed, the log ends as on a line that
/// stderr does not take, with no line to write: a run may have none for as
/// long as a command takes.
#[allow(clippy::too_many_arguments)]
async fn plain_log<Stdin, Stdout, Stderr, Wait, WaitError>(
    label: &str,
    _stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
    stream_of: StreamOf,
    shown: &mut Option<RunEnding>,
    mut gone: Gone,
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

        // unbiased: a reader that has gone ends the log the same way
        // whichever arm finds it, this one or a line that stderr does not
        // take, and the other arms each go on to the next turn.
        tokio::select! {
            result = &mut wait, if outcome.is_none() => {
                outcome = Some(result.map_err(Into::into));
            }

            error = &mut gone, if reader.ending().is_none() => {
                return Err(TuiError::PassStderr(error));
            }

            line = stdout_lines.next_line(), if !stdout_done => {
                match line {
                    Ok(Some(line)) => {
                        // A record that does not read says nothing of how
                        // its run ended, so only a live run's refusal is
                        // a line that says the run failed.
                        let read = reader.read(line.as_bytes()).inspect_err(|refusal| {
                            if stream_of == StreamOf::LiveRun {
                                // The refusal is what ends the run here,
                                // whatever becomes of its line.
                                let _ = say(refusal_line(refusal));
                            }
                        })?;
                        if let Some(sequenced) = read {
                            let gives_up = sequenced.gives_up_at();
                            let update = sequenced.event;
                            // The digest is computed against pre-fold state.
                            // Every event whose digest references a leaf
                            // label only needs its `resource` field, which the
                            // fold never rewrites, so pre-fold is equivalent
                            // and avoids cloning the update.
                            if let Some(text) = digest(&update, &app) {
                                say(text)?;
                            }
                            // Of a live run alone: a record may be of a
                            // run that is long over.
                            if stream_of == StreamOf::LiveRun
                                && let Some(waits) =
                                    waits_for_the_password_line(&update, gives_up, label, &app)
                            {
                                say(waits)?;
                            }
                            if let Some(ending) = reader.ending() {
                                *shown = Some(ending.clone());
                            }
                            app = app.update(update)?;
                        }
                    }
                    Ok(None) => {
                        stdout_done = true;
                        // What a stream with no final event means waits on
                        // how its worker ended, below.
                        stream_end = reader.end();
                    }
                    Err(err) => return Err(err.into()),
                }
            }

            line = stderr_lines.next_line(), if !stderr_done => {
                match line {
                    Ok(Some(line)) => {
                        if !line.trim().is_empty() {
                            say(line)?;
                        }
                    }
                    Ok(None) => stderr_done = true,
                    Err(err) => return Err(err.into()),
                }
            }
        }
    }

    // A stream with no final event has no line of its own for what its
    // run leaves owed, so it is said after the line that says the run
    // did not end.
    if stream_of == StreamOf::LiveRun
        && let Some(outcome) = &outcome
        && let Some(line) = cut_stream_line(&stream_end, outcome)
    {
        say(line)?;
        if let Some(owed) = left_owed_line(&app) {
            say(owed)?;
        }
    }
    // The worker's own failure comes first: it holds the exit code, and a
    // worker that failed is why its stream has no final event.
    match (outcome, stream_end, stream_of) {
        (None, _, _) => Ok(()),
        (Some(Err(failure)), _, _) => Err(failure),
        // The worker read the record to its run's end, and it holds no
        // final event: the run did not end.
        (Some(Ok(())), Err(StreamError::NoFinalEvent), StreamOf::Record) => {
            say(NOT_ENDED_LINE)?;
            left_owed_line(&app).map_or(Ok(()), say)
        }
        (Some(Ok(())), stream_end, _) => Ok(stream_end?),
    }
}

/// Render one [`AppUpdate`] into its digest: one line, except for three
/// events. The final event has a line more ahead of its own where the run
/// failed on a probe, whose atom is reported failed first, and a line
/// more after it where the run leaves a handler owed
/// ([`left_owed_line`]). A preview's change set has a line more for each
/// change and each handler. The change of an atom of which the
/// run leaves something has a line more for what is left. `None` for
/// events the plain log intentionally suppresses
/// (`ResourcesStart`/`ResourcesComplete` only bracket the single tree event,
/// `StreamVersion` is the reader's to check, and `RunStarted` says what the
/// run is, which the `[selection]` line and the final event's line read
/// from the view).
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
        | AppUpdate::RunStarted(_)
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
        AppUpdate::RunCovers { covered } => Some(format!("[selection] {}", covers(covered, app))),
        AppUpdate::RunLeaves { side, atoms } => {
            Some(format!("[side] {}", leaves(*side, atoms, app)))
        }
        AppUpdate::ResourceStatesNodeStart { atom } => {
            Some(format!("[probe] {}", atom_name(app, atom)))
        }
        AppUpdate::ResourceStatesNodeComplete { atom, state } => Some(format!(
            "[probed] {}: {}",
            atom_name(app, atom),
            state.render().to_plain_string()
        )),
        // An atom of which the run leaves something is not as wanted,
        // so its line never says `[ok]`: it says what is left, after the
        // change where there is one.
        AppUpdate::ResourceChangesNode { atom, change } => {
            let name = atom_name(app, atom);
            let left = app.left_offline_of_atom(atom);
            match (change, left) {
                (None, None) => Some(format!("[ok] {name}: no change")),
                (None, Some(left)) => Some(format!("[left] {name}: no change, {left}")),
                (Some(change), left) => {
                    let change = format!("[change] {name}: {}", change.render().to_plain_string());
                    Some(match left {
                        None => change,
                        Some(left) => format!("{change}\n[left] {name}: {left}"),
                    })
                }
            }
        }
        // What is left is said on the line of the atom's change, which
        // comes next.
        AppUpdate::ResourceLeftOffline { .. } => None,
        AppUpdate::OperationsLeftOffline {
            resource_epoch,
            operations,
        } => Some(format!(
            "[left] resource {} phase on-change: {}",
            resource_epoch + 1,
            left_offline_words(operations)
        )),
        AppUpdate::HandlersOwed { items } => Some(format!("[owed] {}", on_change_of(items))),
        AppUpdate::HandlersSettled { items } => Some(format!("[settled] {}", on_change_of(items))),
        AppUpdate::HandlersCarriedIn {
            items,
            of_other_plans,
            not_read,
        } => carried_in_lines(items, of_other_plans, not_read.as_ref()),
        AppUpdate::SetNamesAnotherPlan(another) => Some(format!("[set] {}", another.words())),
        // The list itself is the record's. The log counts its packages,
        // and at the list after names each package that moved.
        AppUpdate::VersionList(list) => {
            let held = app.version_lists.get(&list.manager);
            let lines = VersionLists::fold(held, list).words(list.manager);
            let lines: Vec<String> = lines
                .iter()
                .map(|line| format!("[versions] {line}"))
                .collect();
            Some(lines.join("\n"))
        }
        // The lock itself is its starter's to write, and to name: the
        // line says that it was read, and how much it could not pin.
        AppUpdate::LockWritten(written) => Some(format!(
            "[lock] the machine's lock was read off the machine: {} source(s) at no instant, \
             {} package(s) it does not hold",
            written.no_instant.len(),
            written.in_no_index.len()
        )),
        // A line for what is forgotten, one for what waits and one for
        // what another set holds, or one for a machine with no set.
        AppUpdate::SetHoldsUnnamed(unnamed) => {
            let lines: Vec<String> = unnamed
                .words()
                .iter()
                .map(|l| format!("[set] {l}"))
                .collect();
            (!lines.is_empty()).then(|| lines.join("\n"))
        }
        // What came of one removal: its key is of no atom of the tree.
        AppUpdate::Removal(removal) => Some(format!("[removal] {}", removal.words())),
        AppUpdate::HandlersDropped { items } => {
            let items: Vec<String> = items
                .iter()
                .map(|dropped| format!("{} ({})", dropped.item, dropped.why.words()))
                .collect();
            Some(format!(
                "[dropped] the on_change of {}: owed no longer",
                items.join(", ")
            ))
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
                // Of no resource epoch: ahead of the first.
                Phase::Removal => {
                    return Some(format!(
                        "[epoch] #{epoch_index} (removal, before the first resource epoch): {} \
                         operation(s)",
                        operations.len()
                    ));
                }
            };
            // The resource epoch is counted from 1, as on every line of
            // the log that gives one. `#{epoch_index}` is a name, as
            // `op 0.1` is, and stays as the stream gives it.
            Some(format!(
                "[epoch] #{epoch_index} (resource {} phase {phase_tag}): {} operation(s)",
                resource_epoch + 1,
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
        AppUpdate::OperationApplyOutputCut {
            index: (e, o),
            stream,
        } => Some(format!("[op {e}.{o} cut] {}", output_cut_words(*stream))),
        AppUpdate::OperationApplyOutputLeftOut {
            index: (e, o),
            stream,
            chunks,
            bytes,
        } => Some(format!(
            "[op {e}.{o} left out] {}",
            output_left_out_words(*stream, *chunks, *bytes)
        )),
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
        // This log answers no ask. Under `--yes` the worker answers its
        // own, and else the run ends at the ask as one that needs approval,
        // unless a front end that answers has attached to it. So an
        // `EpochReady` here is surfaced as a one-liner, and nothing more.
        AppUpdate::EpochReady { summary, .. } if summary.ask == EpochAsk::Removals => {
            let shown: Vec<String> = summary
                .change_labels
                .iter()
                .map(|label| format!("{}: {}", label.atom, label.summary))
                .collect();
            // The list is whole: the removals' ask is never cut.
            Some(format!(
                "[removals ready] {} of {} thing(s) the description stopped naming are there \
                 to remove: {}",
                summary.atoms_changed,
                summary.atoms_total,
                shown.join("; "),
            ))
        }
        AppUpdate::EpochReady {
            resource_epoch,
            summary,
            ..
        } => Some(format!(
            "[epoch {} ready] {} atom(s), {} changed, {} handler(s) pending{}",
            resource_epoch + 1,
            summary.atoms_total,
            summary.atoms_changed,
            summary.handlers.len(),
            owed_of(&summary.handlers),
        )),
        // This log gives no password. The line after this one says what
        // the run does then ([`waits_for_the_password_line`]).
        AppUpdate::SudoAsks {
            prompt,
            after_wrong_password: false,
            ..
        } => Some(format!("[sudo asks] for a password: {prompt}")),
        AppUpdate::SudoAsks {
            prompt,
            after_wrong_password: true,
            ..
        } => Some(format!(
            "[sudo asks] again, the password it was given was wrong: {prompt}"
        )),
        AppUpdate::UnknownsAppliedOffline {
            resource_epoch,
            summary,
        } => Some(format!(
            "[unapproved] resource {}: {}",
            resource_epoch + 1,
            applied_offline_words(summary)
        )),
        AppUpdate::RunToldToStop { by } => Some(told_to_stop_line(*by)),
        AppUpdate::ChangeSet(change_set) => Some(change_set_lines(change_set, app)),
        AppUpdate::RunEnded(ending) => {
            let line = ending_line(ending, app);
            let line = match failed_probe_line(ending, app) {
                Some(failed) => format!("{failed}\n{line}"),
                None => line,
            };
            // The final event settles nothing, so the view before it
            // holds what the run leaves owed.
            Some(match left_owed_line(app) {
                Some(owed) => format!("{line}\n{owed}"),
                None => line,
            })
        }
    }
}

/// The command that attaches a terminal to the run `run` of `machine`:
/// the machine as `lusid runs` is handed it, its id, with ` --dev` after
/// it for its dev VM. On a terminal that command draws the terminal UI
/// over the run, which answers an ask that stands.
pub(crate) fn attach_command(machine: &str, run: &RunName) -> String {
    format!("lusid runs {machine} {run}")
}

/// The plain log's second line for the password's ask `update`, and `None`
/// for every other event: that the run waits for a person, for how long
/// and until when, and the command that attaches. `gives_up` is when the
/// ask gives up, by the clock of the run's machine
/// (`Sequenced::gives_up_at`). It is said once in a run, at the first
/// ask: an ask that follows a wrong password is one a front end answered.
///
/// `label` is the run's, as `Job::label` makes it: what the run does,
/// then the machine as `lusid runs` is handed it. `app` is the view
/// before the event, which holds the run's name, since a run names itself
/// ahead of every ask.
///
/// Note(cc): the label of a build into a root holds its `--root` too,
/// which `lusid runs` does not take. A worker in a root is root, so its
/// `sudo` never asks. Trigger: a way in whose label is no machine as
/// `lusid runs` takes it and whose worker can meet a `sudo` that asks.
fn waits_for_the_password_line(
    update: &AppUpdate,
    gives_up: Option<impl std::fmt::Display>,
    label: &str,
    app: &AppView,
) -> Option<String> {
    let AppUpdate::SudoAsks {
        after_wrong_password: false,
        ..
    } = update
    else {
        return None;
    };
    let run = &app.started.as_ref()?.run;
    let machine = label.split_once(' ').map_or(label, |(_, machine)| machine);
    let until = gives_up.map_or_else(String::new, |at| format!(", until {at:.0},"));
    Some(format!(
        "[sudo asks] this log gives no password: the run waits {}{until} for a person to give \
         it at a terminal, with `{}`, and then ends as one that needs approval",
        lusid_apply_stdio::ask_limit_words(),
        attach_command(machine, run),
    ))
}

/// The line that says a run was told to stop, and by what. It says
/// nothing of how the run ends, which the run's last line does.
fn told_to_stop_line(by: ToldBy) -> String {
    format!(
        "[told to stop] by {}: the run starts nothing more once what it has out has ended",
        by.words()
    )
}

/// The handlers of `items`, as the lines that say they are owed or settled
/// name them: each item by its path.
fn on_change_of(items: &[PlanPath]) -> String {
    let items: Vec<String> = items.iter().map(PlanPath::to_string).collect();
    format!("the on_change of {}", items.join(", "))
}

/// What ends the line of an ask that shows handlers the run carried in,
/// and nothing for any other ask: each such item, with the run that left
/// its handlers owed.
fn owed_of(handlers: &[FiredHandler]) -> String {
    let owed: Vec<String> = handlers
        .iter()
        .filter_map(|handler| Some(left_by(&handler.item, handler.owed.as_ref()?)))
        .collect();
    if owed.is_empty() {
        return String::new();
    }
    format!(", owed: the on_change of {}", owed.join(", "))
}

/// An item whose handlers the run `run` left owed, as a line names it.
pub(crate) fn left_by(item: &PlanPath, run: &RunName) -> String {
    format!("{item} (left owed by the run {run})")
}

/// The lines for what an apply carried in: one that names each item of
/// its own plan file and each it carries on for another, with the run
/// that left it owed, and one for a record it could not read. An apply
/// that carried nothing in, and read what it looked for, has no line.
fn carried_in_lines(
    items: &[Carried],
    of_other_plans: &[CarriedOn],
    not_read: Option<&RecordNotRead>,
) -> Option<String> {
    let mut lines = Vec::new();
    if let Some(RecordNotRead { run, why }) = not_read {
        lines.push(format!(
            "[not read] the record of the run {run}, for what it left owed: {why}. \
             Nothing is carried in from it, and what it left owed is forgotten"
        ));
    }
    let own = items
        .iter()
        .map(|carried| left_by(&carried.item, &carried.run));
    let others = of_other_plans.iter().map(|carried| {
        format!(
            "{} of the plan file {}",
            left_by(&carried.item, &carried.run),
            carried.plan
        )
    });
    let carried: Vec<String> = own.chain(others).collect();
    if !carried.is_empty() {
        lines.push(format!(
            "[carried in] the on_change of {}",
            carried.join(", ")
        ));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The line that says which handlers a run leaves owed, as `app` holds
/// them once the run's last event is folded: the run carried each item
/// in, or was to make a change of it, and ended before every operation
/// of the item's `on_change` had ended well. `None` for a run that leaves
/// none.
///
/// It is the log's last line of the run, after the final event's or the
/// line that says the stream holds none, and starts with no `run `: the
/// final event's line alone does ([`ending_line`]).
fn left_owed_line(app: &AppView) -> Option<String> {
    (!app.owed.is_empty()).then(|| format!("[left owed] {}", on_change_of(&app.owed)))
}

/// The lines for a preview's change set, its last word before the final
/// event, and what a person reads a preview for.
///
/// The first line holds the digest and the counts, with the count of the
/// atoms that are unknown where there is one. Then each atom that would
/// change has a `[would change]` line, in the order of the keys: the
/// atom as every line names one, the kind of the change, `follows a change`
/// where the atom would be probed again after a change of this plan's, and
/// the change as its `[change]` line gave it. An atom that is unknown has
/// an `[unknown]` line among them, at its key's place, which names what
/// the atom waits on. An atom whose probe failed has a `[failed]` line
/// there, with the probe's message. Then each plan item
/// whose `on_change` handlers would fire has a `[would fire]` line: the
/// item's path, its operations as the plan declares them, and the atoms
/// whose change fires them, each named as every line names one. Handlers
/// an apply before left owed are shown as owed: the line names the run
/// that left them, and the atoms they would run for.
///
/// A preview says what an apply would leave of an atom, on a machine
/// that is not booted and of an upgrade item on any machine: the atom
/// has a `[would leave]` line after its own, or by itself where it would
/// not change. On a machine that is not booted a `[would fire]` line
/// says which of its operations are nothing to do there.
///
/// The change set of a selection counts the atoms it covers. What that
/// part is, the run's `[selection]` line said before its first probe
/// ([`covers`]). `pulled in` here marks the line of each atom that no name
/// names, which is covered because a selected atom requires it, and such
/// an atom that would not change has a `[pulled in]` line, at its key's
/// place.
///
/// Last, each thing lusid made that an apply would remove has a
/// `[would remove]` line: its key, where the plan last declared it, the
/// kind of the change and the change. Its key is of no atom of the plan.
fn change_set_lines(change_set: &ChangeSet, app: &AppView) -> String {
    let mut lines = vec![format!(
        "[change set] {}: {}",
        change_set.digest(),
        counts(change_set)
    )];
    for answer in change_set.answers() {
        let (kind, change) = match &answer.answer {
            Answer::NoChange {} => {
                if answer.pulled_in {
                    lines.push(format!(
                        "[pulled in] {}: would not change",
                        atom_name(app, &answer.atom),
                    ));
                }
                lines.extend(would_leave_line(answer, app));
                continue;
            }
            Answer::Change { kind, change } => (kind, change),
            Answer::Unknown { waits_on } => {
                let pulled_in = if answer.pulled_in { "pulled in, " } else { "" };
                lines.push(format!(
                    "[unknown] {}: {pulled_in}cannot be answered for until what it requires is applied or probed{}",
                    atom_name(app, &answer.atom),
                    waits_on_words(waits_on),
                ));
                continue;
            }
            Answer::Failed { error } => {
                let pulled_in = if answer.pulled_in { "pulled in, " } else { "" };
                lines.push(format!(
                    "[failed] {}: {pulled_in}{error}",
                    atom_name(app, &answer.atom),
                ));
                continue;
            }
        };
        let kind = kind_of_change(*kind);
        let follows = if answer.follows_a_change {
            ", follows a change"
        } else {
            ""
        };
        let pulled_in = if answer.pulled_in { ", pulled in" } else { "" };
        lines.push(format!(
            "[would change] {}: {kind}{follows}{pulled_in}: {}",
            atom_name(app, &answer.atom),
            change.render().to_plain_string()
        ));
        lines.extend(would_leave_line(answer, app));
    }
    for handler in change_set.handlers() {
        let atoms: Vec<String> = handler
            .atoms
            .iter()
            .map(|atom| atom_name(app, atom))
            .collect();
        let fired_by = match &handler.owed {
            Some(run) => format!("left owed by the run {run}, for"),
            None => "on a change of".to_owned(),
        };
        lines.push(format!(
            "[would fire] {}: {}, {fired_by} {}{}",
            handler.item,
            operations_of(handler),
            atoms.join(", "),
            left_offline_of(handler)
        ));
    }
    for removed in change_set.removals() {
        lines.push(format!(
            "[would remove] {} ({}): {}: {}",
            removed.key,
            paths_of(&removed.paths),
            kind_of_change(removed.kind),
            removed.change.render().to_plain_string()
        ));
    }
    lines.join("\n")
}

/// What an unknown atom waits on, as its `[unknown]` line and its row of
/// the terminal UI end: the keys of `waits_on`, and nothing where there
/// is none.
pub(super) fn waits_on_words(waits_on: &[AtomKey]) -> String {
    if waits_on.is_empty() {
        return String::new();
    }
    let keys: Vec<String> = waits_on.iter().map(AtomKey::to_string).collect();
    format!(": waits on {}", keys.join(", "))
}

/// The paths of the plan items that declared a thing, as a line lists
/// them.
pub(super) fn paths_of(paths: &[PlanPath]) -> String {
    let paths: Vec<String> = paths.iter().map(PlanPath::to_string).collect();
    paths.join(", ")
}

/// What a change set found, as its `[change set]` line counts it after the
/// digest, and as the terminal UI and the ask of the MCP server's apply
/// tool do: how many of the atoms it covers would change, how many are
/// unknown where one is, how many have a probe that failed where one
/// has, how many plan items would run their handlers, and how many things
/// lusid made would be removed where one would.
pub(crate) fn counts(change_set: &ChangeSet) -> String {
    let unknown = match (change_set.count_unknown(), change_set.count_failed()) {
        (0, 0) => String::new(),
        (n, 0) => format!(" {n} unknown,"),
        (0, failed) => format!(" {failed} with a failed probe,"),
        (n, failed) => format!(" {n} unknown, {failed} with a failed probe,"),
    };
    let removed = match change_set.removals().len() {
        0 => String::new(),
        n => format!(", {n} thing(s) lusid made would be removed"),
    };
    format!(
        "{} of {} atom(s) would change,{unknown} {} handler(s) would fire{removed}",
        change_set.count_changes(),
        change_set.answers().len(),
        change_set.handlers().len(),
    )
}

/// How many plan items a change set holds the handlers of as owed.
pub(crate) fn owed_handlers(change_set: &ChangeSet) -> usize {
    let handlers = change_set.handlers().iter();
    handlers.filter(|handler| handler.owed.is_some()).count()
}

/// What a run of a part of the plan covers, as its `[selection]` line
/// says it. A run says which atoms it covers, `covered`, before its first
/// probe, an apply as a preview does, and the names of its selection as it
/// begins, which `app` holds. So the line stands in the log of a run that
/// fails later, and no atom that is left out has a line after it.
fn covers(covered: &[Covered], app: &AppView) -> String {
    let names = match &app.started {
        Some(start) => names_of(&start.selection),
        // The worker says what a run is before it reads the plan, so a
        // stream with no such line is not one it wrote, and the line says
        // what it lacks.
        None => "names not given".to_owned(),
    };
    let pulled_in = covered.iter().filter(|entry| entry.pulled_in).count();
    part_covered(&names, covered.len(), pulled_in, app)
}

/// What a run told a side leaves, as its `[side]` line says it: the side
/// it applies, how many atoms it leaves to the other, and how many atoms
/// the plan has. A run says so before its first probe, an apply as a
/// preview does, and where it leaves nothing too. No atom that is left
/// has a line after it.
fn leaves(side: Side, left: &[AtomKey], app: &AppView) -> String {
    let of_the_plan = match &app.resources {
        Some(tree) => format!(", of the plan's {}", tree.leaves().count()),
        None => String::new(),
    };
    format!(
        "{}: {} atom(s) left to {}{of_the_plan}",
        side.words(),
        left.len(),
        side.other().words(),
    )
}

/// The names of a selection, as a `[selection]` line lists them.
fn names_of(selection: &[SelectionName]) -> String {
    let names: Vec<String> = selection.iter().map(SelectionName::to_string).collect();
    names.join(", ")
}

/// What the change set of a selection covers, in the words of the plain
/// log's `[selection]` line, for the terminal UI's pane of a change set.
/// `None` for a change set of the whole plan.
pub(super) fn change_set_covers(change_set: &ChangeSet, app: &AppView) -> Option<String> {
    let selection = change_set.selection();
    if selection.is_empty() {
        return None;
    }
    let answers = change_set.answers();
    let pulled_in = answers.iter().filter(|answer| answer.pulled_in).count();
    let names = names_of(selection);
    Some(part_covered(&names, answers.len(), pulled_in, app))
}

/// A part of the plan in words: `names`, the names of the selection, how
/// many atoms they name, how many more were pulled in, and how many atoms
/// the plan has. `covered` counts every atom of the part, `pulled_in`
/// among them.
fn part_covered(names: &str, covered: usize, pulled_in: usize, app: &AppView) -> String {
    let of_the_plan = match &app.resources {
        Some(tree) => format!(", of the plan's {}", tree.leaves().count()),
        None => String::new(),
    };
    format!(
        "{names}: {} atom(s) selected and {pulled_in} pulled in{of_the_plan}",
        covered - pulled_in,
    )
}

/// The kind of a change in a word, as a `[would change]` line, the
/// terminal UI and the ask of the MCP server's apply tool give it.
pub(crate) fn kind_of_change(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "added",
        ChangeKind::Removed => "removed",
        ChangeKind::Modified => "modified",
    }
}

/// The operations a handler that would fire would run, as the plan
/// declares them, as a `[would fire]` line and the terminal UI give them.
/// A handler whose operations are all nothing to do on a machine that is
/// not booted would run none.
pub(super) fn operations_of(handler: &FiredHandler) -> String {
    let operations: Vec<String> = handler
        .runs()
        .map(|operation| operation.render().to_plain_string())
        .collect();
    if operations.is_empty() {
        return "no operation".to_owned();
    }
    operations.join(", ")
}

/// What ends the line of a handler that would fire, where some of its
/// operations are nothing to do on a machine that is not booted, and
/// nothing for any other handler.
pub(super) fn left_offline_of(handler: &FiredHandler) -> String {
    if handler.left_offline.is_empty() {
        return String::new();
    }
    format!("; {}", left_offline_words(&handler.left_offline))
}

/// What a run says of the `on_change` operations it starts none of, since
/// its machine is not booted, as the plain log and the terminal UI give
/// it. Generic because `lusid-operation` is only a dev-dep here, so the
/// caller passes the inferred type.
pub(super) fn left_offline_words<T: Render>(operations: &[T]) -> String {
    let operations: Vec<String> = operations
        .iter()
        .map(|operation| operation.render().to_plain_string())
        .collect();
    format!(
        "nothing to do on a machine that is not booted: {}",
        operations.join(", ")
    )
}

/// What a run says of the changes it applies with no approval, since its
/// machine is not booted and its preview could not know them, as the plain
/// log and the terminal UI give it: each atom by its key, then each item
/// whose handlers those changes fire.
pub(super) fn applied_offline_words(summary: &EpochSummary) -> String {
    let mut atoms: Vec<String> = summary
        .change_labels
        .iter()
        .map(|label| label.atom.to_string())
        .collect();
    if summary.truncated_count > 0 {
        atoms.push(format!("{} more", summary.truncated_count));
    }
    let fires = if summary.handlers.is_empty() {
        String::new()
    } else {
        let items: Vec<String> = summary
            .handlers
            .iter()
            .map(|handler| handler.item.to_string())
            .collect();
        format!(", and the `on_change` of {}", items.join(", "))
    };
    format!(
        "applies with no approval, since the machine is not booted: \
         {} change(s) the preview could not know, of {}{fires}",
        summary.atoms_changed,
        atoms.join(", ")
    )
}

/// The `[would leave]` line of an atom a preview's change set says an
/// apply would leave something of, and none for any other atom.
fn would_leave_line(answer: &AtomAnswer, app: &AppView) -> Option<String> {
    let left = answer.left_offline.as_ref()?;
    Some(format!(
        "[would leave] {}: {left}",
        atom_name(app, &answer.atom)
    ))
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
/// A preview that succeeded says what it found, from its change set: its
/// run changed nothing, which is all its final event says. Where an atom
/// is unknown, the line counts those too. Where no atom would change and
/// a handler is left owed, an apply has something to do, and the line
/// says so. Where an apply would remove a thing lusid made, the line
/// counts those after the rest.
///
/// A failed operation names its atoms as a `[failed]` line does, by key
/// and label, and so does a failed probe its one atom. A plan error says
/// where it is, as `<file>:<line>:<column>`, or its file alone where it has
/// no span.
fn ending_line(ending: &RunEnding, app: &AppView) -> String {
    match ending {
        RunEnding::Succeeded { had_changes } => match &app.change_set {
            Some(change_set) => {
                let atoms = (change_set.count_changes(), change_set.count_unknown());
                let removed = change_set.removals().len();
                let found = match atoms {
                    (0, 0) => match owed_handlers(change_set) {
                        0 if removed == 0 => "nothing would change".to_string(),
                        0 => "no atom would change".to_string(),
                        owed => {
                            format!("no atom would change, {owed} handler(s) left owed would fire")
                        }
                    },
                    (n, 0) => format!("{n} atom(s) would change"),
                    (n, unknown) => format!("{n} atom(s) would change, {unknown} unknown"),
                };
                match removed {
                    0 => format!("run succeeded: {found}"),
                    n => format!("run succeeded: {found}, {n} thing(s) would be removed"),
                }
            }
            None => {
                let n = count_changed_leaves(app);
                // Producer is authoritative on the boolean; the count is a
                // hint. When the count is 0 but `had_changes` is true (e.g.
                // an event got dropped), surface the boolean rather than
                // misreporting zero.
                if *had_changes && n > 0 {
                    format!("run succeeded: {n} change(s)")
                } else if *had_changes {
                    "run succeeded: changes applied".to_string()
                } else if app.is_parse() {
                    // A parse probes nothing, so it cannot say that
                    // nothing would change.
                    "run succeeded: the plan was read, and no machine was probed".to_string()
                } else {
                    "run succeeded: no changes".to_string()
                }
            }
        },
        // The removals are of no epoch: they come before the first.
        RunEnding::Aborted {
            at: AbortedAt::Removals,
            by,
            ..
        } => format!(
            "run aborted in the removals of what the description stopped naming, before the \
             first epoch: {}",
            by.words()
        ),
        RunEnding::NeedsApproval {
            ask: ask @ EpochAsk::Removals,
            differences,
            ..
        } => format!(
            "run needs approval before the first epoch: {}",
            ask.unanswered(differences)
        ),
        RunEnding::Aborted {
            resource_epoch,
            at,
            by,
        } => format!(
            "run aborted at epoch {}, {}: {}",
            resource_epoch + 1,
            at.words(),
            by.words()
        ),
        RunEnding::NeedsApproval {
            resource_epoch,
            ask,
            differences,
        } => format!(
            "run needs approval at epoch {}: {}",
            resource_epoch + 1,
            ask.unanswered(differences)
        ),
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

/// How a listing says a run ended, in the words the digest ends a run
/// with: `succeeded`, `failed (<kind>)`, `aborted at epoch <n>` and `needs
/// approval at epoch <n>`, each as [`ending_line`] begins it after `run `.
/// Where in its epoch an aborted run stood, and what stopped it, are the
/// digest's and the record's to say. An apply that succeeded says whether
/// it changed anything, which a listing reads from the final event alone,
/// with no count. A record with no final event is a run `in flight` where
/// its worker still holds the record, and else one that `did not end`: it
/// was killed, its machine went down while it ran, or it could not write
/// its record to the end. A record that does not read says why.
pub(crate) fn listed_ending(run: &ListedRun) -> String {
    if let Some(why) = &run.unread {
        return format!("unread: {why}");
    }
    let Some(ended) = &run.ended else {
        return if run.in_flight {
            "in flight".to_owned()
        } else {
            "did not end".to_owned()
        };
    };
    match &ended.ending {
        RunEnding::Succeeded { had_changes } => match (run.run.kind(), had_changes) {
            (RunKind::Apply, true) => "succeeded: changes applied".to_owned(),
            (RunKind::Apply, false) => "succeeded: no changes".to_owned(),
            (RunKind::Parse | RunKind::Preview, _) => "succeeded".to_owned(),
        },
        RunEnding::Failed { error } => format!("failed ({})", kind_word(&error.kind)),
        RunEnding::Aborted { resource_epoch, .. } => {
            format!("aborted at epoch {}", resource_epoch + 1)
        }
        RunEnding::NeedsApproval { resource_epoch, .. } => {
            format!("needs approval at epoch {}", resource_epoch + 1)
        }
    }
}

/// The line for a stream the reader refused, at a line or at its end,
/// which says the run failed. A stream ends with no final event when the
/// worker could not write one, as when it is killed.
fn refusal_line(refusal: &StreamError) -> String {
    format!("run failed: {refusal}")
}

/// The log's line for a live run's stream that came to its end as
/// `stream_end` says, where its worker ended as `outcome` says: the line
/// of a failed run for a stream the reader refuses at its end, and `None`
/// for a whole stream.
///
/// `None` too where the worker's end was not reported
/// ([`WorkerFailure::NoStatus`]): the session to the run's machine closed,
/// which cuts the stream and says nothing of the run. It is no failed run,
/// and whoever started it says that it was left, and how the run goes is
/// not known there.
fn cut_stream_line(
    stream_end: &Result<(), StreamError>,
    outcome: &Result<(), TuiError>,
) -> Option<String> {
    let refusal = stream_end.as_ref().err()?;
    let end_not_reported = matches!(outcome, Err(TuiError::Worker(WorkerFailure::NoStatus)));
    (!end_not_reported).then(|| refusal_line(refusal))
}

/// The name of one of an operation's two outputs, as a person reads it.
fn output_name(stream: OutputStream) -> &'static str {
    match stream {
        OutputStream::Stdout => "stdout",
        OutputStream::Stderr => "stderr",
    }
}

/// What lusid says where the stream takes no more of an output as it
/// comes ([`AppUpdate::OperationApplyOutputCut`]), in the plain log and
/// in the TUI's pane of the operation.
pub(crate) fn output_cut_words(stream: OutputStream) -> String {
    format!(
        "{} past here is left out, but for its end, which comes when the operation ends",
        output_name(stream)
    )
}

/// What lusid says of how much of an output the stream left out
/// ([`AppUpdate::OperationApplyOutputLeftOut`]), ahead of the output's
/// end.
pub(crate) fn output_left_out_words(stream: OutputStream, chunks: u64, bytes: u64) -> String {
    let name = output_name(stream);
    if chunks == 0 {
        return format!("nothing of {name} was left out, and its end follows");
    }
    format!("{bytes} byte(s) of {name} were left out, in {chunks} chunk(s), and its end follows")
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
pub(crate) fn count_tree_leaves<N, M>(tree: &Tree<N, M>) -> usize {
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
        AbortedAt, AbortedBy, AppUpdate, AskToken, AtomAnswer, ChangeLabel, ChangeSet, Covered,
        Difference, Dropped, DroppedWhy, Ended, FiredHandler, PackageDifference, RunError, RunKind,
        RunName, RunStart, SourcePosition, SourceSpan, Unapproved,
    };
    use lusid_operation::Operation;
    use lusid_operation::operations::file::FilePath;
    use lusid_operation::operations::systemd::SystemdOperation;
    use lusid_plan::{Atom, PlanMeta, PlanTree};
    use lusid_resource::{
        Resource, ResourceChange, ResourceParams, ResourceState,
        apt::{AptChange, AptParams},
        file::{FileResource, FileState},
        group::GroupChange,
    };

    /// A reader that goes, once the test says so.
    fn gone_on(said: tokio::sync::oneshot::Receiver<()>) -> Gone {
        Gone::once(async move {
            let _ = said.await;
            std::io::ErrorKind::BrokenPipe.into()
        })
    }

    /// How long a log may take. Each ends at once, so only one that hangs
    /// meets it.
    const BUDGET: std::time::Duration = std::time::Duration::from_secs(300);

    /// The run has no line to write, and its worker does not end: nothing
    /// is written that could fail.
    #[tokio::test]
    async fn a_reader_that_goes_while_the_run_writes_nothing_ends_the_log_without_waiting_on_the_worker()
     {
        let never = Box::pin(std::future::pending::<Result<(), WorkerFailure>>());
        let (_worker_end, lusid_end) = tokio::io::duplex(64);
        let (say_gone, said) = tokio::sync::oneshot::channel();
        say_gone.send(()).unwrap();
        let mut shown = None;

        let log = plain_log(
            "apply web",
            tokio::io::sink(),
            lusid_end,
            tokio::io::empty(),
            never,
            StreamOf::LiveRun,
            &mut shown,
            gone_on(said),
        );
        let result = tokio::time::timeout(BUDGET, log)
            .await
            .expect("the log ended");

        assert!(
            matches!(&result, Err(TuiError::PassStderr(error)) if error.kind() == std::io::ErrorKind::BrokenPipe),
            "{result:?}"
        );
    }

    /// A reader that read the run's last line and went was told the run's
    /// end, and the run's end is then the worker's.
    #[tokio::test]
    async fn a_reader_that_goes_after_the_final_event_s_line_is_no_failure() {
        use tokio::io::AsyncWriteExt;

        // A pipe that holds one byte: a write returns only once the log
        // has read every byte before its last.
        let (mut worker_end, lusid_end) = tokio::io::duplex(1);
        let (say_gone, said) = tokio::sync::oneshot::channel();
        let mut shown = None;

        let log = plain_log(
            "apply web",
            tokio::io::sink(),
            lusid_end,
            tokio::io::empty(),
            Box::pin(async { Ok::<(), WorkerFailure>(()) }),
            StreamOf::LiveRun,
            &mut shown,
            gone_on(said),
        );
        let worker = async {
            // The blank line after the stream is the last byte, so the
            // final event is read by the time the write returns.
            let stream = format!("{}\n", crate::test_stream::clean_stream());
            worker_end.write_all(stream.as_bytes()).await.unwrap();
            say_gone.send(()).unwrap();
            // The log is polled with the reader gone and its stream open.
            tokio::task::yield_now().await;
            drop(worker_end);
        };
        let (result, ()) = tokio::time::timeout(BUDGET, async { tokio::join!(log, worker) })
            .await
            .expect("the log ended");

        result.expect("the worker ended cleanly");
        assert_eq!(shown, Some(RunEnding::Succeeded { had_changes: false }));
    }

    /// The key of the atom [`resource_leaf`] makes for `path`.
    fn key(path: &str) -> AtomKey {
        AtomKey::new("file", path)
    }

    #[test]
    fn a_listing_says_how_each_run_ended_in_the_digest_s_words() {
        let listed = |run: &str, ending: Option<RunEnding>| ListedRun {
            run: run.parse().expect("the test's name is one"),
            began: None,
            started: None,
            ended: ending.map(|ending| Ended {
                at: "2026-12-06T02:36:44Z".parse().expect("a time"),
                ending,
            }),
            in_flight: false,
            unread: None,
        };
        let (apply, preview, parse) = (
            "20261206-023643-123-apply",
            "20261206-023643-123-preview",
            "20261206-023643-123-parse",
        );
        let succeeded = |had_changes| Some(RunEnding::Succeeded { had_changes });
        let failed = RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::NotAsApproved {
                    resource_epoch: 0,
                    differences: Vec::new(),
                },
                message: "not as approved".to_owned(),
            },
        };
        let cases = [
            (listed(apply, succeeded(true)), "succeeded: changes applied"),
            (listed(apply, succeeded(false)), "succeeded: no changes"),
            // A preview changes nothing and a parse probes nothing, so
            // neither says that nothing changed.
            (listed(preview, succeeded(false)), "succeeded"),
            (listed(parse, succeeded(false)), "succeeded"),
            (listed(apply, Some(failed)), "failed (not-as-approved)"),
            (
                listed(
                    apply,
                    Some(RunEnding::Aborted {
                        resource_epoch: 1,
                        at: AbortedAt::Ask,
                        by: AbortedBy::No,
                    }),
                ),
                "aborted at epoch 2",
            ),
            (
                listed(
                    apply,
                    Some(RunEnding::NeedsApproval {
                        resource_epoch: 0,
                        ask: EpochAsk::Epoch,
                        differences: Vec::new(),
                    }),
                ),
                "needs approval at epoch 1",
            ),
            (listed(apply, None), "did not end"),
            (
                ListedRun {
                    in_flight: true,
                    ..listed(apply, None)
                },
                "in flight",
            ),
            (
                ListedRun {
                    unread: Some("another version wrote it".to_owned()),
                    ..listed(apply, None)
                },
                "unread: another version wrote it",
            ),
        ];
        for (run, words) in cases {
            assert_eq!(listed_ending(&run), words, "{run:?}");
        }
    }

    fn resource_leaf(path: &str) -> PlanTree<Atom> {
        let resource = Resource::File(FileResource::Present {
            mode: None,
            owner: Default::default(),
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

    const NOT_STARTED: &str = "not started: nothing can start on a machine that is not booted";

    /// An atom of which the run leaves something is not as wanted, so its
    /// line is never `[ok]`.
    #[test]
    fn digest_of_an_atom_s_change_says_what_the_run_leaves_of_it_offline_and_never_ok() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/a"), resource_leaf("/b")],
        };
        let left = AppUpdate::ResourceLeftOffline {
            atom: key("/a"),
            left: lusid_resource::Left::Start,
        };
        let probed = folded(vec![
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode { tree },
            AppUpdate::ResourceStatesNodeStart { atom: key("/a") },
            AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: ResourceState::File(FileState::Absent),
            },
        ]);
        // Its words come with the change's line, which is next.
        assert!(digest(&left, &probed).is_none());
        let app = probed.update(left).unwrap();

        let no_change = AppUpdate::ResourceChangesNode {
            atom: key("/a"),
            change: None,
        };
        assert_eq!(
            digest(&no_change, &app).unwrap(),
            format!("[left] file:/a FilePresent(/a): no change, {NOT_STARTED}")
        );
        let change = AppUpdate::ResourceChangesNode {
            atom: key("/a"),
            change: Some(install_nginx()),
        };
        assert_eq!(
            digest(&change, &app).unwrap().lines().collect::<Vec<_>>(),
            [
                "[change] file:/a FilePresent(/a): Apt::Install(nginx)",
                format!("[left] file:/a FilePresent(/a): {NOT_STARTED}").as_str(),
            ]
        );
    }

    /// A preview of an upgrade item that changes nothing and leaves a
    /// package does not read as no change alone: the atom's line is
    /// `[left]`, never `[ok]`, and names the package with the version it
    /// stays at and the version that waits, and the change set's line
    /// for it is `[would leave]`. The reader asks nothing of the atom's
    /// type, so the atom here is a file's.
    #[test]
    fn digest_of_an_upgrade_that_changes_nothing_and_leaves_a_package_names_the_package_and_never_says_ok()
     {
        const LEFT: &str = "not upgraded: lib-shared:all stays at 1.0, where 2.0 waits";
        let left = lusid_resource::Left::Packages(vec![lusid_resource::LeftPackage {
            package: "lib-shared:all".into(),
            at: "1.0".into(),
            waits: "2.0".into(),
            reason: None,
        }]);
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/a")],
        };
        let app = folded(vec![
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode { tree },
            AppUpdate::ResourceStatesNodeStart { atom: key("/a") },
            AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: ResourceState::File(FileState::Absent),
            },
            AppUpdate::ResourceLeftOffline {
                atom: key("/a"),
                left: left.clone(),
            },
        ]);

        let no_change = AppUpdate::ResourceChangesNode {
            atom: key("/a"),
            change: None,
        };
        assert_eq!(
            digest(&no_change, &app).unwrap(),
            format!("[left] file:/a FilePresent(/a): no change, {LEFT}")
        );

        let answer = AtomAnswer {
            left_offline: Some(left),
            ..answer("/a", false, None)
        };
        let change_set = ChangeSet::new(vec![answer], Vec::new());
        let lines = digest(&AppUpdate::ChangeSet(change_set), &three_leaf_view()).unwrap();
        assert_eq!(
            lines.lines().skip(1).collect::<Vec<_>>(),
            [format!("[would leave] file:/a FilePresent(/a): {LEFT}")]
        );
    }

    fn restart_nginx() -> Operation {
        Operation::Systemd(SystemdOperation::Restart {
            name: "nginx.service".into(),
            user: false,
        })
    }

    #[test]
    fn digest_of_the_operations_a_run_leaves_offline_says_they_are_nothing_to_do() {
        let left = AppUpdate::OperationsLeftOffline {
            resource_epoch: 0,
            operations: vec![restart_nginx()],
        };
        assert_eq!(
            digest(&left, &AppView::default()).unwrap(),
            "[left] resource 1 phase on-change: nothing to do on a machine that is not booted: \
             Systemd::Restart(nginx.service)"
        );
    }

    /// A run says each item whose handlers come to be owed and each that
    /// is settled, by its path. The final event of a run that leaves one
    /// owed has a line more, after its own, and that of a run that settled
    /// every one has none.
    #[test]
    fn digest_names_each_handler_that_is_owed_or_settled_and_the_final_event_those_left_owed() {
        let items = |paths: &[&str]| -> Vec<PlanPath> {
            paths
                .iter()
                .map(|path| path.parse().expect("a path"))
                .collect()
        };
        let owed = AppUpdate::HandlersOwed {
            items: items(&["web/conf", "db"]),
        };
        let settled = AppUpdate::HandlersSettled {
            items: items(&["db"]),
        };
        assert_eq!(
            digest(&owed, &AppView::default()).as_deref(),
            Some("[owed] the on_change of web/conf, db")
        );
        assert_eq!(
            digest(&settled, &AppView::default()).as_deref(),
            Some("[settled] the on_change of db")
        );

        let aborted = ended(RunEnding::Aborted {
            resource_epoch: 0,
            at: AbortedAt::Operation { index: (1, 0) },
            by: AbortedBy::Cancel,
        });
        let stopped = folded(vec![owed.clone(), settled]);
        assert_eq!(
            digest(&aborted, &stopped).as_deref(),
            Some(
                "run aborted at epoch 1, before its operation 1.0: it was canceled\n\
                 [left owed] the on_change of web/conf"
            )
        );
        let all_settled = folded(vec![
            owed,
            AppUpdate::HandlersSettled {
                items: items(&["web/conf", "db"]),
            },
        ]);
        assert_eq!(
            digest(&aborted, &all_settled).as_deref(),
            Some("run aborted at epoch 1, before its operation 1.0: it was canceled")
        );
    }

    /// What an apply carried in has a line that names each item with the
    /// run that left it owed, and the plan file of one it carries on. A
    /// record it could not read has a line of its own, which is the one
    /// word that something owed may be forgotten. An apply that carried
    /// nothing in says nothing.
    #[test]
    fn digest_names_what_an_apply_carried_in_what_it_dropped_and_a_record_it_could_not_read() {
        let run: RunName = "20261206-023643-123-apply".parse().expect("a run's name");
        let carried = AppUpdate::HandlersCarriedIn {
            items: vec![Carried {
                item: "web/conf".parse().expect("a path"),
                run: run.clone(),
            }],
            of_other_plans: vec![CarriedOn {
                plan: "plans/db.lusid".to_owned(),
                item: "db".parse().expect("a path"),
                run: run.clone(),
            }],
            not_read: None,
        };
        assert_eq!(
            digest(&carried, &AppView::default()).as_deref(),
            Some(
                "[carried in] the on_change of \
                 web/conf (left owed by the run 20261206-023643-123-apply), \
                 db (left owed by the run 20261206-023643-123-apply) of the plan file plans/db.lusid"
            )
        );

        let nothing = AppUpdate::HandlersCarriedIn {
            items: Vec::new(),
            of_other_plans: Vec::new(),
            not_read: None,
        };
        assert_eq!(digest(&nothing, &AppView::default()), None);

        let not_read = AppUpdate::HandlersCarriedIn {
            items: Vec::new(),
            of_other_plans: Vec::new(),
            not_read: Some(RecordNotRead {
                run,
                why: "it is of stream version 41, and this worker reads version 42".into(),
            }),
        };
        assert_eq!(
            digest(&not_read, &AppView::default()).as_deref(),
            Some(
                "[not read] the record of the run 20261206-023643-123-apply, for what it left owed: \
                 it is of stream version 41, and this worker reads version 42. \
                 Nothing is carried in from it, and what it left owed is forgotten"
            )
        );

        let dropped = AppUpdate::HandlersDropped {
            items: vec![Dropped {
                item: "web/conf".parse().expect("a path"),
                why: DroppedWhy::ItemGone,
            }],
        };
        assert_eq!(
            digest(&dropped, &AppView::default()).as_deref(),
            Some(
                "[dropped] the on_change of web/conf (the plan holds no such item now): \
                 owed no longer"
            )
        );
    }

    /// An ask that shows a handler the run carried in says so on its
    /// line, with the run that left it owed.
    #[test]
    fn digest_epoch_ready_names_each_handler_that_is_owed_with_the_run_that_left_it() {
        let ready = AppUpdate::EpochReady {
            resource_epoch: 0,
            token: AskToken::of([0; AskToken::BYTES]),
            summary: EpochSummary {
                ask: EpochAsk::Epoch,
                atoms_total: 1,
                atoms_changed: 0,
                handlers: vec![FiredHandler {
                    item: "web/conf".parse().expect("a path"),
                    atoms: vec!["file:/etc/nginx.conf".parse().expect("a key")],
                    operations: vec![restart_nginx()],
                    left_offline: Vec::new(),
                    owed: Some("20261206-023643-123-apply".parse().expect("a run's name")),
                }],
                change_labels: Vec::new(),
                truncated_count: 0,
            },
        };
        assert_eq!(
            digest(&ready, &AppView::default()).as_deref(),
            Some(
                "[epoch 1 ready] 1 atom(s), 0 changed, 1 handler(s) pending, owed: the on_change \
                 of web/conf (left owed by the run 20261206-023643-123-apply)"
            )
        );
    }

    /// A preview of a machine that is not booted: `/a` would not change
    /// and is left not started, `/b` would change and is left too, and a
    /// handler would run nothing.
    #[test]
    fn digest_change_set_says_what_an_apply_would_leave_offline() {
        let left = |answer: AtomAnswer| AtomAnswer {
            left_offline: Some(lusid_resource::Left::Start),
            ..answer
        };
        let change_set = ChangeSet::new(
            vec![
                left(answer("/a", false, None)),
                left(answer("/b", false, Some(install_nginx()))),
            ],
            vec![FiredHandler {
                item: "web/conf".parse().expect("a path"),
                atoms: vec![key("/b")],
                operations: vec![restart_nginx()],
                left_offline: vec![restart_nginx()],
                owed: None,
            }],
        );
        let lines = digest(&AppUpdate::ChangeSet(change_set), &three_leaf_view()).unwrap();
        assert_eq!(
            lines.lines().skip(1).collect::<Vec<_>>(),
            [
                format!("[would leave] file:/a FilePresent(/a): {NOT_STARTED}").as_str(),
                "[would change] file:/b FilePresent(/b): added: Apt::Install(nginx)",
                format!("[would leave] file:/b FilePresent(/b): {NOT_STARTED}").as_str(),
                "[would fire] web/conf: no operation, on a change of file:/b FilePresent(/b); \
                 nothing to do on a machine that is not booted: Systemd::Restart(nginx.service)",
            ]
        );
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

    /// The answer of a preview for the atom [`resource_leaf`] makes for
    /// `path`: `change`, or no change.
    fn answer(path: &str, follows_a_change: bool, change: Option<ResourceChange>) -> AtomAnswer {
        let PlanTree::Leaf { node: atom, .. } = resource_leaf(path) else {
            unreachable!("`resource_leaf` makes a leaf");
        };
        AtomAnswer::new(&atom, follows_a_change, change)
    }

    fn install_nginx() -> ResourceChange {
        ResourceChange::Apt(AptChange::Install {
            package: "nginx".into(),
        })
    }

    /// A view that holds the tree of the files `/a`, `/b` and `/c`, as a
    /// preview's does by the time its change set comes.
    fn three_leaf_view() -> AppView {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                resource_leaf("/a"),
                resource_leaf("/b"),
                resource_leaf("/c"),
            ],
        };
        folded(vec![
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode { tree },
        ])
    }

    #[test]
    fn digest_change_set_gives_the_digest_then_each_change_with_its_kind_and_each_handler() {
        let delete = ResourceChange::Group(GroupChange::Delete { name: "web".into() });
        let reload = Operation::Systemd(SystemdOperation::Reload {
            name: "nginx.service".into(),
            user: false,
        });
        let change_set = ChangeSet::new(
            vec![
                answer("/a", false, Some(install_nginx())),
                answer("/b", false, None),
                answer("/c", true, Some(delete)),
            ],
            vec![FiredHandler {
                item: "web/conf".parse().expect("a path"),
                atoms: vec![key("/a"), key("/c")],
                operations: vec![reload],
                left_offline: vec![],
                owed: None,
            }],
        );
        let digest_of_set = change_set.digest().to_string();

        let lines = digest(&AppUpdate::ChangeSet(change_set), &three_leaf_view()).unwrap();

        // An atom that would not change has no line. One that would is
        // named as every line names an atom, then its kind, the mark of a
        // change that follows another, and the change as its `[change]`
        // line gives it. A handler is named by its item's path.
        assert_eq!(
            lines.lines().collect::<Vec<_>>(),
            [
                format!(
                    "[change set] {digest_of_set}: 2 of 3 atom(s) would change, 1 handler(s) would fire"
                )
                .as_str(),
                "[would change] file:/a FilePresent(/a): added: Apt::Install(nginx)",
                "[would change] file:/c FilePresent(/c): removed, follows a change: Group::Delete(name = web)",
                "[would fire] web/conf: Systemd::Reload(nginx.service), on a change of file:/a FilePresent(/a), file:/c FilePresent(/c)",
            ]
        );
    }

    /// A thing lusid made that an apply would remove has a
    /// `[would remove]` line, after every atom's and every handler's: its
    /// key, where the plan last declared it, the kind and the change.
    /// The `[change set]` line counts it, and so does the preview's last
    /// line, where the removal is all an apply has to do too.
    #[test]
    fn digest_change_set_shows_a_removed_change_and_the_counts_and_the_last_line_count_it() {
        let change = ResourceChange::File(lusid_resource::file::FileChange::Remove {
            path: lusid_operation::operations::file::FilePath::new("/etc/old"),
            sudo: false,
        });
        let paths = vec!["web/old".parse().expect("a path")];
        let removed = lusid_apply_stdio::RemovedChange::new(
            "file:/etc/old".parse().expect("a key"),
            paths,
            change,
        );
        let change_set =
            ChangeSet::new(vec![answer("/a", true, None)], vec![]).with_removals(vec![removed]);
        let digest_of_set = change_set.digest().to_string();
        let view = three_leaf_view();

        let lines = digest(&AppUpdate::ChangeSet(change_set.clone()), &view).unwrap();

        assert_eq!(
            lines.lines().collect::<Vec<_>>(),
            [
                format!(
                    "[change set] {digest_of_set}: 0 of 1 atom(s) would change, 0 handler(s) \
                     would fire, 1 thing(s) lusid made would be removed"
                )
                .as_str(),
                "[would remove] file:/etc/old (web/old): removed: File::Remove(path = /etc/old)",
            ]
        );

        let view = view.update(AppUpdate::ChangeSet(change_set)).unwrap();
        let ended = RunEnding::Succeeded { had_changes: false };
        assert_eq!(
            ending_line(&ended, &view),
            "run succeeded: no atom would change, 1 thing(s) would be removed"
        );
    }

    /// Handlers that an apply before left owed have a `[would fire]` line
    /// that says so, with the run that left them and the atoms they would
    /// run for. Where no atom would change, the preview's last line says
    /// that an apply still has them to fire.
    #[test]
    fn digest_change_set_shows_an_owed_handler_as_one_and_the_last_line_counts_it_where_no_atom_changes()
     {
        let reload = Operation::Systemd(SystemdOperation::Reload {
            name: "nginx.service".into(),
            user: false,
        });
        let change_set = ChangeSet::new(
            vec![answer("/a", false, None)],
            vec![FiredHandler {
                item: "web/conf".parse().expect("a path"),
                atoms: vec![key("/a")],
                operations: vec![reload],
                left_offline: vec![],
                owed: Some("20261206-023643-123-apply".parse().expect("a run's name")),
            }],
        );
        let digest_of_set = change_set.digest().to_string();
        let view = three_leaf_view();

        let lines = digest(&AppUpdate::ChangeSet(change_set.clone()), &view).unwrap();

        assert_eq!(
            lines.lines().collect::<Vec<_>>(),
            [
                format!(
                    "[change set] {digest_of_set}: 0 of 1 atom(s) would change, 1 handler(s) would fire"
                )
                .as_str(),
                "[would fire] web/conf: Systemd::Reload(nginx.service), left owed by the run \
                 20261206-023643-123-apply, for file:/a FilePresent(/a)",
            ]
        );
        let previewed = view
            .update(AppUpdate::ChangeSet(change_set))
            .expect("the fold takes a change set");
        assert_eq!(
            ending_line(&RunEnding::Succeeded { had_changes: false }, &previewed),
            "run succeeded: no atom would change, 1 handler(s) left owed would fire"
        );
    }

    /// A run of a part of the plan says what it covers before its first
    /// probe, and its line names the selection, as the run said it when it
    /// began, and counts the atoms the names name, those pulled in and
    /// those of the plan. An apply's line is a preview's.
    #[test]
    fn digest_what_a_run_covers_names_the_selection_and_counts_what_it_covers() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: ["/a", "/b", "/c", "/d"].map(resource_leaf).into(),
        };
        let covered = |path: &str, pulled_in: bool| Covered {
            atom: key(path),
            pulled_in,
        };
        let covers = AppUpdate::RunCovers {
            covered: vec![
                covered("/a", true),
                covered("/b", true),
                covered("/c", false),
            ],
        };
        for kind in [RunKind::Apply, RunKind::Preview] {
            let run = RunName::new("2026-12-06T02:36:43Z".parse().unwrap(), kind);
            let selection = vec![
                SelectionName::Key(key("/c")),
                "web".parse().expect("a path"),
            ];
            let app = folded(vec![
                AppUpdate::RunStarted(RunStart::new(run, "plan.lusid".to_owned(), selection)),
                AppUpdate::ResourcesStart {},
                AppUpdate::ResourcesNode { tree: tree.clone() },
            ]);

            assert_eq!(
                digest(&covers, &app).as_deref(),
                Some(
                    "[selection] file:/c, web: 1 atom(s) selected and 2 pulled in, of the plan's 4"
                ),
                "{kind:?}"
            );
        }

        // A stream that did not say what its run is gave no names, and
        // the line says so.
        assert_eq!(
            digest(&covers, &AppView::default()).as_deref(),
            Some("[selection] names not given: 1 atom(s) selected and 2 pulled in")
        );
    }

    /// A run told a side says what it leaves before its first probe, and
    /// its line names the side it applies and counts the atoms it leaves
    /// to the other and those of the plan. An apply's line is a
    /// preview's.
    #[test]
    fn digest_what_a_run_of_a_side_leaves_names_the_side_and_counts_what_is_left_to_the_other() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: ["/a", "/b", "/c"].map(resource_leaf).into(),
        };
        let app = folded(vec![
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode { tree },
        ]);
        let leaves = |side| AppUpdate::RunLeaves {
            side,
            atoms: vec![key("/a"), key("/c")],
        };

        assert_eq!(
            digest(&leaves(Side::Machine), &app).as_deref(),
            Some("[side] the machine's side: 2 atom(s) left to the user's side, of the plan's 3"),
        );
        assert_eq!(
            digest(&leaves(Side::User), &AppView::default()).as_deref(),
            Some("[side] the user's side: 2 atom(s) left to the machine's side"),
        );
    }

    /// The change set of a selection marks each atom that was pulled in,
    /// one that would not change included. What was selected is the word
    /// of the run's `[selection]` line, before its first probe.
    #[test]
    fn digest_change_set_of_a_selection_marks_what_was_pulled_in() {
        let pulled_in = |answer: AtomAnswer| AtomAnswer {
            pulled_in: true,
            ..answer
        };
        let change_set = ChangeSet::of_selection(
            vec![
                "web".parse().expect("a path"),
                SelectionName::Key(key("/c")),
            ],
            vec![
                pulled_in(answer("/a", false, Some(install_nginx()))),
                pulled_in(answer("/b", false, None)),
                answer("/c", true, Some(install_nginx())),
            ],
            vec![],
        );
        let digest_of_set = change_set.digest().to_string();
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: ["/a", "/b", "/c", "/d"].map(resource_leaf).into(),
        };
        let app = folded(vec![
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode { tree },
        ]);

        let lines = digest(&AppUpdate::ChangeSet(change_set), &app).unwrap();

        assert_eq!(
            lines.lines().collect::<Vec<_>>(),
            [
                format!(
                    "[change set] {digest_of_set}: 2 of 3 atom(s) would change, 0 handler(s) would fire"
                )
                .as_str(),
                "[would change] file:/a FilePresent(/a): added, pulled in: Apt::Install(nginx)",
                "[pulled in] file:/b FilePresent(/b): would not change",
                "[would change] file:/c FilePresent(/c): added, follows a change: Apt::Install(nginx)",
            ]
        );
    }

    /// An atom whose probe failed has a `[failed]` line with the probe's
    /// message, at its key's place, and is counted apart. The atom behind
    /// it is unknown, and its line names what it waits on. The final
    /// line says the run failed, by the kind of a preview that went on.
    #[test]
    fn digest_change_set_gives_a_failed_probe_its_line_and_an_unknown_atom_what_it_waits_on() {
        let atom_of = |path| match resource_leaf(path) {
            PlanTree::Leaf { node, .. } => node,
            PlanTree::Branch { .. } => unreachable!("`resource_leaf` makes a leaf"),
        };
        let change_set = ChangeSet::new(
            vec![
                AtomAnswer::failed(&atom_of("/a"), false, "sudo ran nothing".to_owned()),
                AtomAnswer::unknown(&atom_of("/b"), false, vec![key("/a")]),
                answer("/c", false, Some(install_nginx())),
            ],
            vec![],
        );
        let digest_of_set = change_set.digest().to_string();
        let app = three_leaf_view()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .expect("the probe of `/a` starts");

        let lines = digest(&AppUpdate::ChangeSet(change_set.clone()), &app).unwrap();

        assert_eq!(
            lines.lines().collect::<Vec<_>>(),
            [
                format!(
                    "[change set] {digest_of_set}: 1 of 3 atom(s) would change, 1 unknown, \
                     1 with a failed probe, 0 handler(s) would fire"
                )
                .as_str(),
                "[failed] file:/a FilePresent(/a): sudo ran nothing",
                "[unknown] file:/b FilePresent(/b): cannot be answered for until what it requires is \
                 applied or probed: waits on file:/a",
                "[would change] file:/c FilePresent(/c): added: Apt::Install(nginx)",
            ]
        );

        let app = app
            .update(AppUpdate::ChangeSet(change_set))
            .expect("the view takes the change set");
        let ending = RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Probes {
                    atoms: vec![key("/a")],
                },
                message: "the probe of 1 atom(s) failed".to_owned(),
            },
        };
        assert_eq!(
            digest(&AppUpdate::RunEnded(ending), &app).unwrap(),
            "run failed (probes): the probe of 1 atom(s) failed"
        );
    }

    /// An atom that is unknown is counted apart from those that would
    /// change, and has a line of its own at its key's place.
    #[test]
    fn digest_change_set_gives_an_unknown_atom_its_line_and_counts_it() {
        let PlanTree::Leaf { node: atom, .. } = resource_leaf("/b") else {
            unreachable!("`resource_leaf` makes a leaf");
        };
        let change_set = ChangeSet::new(
            vec![
                answer("/a", false, Some(install_nginx())),
                AtomAnswer::unknown(&atom, true, Vec::new()),
                answer("/c", true, Some(install_nginx())),
            ],
            vec![],
        );
        let digest_of_set = change_set.digest().to_string();
        let app = three_leaf_view()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/b") })
            .expect("the probe of `/b` starts");

        let lines = digest(&AppUpdate::ChangeSet(change_set.clone()), &app).unwrap();

        assert_eq!(
            lines.lines().collect::<Vec<_>>(),
            [
                format!(
                    "[change set] {digest_of_set}: 2 of 3 atom(s) would change, 1 unknown, 0 handler(s) would fire"
                )
                .as_str(),
                "[would change] file:/a FilePresent(/a): added: Apt::Install(nginx)",
                "[unknown] file:/b FilePresent(/b): cannot be answered for until what it requires is applied or probed",
                "[would change] file:/c FilePresent(/c): added, follows a change: Apt::Install(nginx)",
            ]
        );

        let app = app
            .update(AppUpdate::ChangeSet(change_set))
            .expect("the view takes the change set");
        assert_eq!(
            digest(&ended(RunEnding::Succeeded { had_changes: false }), &app).unwrap(),
            "run succeeded: 2 atom(s) would change, 1 unknown"
        );
    }

    #[test]
    fn digest_change_set_of_no_change_is_its_one_line() {
        let change_set = ChangeSet::new(vec![answer("/a", false, None)], vec![]);
        let digest_of_set = change_set.digest().to_string();

        let line = digest(&AppUpdate::ChangeSet(change_set), &three_leaf_view()).unwrap();

        assert_eq!(
            line,
            format!(
                "[change set] {digest_of_set}: 0 of 1 atom(s) would change, 0 handler(s) would fire"
            )
        );
    }

    /// A preview's run changed nothing, so its final event says no change.
    /// The line says what the preview found, from the change set.
    #[test]
    fn digest_succeeded_after_a_change_set_says_what_would_change() {
        let after = |answers: Vec<AtomAnswer>| {
            let app = three_leaf_view()
                .update(AppUpdate::ChangeSet(ChangeSet::new(answers, vec![])))
                .expect("the view takes the change set");
            digest(&ended(RunEnding::Succeeded { had_changes: false }), &app).unwrap()
        };

        assert_eq!(
            after(vec![
                answer("/a", false, Some(install_nginx())),
                answer("/b", false, None),
                answer("/c", true, Some(install_nginx())),
            ]),
            "run succeeded: 2 atom(s) would change"
        );
        assert_eq!(
            after(vec![answer("/a", false, None), answer("/b", false, None)]),
            "run succeeded: nothing would change"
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

    /// A parse probes no machine, so its line does not say that nothing
    /// changed, as the line of an apply that found nothing to do does.
    #[test]
    fn digest_of_a_parse_that_succeeded_says_the_plan_was_read_and_not_no_changes() {
        let started = |kind: RunKind| {
            let run = RunName::new("2026-12-06T02:36:43Z".parse().unwrap(), kind);
            let start = RunStart::new(run, "plan.lusid".to_owned(), Vec::new());
            // What a run says of itself has no line of its own.
            assert_eq!(
                digest(&AppUpdate::RunStarted(start.clone()), &AppView::default()),
                None
            );
            AppView::default()
                .update(AppUpdate::RunStarted(start))
                .unwrap()
        };
        let succeeded = ended(RunEnding::Succeeded { had_changes: false });

        assert_eq!(
            digest(&succeeded, &started(RunKind::Parse)).unwrap(),
            "run succeeded: the plan was read, and no machine was probed"
        );
        assert_eq!(
            digest(&succeeded, &started(RunKind::Apply)).unwrap(),
            "run succeeded: no changes"
        );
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

    /// The final line of an upgrade that stopped is the worker's
    /// message, whole: it names each package that is not as approved,
    /// with the versions found and the versions approved. The message
    /// here is the one the worker writes over the scratch archive, where
    /// a newer version came into apt's lists after the preview: the
    /// worker's own test of that stop holds the same text
    /// (`lusid-apply/tests/main/apt.rs`).
    #[test]
    fn the_final_line_of_an_upgrade_that_stopped_names_each_package_with_the_versions_approved_and_found()
     {
        let step = |to: &str| lusid_resource::VersionStep {
            from: Some("1.0".to_owned()),
            to: to.to_owned(),
            left: false,
        };
        let differences = vec![Unapproved {
            atom: AtomKey::new("apt-upgrade", "packages"),
            difference: Difference::OtherUpgrade {
                predicted: false,
                packages: vec![
                    PackageDifference {
                        package: "lib-a:all".to_owned(),
                        approved: Some(step("2.0")),
                        found: Some(step("3.0")),
                    },
                    PackageDifference {
                        package: "other:all".to_owned(),
                        approved: None,
                        found: Some(step("2.0")),
                    },
                ],
            },
        }];
        const WRITTEN: &str = "resource epoch 1 of 1 is not as its change set approved: \
            apt-upgrade:packages would upgrade other than was approved: \
            lib-a:all 1.0 -> 3.0 (approved: 1.0 -> 2.0), other:all 1.0 -> 2.0 (not approved). \
            Where a difference is of no prediction, nothing the run did before it probed that \
            atom can have caused it, so the machine or the plan has changed since the preview. \
            No operation of that epoch was run; no earlier epochs ran. Preview again, and apply \
            that change set.";
        // The worker's message names the differences in these words.
        assert!(WRITTEN.contains(&Unapproved::named(&differences)));

        let line = digest(
            &ended(RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::NotAsApproved {
                        resource_epoch: 0,
                        differences,
                    },
                    message: WRITTEN.to_owned(),
                },
            }),
            &AppView::default(),
        )
        .unwrap();

        assert_eq!(line, format!("run failed (not-as-approved): {WRITTEN}"));
    }

    /// A run that needs approval is no failure: its line says so, with
    /// the epoch and each change that nobody was there to approve.
    #[test]
    fn digest_needs_approval_names_the_epoch_one_based_and_what_needs_approval() {
        let differences = vec![
            Unapproved {
                atom: AtomKey::new("command", "check"),
                difference: Difference::WasUnknown {},
            },
            Unapproved {
                atom: AtomKey::new("command", "check"),
                difference: Difference::Handlers {
                    item: "check".parse().unwrap(),
                },
            },
        ];
        let line = digest(
            &ended(RunEnding::NeedsApproval {
                resource_epoch: 3,
                ask: EpochAsk::Unknown,
                differences,
            }),
            &AppView::default(),
        )
        .unwrap();
        assert_eq!(
            line,
            "run needs approval at epoch 4: \
             command:check would change, which the preview could not know; \
             command:check would fire the `on_change` of check, \
             which was not approved as it would fire"
        );
    }

    /// An epoch of operations that runs nothing, numbered as the stream
    /// numbers it, from 0.
    fn epoch_of_operations(epoch_index: usize, resource_epoch: usize) -> AppUpdate {
        AppUpdate::OperationsApplyEpochAdded {
            epoch_index,
            resource_epoch,
            phase: Phase::Change,
            operations: Vec::new(),
        }
    }

    /// The `[epoch]` line counts the resource epoch from 1, and keeps the
    /// `#0` the stream gives the epoch of operations.
    #[test]
    fn digest_epoch_of_operations_in_the_first_resource_epoch_reads_resource_1() {
        let line = digest(&epoch_of_operations(0, 0), &AppView::default()).unwrap();
        assert_eq!(line, "[epoch] #0 (resource 1 phase change): 0 operation(s)");
    }

    /// An epoch's ask and its operations name one resource epoch by one
    /// number, so a reader matches the `[epoch N ready]` line to the
    /// `[epoch]` lines that follow it.
    #[test]
    fn digest_epoch_ready_and_epoch_of_operations_give_one_resource_epoch_one_number() {
        let ready = AppUpdate::EpochReady {
            resource_epoch: 2,
            token: AskToken::of([0; AskToken::BYTES]),
            summary: EpochSummary {
                ask: EpochAsk::Epoch,
                atoms_total: 1,
                atoms_changed: 1,
                handlers: Vec::new(),
                change_labels: Vec::new(),
                truncated_count: 0,
            },
        };
        let ready = digest(&ready, &AppView::default()).unwrap();
        let ops = digest(&epoch_of_operations(4, 2), &AppView::default()).unwrap();
        assert!(ready.starts_with("[epoch 3 ready] "), "{ready}");
        assert!(ops.starts_with("[epoch] #4 (resource 3 phase "), "{ops}");
    }

    /// A build's log says of a change its preview could not know that
    /// the run applied it with no approval, why, and what it fires.
    #[test]
    fn digest_of_an_unknown_applied_offline_says_it_had_no_approval_and_that_the_machine_is_not_booted()
     {
        let applied = AppUpdate::UnknownsAppliedOffline {
            resource_epoch: 3,
            summary: EpochSummary {
                ask: EpochAsk::Unknown,
                atoms_total: 2,
                atoms_changed: 1,
                handlers: vec![FiredHandler {
                    item: "check".parse().expect("a path"),
                    atoms: vec!["command:check".parse().expect("a key")],
                    operations: vec![restart_nginx()],
                    left_offline: Vec::new(),
                    owed: None,
                }],
                change_labels: vec![ChangeLabel {
                    atom: "command:check".parse().expect("a key"),
                    kind: ChangeKind::Added,
                    summary: "install".into(),
                }],
                truncated_count: 0,
            },
        };
        assert_eq!(
            digest(&applied, &AppView::default()).unwrap(),
            "[unapproved] resource 4: applies with no approval, since the machine is not booted: \
             1 change(s) the preview could not know, of command:check, and the `on_change` of check"
        );
    }

    /// The line names the epoch from 1, then where in it the run stood
    /// and what stopped it.
    #[test]
    fn digest_aborted_names_the_epoch_one_based_where_the_run_stood_and_what_stopped_it() {
        let said = |at, by| {
            let aborted = RunEnding::Aborted {
                resource_epoch: 0,
                at,
                by,
            };
            digest(&ended(aborted), &AppView::default()).unwrap()
        };
        assert_eq!(
            said(AbortedAt::Ask, AbortedBy::No),
            "run aborted at epoch 1, at its ask: a front end said no"
        );
        assert_eq!(
            said(AbortedAt::Operation { index: (2, 1) }, AbortedBy::Cancel),
            "run aborted at epoch 1, before its operation 2.1: it was canceled"
        );
        assert_eq!(
            said(AbortedAt::Probes, AbortedBy::Signal),
            "run aborted at epoch 1, before its probes: a signal told its worker to stop"
        );
    }

    /// The plain log gives no password, so it says that `sudo` asked, with
    /// `sudo`'s own prompt, and then how the run ended at that ask.
    #[test]
    fn the_plain_log_says_that_sudo_asked_for_a_password_and_how_a_run_ended_at_that_ask() {
        let asks = AppUpdate::SudoAsks {
            token: AskToken::of([7; AskToken::BYTES]),
            prompt: "[sudo] password for me:".into(),
            after_wrong_password: false,
        };
        assert_eq!(
            digest(&asks, &AppView::default()).as_deref(),
            Some("[sudo asks] for a password: [sudo] password for me:")
        );
        let again = AppUpdate::SudoAsks {
            token: AskToken::of([8; AskToken::BYTES]),
            prompt: "[sudo] password for me:".into(),
            after_wrong_password: true,
        };
        assert_eq!(
            digest(&again, &AppView::default()).as_deref(),
            Some("[sudo asks] again, the password it was given was wrong: [sudo] password for me:")
        );

        let unanswered = RunEnding::NeedsApproval {
            resource_epoch: 0,
            ask: EpochAsk::Sudo,
            differences: Vec::new(),
        };
        assert_eq!(
            digest(&ended(unanswered), &AppView::default()).unwrap(),
            "run needs approval at epoch 1: sudo asked for a password, and nobody gave it: a run waits 10 minutes at that ask for a person to attach"
        );
        let refused = RunEnding::Aborted {
            resource_epoch: 0,
            at: AbortedAt::SudoAsk,
            by: AbortedBy::No,
        };
        assert_eq!(
            digest(&ended(refused), &AppView::default()).unwrap(),
            "run aborted at epoch 1, before its probes, at the ask for the sudo password: a front end said no"
        );
    }

    /// A run that nobody can type into waits at the password's ask for a
    /// person, and the plain log is such a run's front end: it says once
    /// what the run waits for, for how long and until when, ten minutes
    /// after the ask was written, and the command that attaches, for the
    /// machine and for its dev VM.
    #[test]
    fn the_plain_log_says_once_that_the_run_waits_for_the_sudo_password_until_when_and_the_command_that_attaches()
     {
        let run: RunName = "20261206-023643-123-apply".parse().unwrap();
        let started = AppUpdate::RunStarted(RunStart {
            run: run.clone(),
            kind: RunKind::Apply,
            plan: "plan.lusid".parse().unwrap(),
            selection: Vec::new(),
            change_set: None,
        });
        let app = folded(vec![started]);
        let asks = |after_wrong_password| AppUpdate::SudoAsks {
            token: AskToken::of([7; AskToken::BYTES]),
            prompt: "[sudo] password for me:".into(),
            after_wrong_password,
        };
        let written = "2026-12-06T02:36:43.123Z".parse().unwrap();
        let gives_up = || lusid_apply_stdio::Sequenced::at(3, written, asks(false)).gives_up_at();
        assert_eq!(
            waits_for_the_password_line(&asks(false), gives_up(), "apply web", &app).as_deref(),
            Some(
                "[sudo asks] this log gives no password: the run waits 10 minutes, until \
                 2026-12-06T02:46:43Z, for a person to give it at a terminal, with `lusid runs \
                 web 20261206-023643-123-apply`, and then ends as one that needs approval"
            )
        );
        let in_the_dev_vm =
            waits_for_the_password_line(&asks(false), gives_up(), "preview web --dev", &app);
        assert!(in_the_dev_vm.is_some_and(|line| {
            line.contains("with `lusid runs web --dev 20261206-023643-123-apply`,")
        }),);
        // Once: an ask that follows a wrong password has no such line, and
        // neither has any other event.
        assert_eq!(
            waits_for_the_password_line(&asks(true), gives_up(), "apply web", &app),
            None
        );
        let ready = AppUpdate::ResourcesStart {};
        assert_eq!(
            waits_for_the_password_line(&ready, gives_up(), "apply web", &app),
            None
        );
    }

    #[test]
    fn the_plain_log_says_in_a_line_that_a_run_was_told_to_stop_and_by_what() {
        let said = |by| digest(&AppUpdate::RunToldToStop { by }, &AppView::default());
        assert_eq!(
            said(ToldBy::Cancel).as_deref(),
            Some(
                "[told to stop] by a cancel: the run starts nothing more once what it has out has ended"
            )
        );
        assert_eq!(
            said(ToldBy::Signal).as_deref(),
            Some(
                "[told to stop] by a signal to its worker: the run starts nothing more once what it has out has ended"
            )
        );
    }

    /// The plain log names each package whose version differs between a
    /// manager's two lists, with both versions, and each package added
    /// or gone, under a line that counts the packages. It prints no
    /// whole list: a package that is as it was is named nowhere.
    #[test]
    fn the_plain_log_names_each_package_whose_version_differs_between_the_two_lists_with_both_versions_and_prints_no_whole_list()
     {
        let list = |taken, packages: &[(&str, &str)]| {
            AppUpdate::VersionList(lusid_apply_stdio::VersionList {
                manager: lusid_apply_stdio::PackageManager::Apt,
                taken,
                packages: packages
                    .iter()
                    .map(|(package, version)| ((*package).to_owned(), (*version).to_owned()))
                    .collect(),
            })
        };
        let before = list(
            lusid_apply_stdio::Taken::Before,
            &[
                ("adduser:all", "3.152"),
                ("curl:amd64", "8.14.1-2+deb13u1"),
                ("old:all", "1.0"),
                ("tzdata:all", "2026f-0+deb13u1"),
            ],
        );
        let after = list(
            lusid_apply_stdio::Taken::After,
            &[
                ("adduser:all", "3.152"),
                ("curl:amd64", "8.14.1-2+deb13u2"),
                ("lib-a:all", "1.0"),
                ("tzdata:all", "2026f-0+deb13u1"),
            ],
        );
        let app = AppView::default();

        let first = digest(&before, &app).expect("a line");
        let app = app.update(before).expect("the list is folded");
        let second = digest(&after, &app).expect("lines");

        assert_eq!(
            first,
            "[versions] apt: 4 package(s) installed before the run's first package change"
        );
        assert_eq!(
            second.lines().collect::<Vec<_>>(),
            [
                "[versions] apt: 4 package(s) installed as the run ended, and 3 differ from \
                 before its first package change",
                "[versions] apt: curl:amd64 8.14.1-2+deb13u1 -> 8.14.1-2+deb13u2",
                "[versions] apt: lib-a:all added at 1.0",
                "[versions] apt: old:all gone, was at 1.0",
            ]
        );
        for unmoved in ["adduser", "tzdata"] {
            assert!(!first.contains(unmoved), "{first}");
            assert!(!second.contains(unmoved), "{second}");
        }
    }

    /// The plain log says in a line of its own that the run's set names
    /// another plan file than the run's own, with the set and both files.
    #[test]
    fn the_plain_log_says_in_a_line_that_the_run_s_set_names_another_plan_file_with_both_names() {
        let another = AppUpdate::SetNamesAnotherPlan(lusid_apply_stdio::AnotherPlan {
            set: "wormfarm".to_owned(),
            named: "plans/web.lusid".to_owned(),
            plan: "plans/db.lusid".to_owned(),
        });
        assert_eq!(
            digest(&another, &AppView::default()).as_deref(),
            Some(
                "[set] the set wormfarm was last written by the plan file plans/web.lusid, \
                 and this run's plan file is plans/db.lusid: \
                 two descriptions were given one set's name, or the plan file moved"
            )
        );
    }

    /// The plain log says what the run's set holds that the plan stopped
    /// naming in a line for each lot: a forgotten key and a waiting one,
    /// each with the path that declared it. A machine with no set has
    /// one line that says so.
    #[test]
    fn the_plain_log_says_in_a_line_each_a_forgotten_key_and_a_waiting_one() {
        let key = |key: &str, path: &str| lusid_apply_stdio::UnnamedKey {
            key: key.parse().expect("a key"),
            paths: vec![path.parse().expect("a path")],
        };
        let unnamed = AppUpdate::SetHoldsUnnamed(lusid_apply_stdio::Unnamed {
            no_set: false,
            forgotten: vec![key("file:/etc/motd", "web/motd")],
            waiting: vec![key("apt:curl", "web/tools")],
            left: Vec::new(),
            named_to_forget: Vec::new(),
            held_by_others: Vec::new(),
            removing: Vec::new(),
        });
        assert_eq!(
            digest(&unnamed, &AppView::default()).as_deref(),
            Some(
                "[set] the description stopped naming 1 thing(s) lusid found or changed, \
                 which an apply forgets and leaves on the machine as lusid last left them: \
                 file:/etc/motd (web/motd)\n\
                 [set] the description stopped naming 1 thing(s) lusid made, which stay on \
                 the machine and in the set, and wait on an undo their type has not built, or one a machine that is not booted cannot make: apt:curl (web/tools)"
            )
        );
        let no_set = AppUpdate::SetHoldsUnnamed(lusid_apply_stdio::Unnamed {
            no_set: true,
            ..Default::default()
        });
        assert_eq!(
            digest(&no_set, &AppView::default()).as_deref(),
            Some(
                "[set] the machine holds no set of this run's name, so nothing the \
                 description stopped naming is known: nothing is forgotten, and nothing \
                 waits on an undo"
            )
        );
    }

    /// The plain log says in a line of its own which things lusid made
    /// are left: that each is still on the machine, and that lusid
    /// tracks it no longer.
    #[test]
    fn the_plain_log_says_in_a_line_of_its_own_a_thing_that_is_left() {
        let key = |key: &str, path: &str| lusid_apply_stdio::UnnamedKey {
            key: key.parse().expect("a key"),
            paths: vec![path.parse().expect("a path")],
        };
        let left = AppUpdate::SetHoldsUnnamed(lusid_apply_stdio::Unnamed {
            waiting: vec![key("apt:curl", "web/tools")],
            left: vec![
                key("user:deploy", "web/deploy"),
                key("command:web/tool", "web/tool"),
            ],
            ..Default::default()
        });
        assert_eq!(
            digest(&left, &AppView::default()).as_deref(),
            Some(
                "[set] the description stopped naming 1 thing(s) lusid made, which stay on \
                 the machine and in the set, and wait on an undo their type has not built, or one a machine that is not booted cannot make: apt:curl (web/tools)\n\
                 [set] the description stopped naming 2 thing(s) lusid made and \
                 leaves, which stay on the machine as they are, and which an apply \
                 drops from the set, so lusid tracks them no longer: user:deploy (web/deploy), \
                 command:web/tool (web/tool)"
            )
        );
    }

    /// The plain log says in a line of its own which keys the plan names
    /// to forget: that each is still on the machine, and that lusid
    /// tracks it no longer.
    #[test]
    fn the_plain_log_says_in_a_line_of_its_own_a_key_the_plan_names_to_forget() {
        let key = |key: &str, path: &str| lusid_apply_stdio::UnnamedKey {
            key: key.parse().expect("a key"),
            paths: vec![path.parse().expect("a path")],
        };
        let named = AppUpdate::SetHoldsUnnamed(lusid_apply_stdio::Unnamed {
            forgotten: vec![key("file:/etc/motd", "web/motd")],
            named_to_forget: vec![
                key("file:/etc/issue", "web/issue"),
                key("apt:curl", "tools"),
            ],
            ..Default::default()
        });
        assert_eq!(
            digest(&named, &AppView::default()).as_deref(),
            Some(
                "[set] the description stopped naming 1 thing(s) lusid found or changed, which \
                 an apply forgets and leaves on the machine as lusid last left them: \
                 file:/etc/motd (web/motd)\n\
                 [set] the plan names 2 thing(s) to forget that its set holds, which stay on \
                 the machine as they are, and which an apply drops from the set, so lusid \
                 tracks them no longer: file:/etc/issue (web/issue), apt:curl (tools)"
            )
        );
    }

    /// The plain log says in a line of its own which keys another set of
    /// the machine holds, each with that set's name.
    #[test]
    fn the_plain_log_says_in_a_line_a_key_another_set_holds_with_that_set_s_name() {
        let held = AppUpdate::SetHoldsUnnamed(lusid_apply_stdio::Unnamed {
            held_by_others: vec![lusid_apply_stdio::HeldByOthers {
                key: "file:/etc/motd".parse().expect("a key"),
                paths: vec!["web/motd".parse().expect("a path")],
                sets: vec!["wormfarm-nas".to_owned()],
            }],
            ..Default::default()
        });
        assert_eq!(
            digest(&held, &AppView::default()).as_deref(),
            Some(
                "[set] the description stopped naming 1 thing(s) another set of the machine \
                 still holds, which an apply drops from this run's set and never removes: \
                 file:/etc/motd (web/motd), held by the set wormfarm-nas"
            )
        );
    }

    /// The plain log shows a removal: what an apply is to remove, in the
    /// set's line; the ask, with each thing by its key; the removal's
    /// operations, as of no resource epoch; and what came of it. None of
    /// it reads the tree, which holds no removed key.
    #[test]
    fn the_plain_log_shows_a_removal_from_what_is_to_be_removed_to_what_came_of_it() {
        let motd = lusid_apply_stdio::UnnamedKey {
            key: "file:/etc/motd".parse().expect("a key"),
            paths: vec!["web/motd".parse().expect("a path")],
        };
        let view = AppView::default();
        let said = |event: AppUpdate| digest(&event, &view).expect("a line");
        let removing = AppUpdate::SetHoldsUnnamed(lusid_apply_stdio::Unnamed {
            removing: vec![motd.clone()],
            ..Default::default()
        });
        assert_eq!(
            said(removing),
            "[set] the description stopped naming 1 thing(s) lusid made, which an apply \
             removes once that is approved, in this order: file:/etc/motd \
             (web/motd)"
        );
        let ready = AppUpdate::EpochReady {
            resource_epoch: 0,
            token: AskToken::of([7; AskToken::BYTES]),
            summary: lusid_apply_stdio::EpochSummary {
                ask: EpochAsk::Removals,
                atoms_total: 2,
                atoms_changed: 1,
                handlers: Vec::new(),
                change_labels: vec![lusid_apply_stdio::ChangeLabel {
                    atom: motd.key.clone(),
                    kind: lusid_resource::ChangeKind::Removed,
                    summary: "File::Remove(path = /etc/motd)".to_owned(),
                }],
                truncated_count: 0,
            },
        };
        assert_eq!(
            said(ready),
            "[removals ready] 1 of 2 thing(s) the description stopped naming are there to \
             remove: file:/etc/motd: File::Remove(path = /etc/motd)"
        );
        let operations = AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Removal,
            operations: Vec::new(),
        };
        assert_eq!(
            said(operations),
            "[epoch] #0 (removal, before the first resource epoch): 0 operation(s)"
        );
        let removed = AppUpdate::Removal(lusid_apply_stdio::Removal {
            key: motd.key,
            paths: motd.paths,
            came: lusid_apply_stdio::RemovalCame::Removed {},
        });
        assert_eq!(
            said(removed),
            "[removal] removed file:/etc/motd (web/motd), which lusid made and the \
             description stopped naming"
        );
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

    /// An apply refused beside one in flight is said by its own kind, and
    /// its message names the run in flight.
    #[test]
    fn digest_of_an_apply_refused_beside_one_in_flight_names_the_kind() {
        let message = "the run's record cannot be kept: the apply 20261206-023643-123-apply is \
                       in flight on this machine as this user";
        let line = digest(
            &ended(RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::ApplyInFlight {
                        run: "20261206-023643-123-apply".parse().unwrap(),
                    },
                    message: message.into(),
                },
            }),
            &AppView::default(),
        )
        .unwrap();
        assert_eq!(line, format!("run failed (apply-in-flight): {message}"));
    }

    /// A plan error's line gives where it is before the message: the file,
    /// then the line and the column where the error has a span.
    #[test]
    fn digest_failed_plan_gives_the_file_and_the_place() {
        let failed = |span| {
            let error = RunError {
                kind: RunErrorKind::Plan {
                    file: "plan.lusid".into(),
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
            "run failed (plan): plan.lusid:7:14: Failed to load plan source"
        );
        assert_eq!(
            failed(None),
            "run failed (plan): plan.lusid: Failed to load plan source"
        );
    }

    /// A host-path error is placed as a plan error is where a plan file
    /// writes its source, and its message stands alone where none does.
    #[test]
    fn digest_failed_host_path_gives_the_file_and_the_place_where_it_has_them() {
        let failed = |file: Option<&str>, span| {
            let error = RunError {
                kind: RunErrorKind::HostPath {
                    file: file.map(Into::into),
                    span,
                },
                message: "source host-path files/motd was not found".into(),
            };
            digest(&ended(RunEnding::Failed { error }), &AppView::default()).unwrap()
        };
        let span = SourceSpan {
            start: SourcePosition {
                line: 9,
                column: 15,
            },
            end: SourcePosition {
                line: 9,
                column: 30,
            },
        };
        assert_eq!(
            failed(Some("plans/web.lusid"), Some(span)),
            "run failed (host-path): plans/web.lusid:9:15: source host-path files/motd was not found"
        );
        assert_eq!(
            failed(Some("plans/web.lusid"), None),
            "run failed (host-path): plans/web.lusid: source host-path files/motd was not found"
        );
        assert_eq!(
            failed(None, None),
            "run failed (host-path): source host-path files/motd was not found"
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

    /// A stream cut by its session's close is no failed run: the close
    /// says nothing of the run, its worker's. One whose worker was seen to
    /// end is.
    #[test]
    fn a_stream_cut_with_no_word_of_its_worker_s_end_is_not_called_a_failed_run() {
        let cut = Err(StreamError::NoFinalEvent);
        let failed = "run failed: the worker's stream ended with no final event";

        let not_reported = Err(TuiError::Worker(WorkerFailure::NoStatus));
        assert_eq!(cut_stream_line(&cut, &not_reported), None);

        // A worker that exited, cleanly or not, was seen to end.
        let exited = Err(TuiError::Worker(WorkerFailure::Exited { code: 101 }));
        assert_eq!(cut_stream_line(&cut, &exited).as_deref(), Some(failed));
        assert_eq!(cut_stream_line(&cut, &Ok(())).as_deref(), Some(failed));
        // A whole stream has no such line, however its worker ended.
        assert_eq!(cut_stream_line(&Ok(()), &not_reported), None);
        assert_eq!(cut_stream_line(&Ok(()), &Ok(())), None);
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

    /// The log shows an output's chunks as they come, so it says where
    /// the stream takes no more of them, and how much it left out before
    /// the output's end.
    #[test]
    fn digest_says_where_an_output_is_cut_and_how_much_of_it_was_left_out() {
        let line = |update: AppUpdate| digest(&update, &AppView::default()).unwrap();
        assert_eq!(
            line(AppUpdate::OperationApplyOutputCut {
                index: (0, 1),
                stream: OutputStream::Stdout,
            }),
            "[op 0.1 cut] stdout past here is left out, but for its end, which comes when the \
             operation ends"
        );
        assert_eq!(
            line(AppUpdate::OperationApplyOutputLeftOut {
                index: (0, 1),
                stream: OutputStream::Stderr,
                chunks: 90_152,
                bytes: 538_805,
            }),
            "[op 0.1 left out] 538805 byte(s) of stderr were left out, in 90152 chunk(s), and \
             its end follows"
        );
        assert_eq!(
            line(AppUpdate::OperationApplyOutputLeftOut {
                index: (0, 1),
                stream: OutputStream::Stdout,
                chunks: 0,
                bytes: 0,
            }),
            "[op 0.1 left out] nothing of stdout was left out, and its end follows"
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
