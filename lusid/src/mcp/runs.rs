//! What the two tools that read a machine's records return: a [`Row`] for
//! each run of a listing, and for one run its events from a cursor, each as
//! an [`Entry`], with how the run [`Ended`].
//!
//! A record holds its run's stream, and a tool returns only what is worth
//! an agent's reading of it:
//!
//! - **None of what an operation printed.** An entry counts the chunks and
//!   the bytes an operation printed, and holds no byte of them: the output
//!   tool returns them, for the operation an entry names ([`super::output`]).
//! - **No tree.** A tree is larger than the list's bound, so an entry
//!   counts what it holds.
//! - **An epoch counted from 1**, as the plain log's line for the final
//!   event counts one. The stream counts from 0.
//!
//! A read from a cursor is of a part of the record, within a bound, and is
//! folded as its lines arrive, by [`Events`]. So what a call moves of a
//! record, and what a tool keeps of it, is bounded whatever the record's
//! length.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use serde::Serialize;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::AsyncWrite;

use lusid_apply::Gone;
use lusid_apply_stdio::{
    AbortedBy, AnotherPlan, AppUpdate, Carried, CarriedOn, Difference, Dropped, EpochAsk,
    ListCheck, ListedRun, OutputStream, PackageDifference, Phase, RecordNotRead, Removal,
    RemovalCame, RunEnding, RunErrorKind, RunName, Sequenced, Side, Taken, ToldBy, Unapproved,
    VersionList, WhyLeft, WrittenLock, fold_owed,
};
use lusid_plan::{PlanPath, SelectionName};
use lusid_render::{DiffOptions, Render, render_change};
use lusid_resource::{AtomKey, ChangeKind, ResourceChangeTrait, VersionStep};

use super::bound::{self, Cut};
use super::{Counts, Shortened, UnnamedShown, counts, ending_word, shorten, with_place};
use crate::tui::{PassedTo, count_tree_leaves, kind_word};

/// One run of a machine, as the history tool lists it: what `lusid runs
/// <machine> --json` holds of the run, flat, with how it ended in words of
/// a bounded length. The message of a failed run and the differences of one
/// that stopped are the events tool's to give.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Row {
    /// The run's name, which the events tool takes.
    run: RunName,

    /// What the run is: `apply`, `preview` or `parse`.
    kind: &'static str,

    /// When the run began, and `None` for a record with no first line.
    began: Option<String>,

    /// The plan file the run was given, by its name, cut where it is over
    /// [`bound::MAX_TEXT_BYTES`], which `shortened` then says.
    plan: Option<String>,

    /// The names of the part of the plan the run covers, and none for the
    /// whole plan. None too where the names are over
    /// [`bound::MAX_TEXT_BYTES`] together, which `shortened` then says: a
    /// name is whole or it is no name, so the list is left out whole.
    selection: Vec<SelectionName>,

    /// The digest of the change set an apply was held to.
    change_set: Option<String>,

    /// How the run ended, and `None` for a run that has not.
    ended: Option<HowEnded>,

    /// Whether the run is in flight. A run that has not ended and is not
    /// in flight did not end.
    in_flight: bool,

    /// Why the record does not read as this lusid's stream.
    unread: Option<String>,

    /// The `plan` and the `unread`, where each was cut to fit
    /// [`bound::MAX_TEXT_BYTES`], and the `selection`, where it was left
    /// out.
    shortened: Vec<Shortened>,
}

/// How a run ended, in words of a bounded length.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct HowEnded {
    /// When the final event was written.
    at: String,

    /// `succeeded`, `failed`, `aborted` or `needs-approval`.
    how: &'static str,

    /// Whether a run that succeeded changed anything.
    had_changes: Option<bool>,

    /// The kind of a failed run's error, as the plain log names it.
    kind: Option<&'static str>,

    /// The epoch a run stopped at, counted from 1: one that was aborted,
    /// needs approval or is not as approved.
    epoch: Option<usize>,

    /// Where an aborted run stood, in the words of `AbortedAt::words`, as
    /// `before its probes`. Every form has a longest length: an
    /// operation's index is two numbers, and the other forms are fixed.
    stood: Option<String>,

    /// What stopped an aborted run: `no`, `not-an-answer`, `cancel` or
    /// `signal`.
    by: Option<&'static str>,
}

/// A time as a line of the stream holds one, to the millisecond.
fn time(at: impl std::fmt::Display) -> String {
    format!("{at:.3}")
}

/// What a listing says of one run, as the history tool returns it. So
/// that no row is over the list's bound by itself, and keeps every older
/// run out of the list with it, each text of any length is held to
/// [`bound::MAX_TEXT_BYTES`], and the row says so: a long plan name and a
/// long `unread` are cut, and a selection of a great many names is left
/// out. Three such texts and the words of a bounded length are under 13
/// KiB.
pub(super) fn row(listed: &ListedRun) -> Result<Row, serde_json::Error> {
    let mut shortened = Vec::new();
    let unread = listed.unread.as_deref();
    let (plan, mut selection, change_set) = match &listed.started {
        Some(start) => (
            Some(start.plan.clone()),
            start.selection.clone(),
            start.change_set.clone(),
        ),
        None => (None, Vec::new(), None),
    };
    let bytes = serde_json::to_string(&selection)?.len();
    if bytes > bound::MAX_TEXT_BYTES {
        selection.clear();
        shortened.push(Shortened {
            field: "selection",
            bytes,
        });
    }
    Ok(Row {
        run: listed.run.clone(),
        kind: listed.run.kind().word(),
        began: listed.began.map(time),
        plan: plan.map(|plan| shorten("plan", &plan, &mut shortened)),
        selection,
        change_set,
        ended: ended_of(listed),
        in_flight: listed.in_flight,
        unread: unread.map(|why| shorten("unread", why, &mut shortened)),
        shortened,
    })
}

/// How a listed run ended, as its row says it, and `None` for one that
/// has not.
pub(super) fn ended_of(listed: &ListedRun) -> Option<HowEnded> {
    let ended = listed.ended.as_ref()?;
    Some(how_ended(time(ended.at), &ended.ending))
}

/// How the run whose final event was written at `at` ended.
fn how_ended(at: String, ending: &RunEnding) -> HowEnded {
    let (had_changes, kind, epoch, stood, by) = match ending {
        RunEnding::Succeeded { had_changes } => (Some(*had_changes), None, None, None, None),
        RunEnding::Failed { error } => {
            let epoch = match &error.kind {
                RunErrorKind::NotAsApproved { resource_epoch, .. }
                | RunErrorKind::OffTheList {
                    check: ListCheck::Epoch { resource_epoch },
                    ..
                } => Some(resource_epoch + 1),
                _ => None,
            };
            (None, Some(kind_word(&error.kind)), epoch, None, None)
        }
        RunEnding::Aborted {
            resource_epoch,
            at: place,
            by,
        } => (
            None,
            None,
            Some(resource_epoch + 1),
            Some(place.words()),
            Some(aborted_word(*by)),
        ),
        RunEnding::NeedsApproval { resource_epoch, .. } => {
            (None, None, Some(resource_epoch + 1), None, None)
        }
    };
    HowEnded {
        at,
        how: ending_word(ending),
        had_changes,
        kind,
        epoch,
        stood,
        by,
    }
}

/// What stopped an aborted run, in a word a caller can branch on.
fn aborted_word(by: AbortedBy) -> &'static str {
    match by {
        AbortedBy::No => "no",
        AbortedBy::NotAnAnswer => "not-an-answer",
        AbortedBy::Cancel => "cancel",
        AbortedBy::Signal => "signal",
    }
}

/// How a run ended, as the events tool returns it beside its list: what a
/// listing's row says, and what a row leaves out.
#[derive(Debug, PartialEq, Serialize)]
struct Ended {
    /// The final event's sequence number: the record's last.
    seq: u64,

    #[serde(flatten)]
    how: HowEnded,

    /// A failed run's message, with where the error is before it, cut to
    /// [`bound::MAX_TEXT_BYTES`].
    message: Option<String>,

    /// Which ask nobody answered, `epoch` or `unknown`, in a run that
    /// needs approval.
    ask: Option<&'static str>,

    /// What a run held to a change set found other than was approved,
    /// where it stopped on that, as many as fit
    /// [`bound::MAX_ITEM_BYTES`].
    differences: Vec<Value>,

    /// What was cut from `differences`.
    differences_cut: Option<Cut>,

    /// The items whose `on_change` handlers the run leaves owed, each by
    /// its path, in the order they came to be owed: a fold of the whole
    /// record, whatever the cursor. As many as fit
    /// [`bound::MAX_ITEM_BYTES`] together with `differences`.
    owed: Vec<Value>,

    /// What was cut from `owed`.
    owed_cut: Option<Cut>,

    /// What told the run to stop, `cancel` or `signal`, where the record
    /// says that something did: a fold of the whole record, whatever the
    /// cursor. A run that was told and did not end as aborted was told
    /// too late: it had nothing more to start, or it failed first.
    told_to_stop: Option<&'static str>,

    /// The `message`, where it was cut.
    shortened: Vec<Shortened>,
}

/// One atom that a run found other than its change set approved, or
/// one package of an upgrade that it found so.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct DifferenceEntry<'ending> {
    /// The atom's key.
    atom: &'ending AtomKey,

    /// How it differs, by the name the stream gives the difference.
    difference: &'static str,

    /// The difference's mark: whether the approved answer was a
    /// prediction. `None` where there is none.
    predicted: Option<bool>,

    /// The item whose handlers the atom fires where no approval covers
    /// it, for a difference of handlers.
    item: Option<&'ending PlanPath>,

    /// For a difference of an upgrade, the package the entry is of, as
    /// its manager names it.
    package: Option<&'ending str>,

    /// What the approved upgrade named for that package, the version
    /// installed and the version to install, and whether the upgrade
    /// leaves the package where it is. `None` where it did not name
    /// the package, and for any other difference.
    approved: Option<&'ending VersionStep>,

    /// What the upgrade the run found names for that package. `None`
    /// where the package waits no longer, and for any other difference.
    found: Option<&'ending VersionStep>,
}

/// The entries of one difference: one, but for an upgrade's, which is
/// an entry for each of its packages. So no entry is longer than a
/// package's name and four versions make it, and a list that is cut is
/// cut at a whole package.
fn difference_entries<'ending>(unapproved: &'ending Unapproved) -> Vec<DifferenceEntry<'ending>> {
    let (difference, item) = match &unapproved.difference {
        Difference::Change { .. } => ("Change", None),
        Difference::NoChange {} => ("NoChange", None),
        Difference::OtherChange { .. } => ("OtherChange", None),
        Difference::WasUnknown {} => ("WasUnknown", None),
        Difference::Handlers { item } => ("Handlers", Some(item)),
        Difference::Removal {} => ("Removal", None),
        Difference::NoRemoval {} => ("NoRemoval", None),
        Difference::OtherRemoval {} => ("OtherRemoval", None),
        Difference::OtherUpgrade { .. } => ("OtherUpgrade", None),
    };
    let entry = |package: Option<&'ending PackageDifference>| DifferenceEntry {
        atom: &unapproved.atom,
        difference,
        predicted: unapproved.difference.predicted(),
        item,
        package: package.map(|package| package.package.as_str()),
        approved: package.and_then(|package| package.approved.as_ref()),
        found: package.and_then(|package| package.found.as_ref()),
    };
    match unapproved.packages() {
        [] => vec![entry(None)],
        packages => packages.iter().map(Some).map(entry).collect(),
    }
}

/// Why a removal left its thing, as a tool's result says it.
pub(super) fn why_left_word(why: WhyLeft) -> &'static str {
    match why {
        WhyLeft::NotAsWritten => "not-as-written",
        WhyLeft::KeyFileNotAsWritten => "key-file-not-as-written",
        WhyLeft::NothingRecorded => "nothing-recorded",
        WhyLeft::NotEmpty => "not-empty",
        WhyLeft::NotADirectory => "not-a-directory",
        WhyLeft::Shipped => "shipped",
    }
}

/// How the run ended whose final event is the line `seq`, written at `at`,
/// which leaves the handlers of `owed` owed, and which `told` told to
/// stop, where its record says that something did.
fn ended(
    seq: u64,
    at: String,
    ending: &RunEnding,
    owed: &[PlanPath],
    told: Option<ToldBy>,
) -> Result<Ended, serde_json::Error> {
    let mut shortened = Vec::new();
    let (message, ask, found): (_, _, &[Unapproved]) = match ending {
        RunEnding::Succeeded { .. } | RunEnding::Aborted { .. } => (None, None, &[]),
        RunEnding::Failed { error } => {
            let message = shorten("message", &with_place(error), &mut shortened);
            let found = match &error.kind {
                RunErrorKind::NotAsApproved { differences, .. } => differences.as_slice(),
                _ => &[],
            };
            (Some(message), None, found)
        }
        RunEnding::NeedsApproval {
            ask, differences, ..
        } => (None, Some(ask_word(*ask)), differences.as_slice()),
    };
    let found = Unapproved::upgrades_last(found);
    let found: Vec<DifferenceEntry> = found.into_iter().flat_map(difference_entries).collect();
    // The two lists are within the one bound together, so that the events
    // beside them have room for an entry: the differences leave room for
    // the brackets of an empty `owed`.
    let (differences, differences_cut) = bound::fit(&found, bound::MAX_ITEM_BYTES - 2)?;
    let differences_bytes = serde_json::to_string(&differences)?.len();
    let room = bound::MAX_ITEM_BYTES.saturating_sub(differences_bytes);
    let (owed, owed_cut) = bound::fit(owed, room)?;
    Ok(Ended {
        seq,
        how: how_ended(at, ending),
        message,
        ask,
        differences,
        differences_cut,
        owed,
        owed_cut,
        told_to_stop: told.map(told_word),
        shortened,
    })
}

/// What told a run to stop, in a word.
fn told_word(by: ToldBy) -> &'static str {
    match by {
        ToldBy::Cancel => "cancel",
        ToldBy::Signal => "signal",
    }
}

/// Which ask it is, in a word.
fn ask_word(ask: EpochAsk) -> &'static str {
    match ask {
        EpochAsk::Epoch => "epoch",
        EpochAsk::Unknown => "unknown",
        EpochAsk::Sudo => "sudo-password",
        EpochAsk::Removals => "removals",
    }
}

/// One entry of the events tool's list: one event of the record, or for
/// [`EventEntry::OperationOutput`] each chunk an operation printed from
/// `seq` through its `through`. So every line of the record from the
/// cursor on stands in one entry, and in no other.
#[derive(Debug, PartialEq, Serialize)]
struct Entry {
    /// The event's sequence number: its line's place in the record.
    seq: u64,

    /// When the line was written.
    at: String,

    #[serde(flatten)]
    event: EventEntry,

    /// Each text of the entry that was cut to [`bound::MAX_TEXT_BYTES`].
    shortened: Vec<Shortened>,
}

impl Entry {
    /// The sequence number of the last line the entry stands for.
    fn last_seq(&self) -> u64 {
        match &self.event {
            EventEntry::OperationOutput { through, .. } => *through,
            _ => self.seq,
        }
    }
}

/// What an entry holds of its event, under the event's name in the stream.
/// An atom is named by its key and an operation as the plain log names
/// one, `0.1`: its epoch of operations and its place in it. A count's key
/// says what it counts and ends in `_total`, or in what it counts of them,
/// as `atoms_changed`: the bare `atoms` is a list of keys wherever lusid
/// writes it.
#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "event")]
enum EventEntry {
    StreamVersion {
        version: u32,
    },

    RunStarted {
        run: RunName,
        kind: &'static str,
        plan: String,
        selection: Vec<SelectionName>,
        change_set: Option<String>,
    },

    /// The plan as it was read: how many items it holds.
    ResourceParams {
        items_total: usize,
    },

    PipelineInfo {
        epochs_total: usize,
    },

    ResourcesStart {},

    /// The tree of atoms: how many it holds. The plan tree tool returns a
    /// plan's tree.
    ResourcesNode {
        atoms_total: usize,
    },

    ResourcesComplete {},

    /// The part of the plan a run of a selection covers: how many atoms
    /// its names name, and how many more were pulled in.
    RunCovers {
        atoms_selected: usize,
        atoms_pulled_in: usize,
    },

    /// What a run told a side leaves: the side it applies, and how many
    /// atoms it leaves to the other.
    RunLeaves {
        side: Side,
        atoms_left: usize,
    },

    ResourceStatesNodeStart {
        atom: AtomKey,
    },

    ResourceStatesNodeComplete {
        atom: AtomKey,
        state: String,
    },

    /// `kind` and `change` are `None` for an atom that is as the plan
    /// wants it. The change is as the preview tool shows one.
    ResourceChangesNode {
        atom: AtomKey,
        kind: Option<ChangeKind>,
        change: Option<String>,
    },

    /// What the atom wants that the run leaves, as the plain log says
    /// it: what a machine that is not booted cannot give it, or the
    /// packages an upgrade item leaves where they are.
    ResourceLeftOffline {
        atom: AtomKey,
        left: String,
    },

    OperationsNode {
        atom: AtomKey,
        operations_total: usize,
    },

    /// The items whose `on_change` handlers have come to be owed, each by
    /// its path.
    HandlersOwed {
        items: Vec<PlanPath>,
    },

    /// The items whose `on_change` handlers are settled, each by its path.
    HandlersSettled {
        items: Vec<PlanPath>,
    },

    /// What an apply carried in: the items of its own plan file and
    /// those of other plan files whose handlers the apply before left
    /// owed, each with the run that left it, and the record it could not
    /// read for them.
    HandlersCarriedIn {
        items: Vec<Carried>,
        of_other_plans: Vec<CarriedOn>,
        not_read: Option<RecordNotRead>,
    },

    /// The items a run carried in whose handlers it drops, each by its
    /// path with why.
    HandlersDropped {
        items: Vec<Dropped>,
    },

    /// The run's managed set names another plan file than the run's own
    /// as the last that wrote it: the set's name, the plan file it
    /// `named` and the run's own `plan`.
    SetNamesAnotherPlan {
        set: String,
        named: String,
        plan: String,
    },

    /// A preview that writes its machine's lock read the lock off the
    /// machine. The lock's text is left out: each source it holds at no
    /// instant, and each package it does not hold.
    LockWritten {
        no_instant: Vec<String>,
        in_no_index: Vec<String>,
    },

    /// What the run's managed set holds that the plan stopped naming:
    /// the keys an apply forgets and those that wait on an undo, each
    /// list cut to its bound.
    SetHoldsUnnamed(UnnamedShown),

    /// What came of the removal of one thing lusid made that the plan
    /// stopped naming: `removed`, `nothing-there`, `held-by-others`, with
    /// the `sets` that hold the key, `left` or, from a preview,
    /// `would-be-left`. The last two are of a thing still there that is
    /// not lusid's to remove, and `why` says which: `not-as-written`,
    /// `key-file-not-as-written` of an apt repository's key file,
    /// `nothing-recorded` where the set holds nothing to tell by,
    /// `not-empty` of a directory that holds something, or
    /// `not-a-directory` where what is at a directory's path is none.
    Removal {
        key: AtomKey,
        paths: Vec<PlanPath>,
        came: &'static str,
        sets: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        why: Option<&'static str>,
    },

    /// A package manager's version list, `apt`'s, `pacman`'s, `brew`'s or
    /// `winget`'s, taken `before` the run's first package change or
    /// `after` its last. The list is left out: how many packages it
    /// holds.
    VersionList {
        manager: &'static str,
        taken: &'static str,
        packages_total: usize,
    },

    /// The run was told to stop, and by what: `cancel` or `signal`.
    RunToldToStop {
        by: &'static str,
    },

    /// The `on_change` operations an epoch starts none of, since the
    /// machine is not booted: a line for each, as lusid shows it to a
    /// person.
    OperationsLeftOffline {
        epoch: usize,
        operations: String,
    },

    /// An epoch of operations: a line for each, its name and then the
    /// operation as lusid shows it to a person.
    OperationsApplyEpochAdded {
        epoch: usize,
        phase: &'static str,
        operations: String,
    },

    OperationApplyStart {
        operation: String,
    },

    /// What one operation printed, from this entry's `seq` through
    /// `through`: how much, and none of it.
    OperationOutput {
        through: u64,
        operation: String,
        stdout: Printed,
        stderr: Printed,
    },

    OperationApplyComplete {
        operation: String,
        error: Option<String>,
    },

    ResourceApplyFailed {
        atom: AtomKey,
        error: String,
    },

    EpochReady {
        epoch: usize,
        ask: &'static str,
        atoms_total: usize,
        atoms_changed: usize,
        handlers_total: usize,
    },

    /// `sudo` asked the run for a password, with this prompt, and
    /// `after_wrong_password` says whether it asks again, after a wrong
    /// one. The entry leaves the ask's token out, and no entry holds a
    /// password.
    SudoAsks {
        prompt: String,
        after_wrong_password: bool,
    },

    /// The changes an epoch applied with no approval, since the machine
    /// is not booted and the preview could not know them: how many, the
    /// keys of those the event names, and how many handlers they fire.
    UnknownsAppliedOffline {
        epoch: usize,
        atoms_total: usize,
        atoms_changed: usize,
        atoms: Vec<AtomKey>,
        handlers_total: usize,
    },

    /// A preview's change set: what names it and how much it holds. The
    /// preview tool returns a change set's entries.
    ChangeSet {
        digest: String,
        counts: Counts,
        selection: Vec<SelectionName>,
    },

    /// The final event. The result's `ended` says the rest.
    RunEnded {
        how: &'static str,
    },

    /// An event whose entry is over [`bound::MAX_ITEM_BYTES`] by itself,
    /// as one that holds a great many names: its name, and how long its
    /// entry would be. So no entry keeps a cursor from moving on.
    TooLong {
        of: String,
        bytes: usize,
    },
}

/// How much an operation printed on one of its two streams, as the record
/// holds it, and what the record says it does not hold.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
struct Printed {
    /// How many chunks: an operation's output is cut at each newline and
    /// each carriage return, and where a line is longer than a chunk may
    /// be.
    chunks: usize,

    /// How many bytes they hold together.
    bytes: usize,

    /// Whether the stream said, among these lines, that it takes no more
    /// of the output as it comes: the output is past what the stream
    /// holds of one, and only its end is still to come.
    cut: bool,

    /// How much of the output the stream said it left out, among these
    /// lines. The chunks after that word are the output's end.
    left_out: Option<LeftOut>,
}

/// How much of an output the stream does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct LeftOut {
    chunks: u64,
    bytes: u64,
}

/// What one line of the record says of an operation's output.
#[derive(Clone, Copy)]
enum Said {
    /// A chunk of this many bytes.
    Chunk(usize),
    Cut,
    LeftOut(LeftOut),
}

impl Printed {
    /// Count what one more line says of the output.
    fn take(&mut self, said: Said) {
        match said {
            Said::Chunk(bytes) => {
                self.chunks += 1;
                self.bytes += bytes;
            }
            Said::Cut => self.cut = true,
            Said::LeftOut(left_out) => self.left_out = Some(left_out),
        }
    }
}

/// The entry of one line that says something of an operation's output:
/// what the line says, counted on the output it is about.
fn output_entry(seq: u64, index: (usize, usize), stream: OutputStream, said: Said) -> EventEntry {
    let (mut stdout, mut stderr) = (Printed::default(), Printed::default());
    match stream {
        OutputStream::Stdout => stdout.take(said),
        OutputStream::Stderr => stderr.take(said),
    }
    EventEntry::OperationOutput {
        through: seq,
        operation: operation_name(index),
        stdout,
        stderr,
    }
}

/// What `event` says of an operation's output, with the operation and
/// which of its two outputs, where it is one of the events that say
/// something of one. [`Events`] reads it to count a line into the entry
/// of the lines before it, and [`event_entry`] makes the entry of each
/// such event, so a new one gets its arm in both.
fn said_of_output(event: &AppUpdate) -> Option<((usize, usize), OutputStream, Said)> {
    match event {
        AppUpdate::OperationApplyStdout { index, stdout } => {
            Some((*index, OutputStream::Stdout, Said::Chunk(stdout.len())))
        }
        AppUpdate::OperationApplyStderr { index, stderr } => {
            Some((*index, OutputStream::Stderr, Said::Chunk(stderr.len())))
        }
        AppUpdate::OperationApplyOutputCut { index, stream } => Some((*index, *stream, Said::Cut)),
        AppUpdate::OperationApplyOutputLeftOut {
            index,
            stream,
            chunks,
            bytes,
        } => {
            let left_out = LeftOut {
                chunks: *chunks,
                bytes: *bytes,
            };
            Some((*index, *stream, Said::LeftOut(left_out)))
        }
        _ => None,
    }
}

/// The name of the operation at `index`, as the plain log gives it.
pub(super) fn operation_name((epoch, place): (usize, usize)) -> String {
    format!("{epoch}.{place}")
}

/// What an entry holds of `event`, with each text that was cut noted in
/// `shortened`. A chunk of an operation's output is no entry of its own:
/// [`Events`] counts it into one.
fn event_entry(seq: u64, event: AppUpdate, shortened: &mut Vec<Shortened>) -> EventEntry {
    match event {
        AppUpdate::StreamVersion { version } => EventEntry::StreamVersion { version },
        AppUpdate::RunStarted(start) => EventEntry::RunStarted {
            kind: start.kind.word(),
            run: start.run,
            plan: start.plan,
            selection: start.selection,
            change_set: start.change_set,
        },
        AppUpdate::ResourceParams { resource_params } => EventEntry::ResourceParams {
            items_total: count_tree_leaves(&resource_params),
        },
        AppUpdate::PipelineInfo {
            resource_epochs_total,
            ..
        } => EventEntry::PipelineInfo {
            epochs_total: resource_epochs_total,
        },
        AppUpdate::ResourcesStart {} => EventEntry::ResourcesStart {},
        AppUpdate::ResourcesNode { tree } => EventEntry::ResourcesNode {
            atoms_total: count_tree_leaves(&tree),
        },
        AppUpdate::ResourcesComplete {} => EventEntry::ResourcesComplete {},
        AppUpdate::RunCovers { covered } => {
            let pulled_in = covered.iter().filter(|entry| entry.pulled_in).count();
            EventEntry::RunCovers {
                atoms_selected: covered.len() - pulled_in,
                atoms_pulled_in: pulled_in,
            }
        }
        AppUpdate::RunLeaves { side, atoms } => EventEntry::RunLeaves {
            side,
            atoms_left: atoms.len(),
        },
        AppUpdate::ResourceStatesNodeStart { atom } => EventEntry::ResourceStatesNodeStart { atom },
        AppUpdate::ResourceStatesNodeComplete { atom, state } => {
            let state = state.render().to_plain_string();
            EventEntry::ResourceStatesNodeComplete {
                atom,
                state: shorten("state", &state, shortened),
            }
        }
        AppUpdate::ResourceChangesNode { atom, change } => {
            let kind = change.as_ref().map(ResourceChangeTrait::kind);
            let change = change.map(|change| {
                let text = render_change(&change, DiffOptions::default()).to_plain_string();
                shorten("change", &text, shortened)
            });
            EventEntry::ResourceChangesNode { atom, kind, change }
        }
        // An upgrade's packages are as many as the machine's.
        AppUpdate::ResourceLeftOffline { atom, left } => EventEntry::ResourceLeftOffline {
            atom,
            left: shorten("left", &left.to_string(), shortened),
        },
        AppUpdate::OperationsNode { atom, operations } => EventEntry::OperationsNode {
            atom,
            operations_total: count_tree_leaves(&operations),
        },
        AppUpdate::HandlersOwed { items } => EventEntry::HandlersOwed { items },
        AppUpdate::HandlersSettled { items } => EventEntry::HandlersSettled { items },
        AppUpdate::HandlersCarriedIn {
            items,
            of_other_plans,
            not_read,
        } => EventEntry::HandlersCarriedIn {
            items,
            of_other_plans,
            not_read,
        },
        AppUpdate::HandlersDropped { items } => EventEntry::HandlersDropped { items },
        AppUpdate::SetNamesAnotherPlan(AnotherPlan { set, named, plan }) => {
            EventEntry::SetNamesAnotherPlan { set, named, plan }
        }
        AppUpdate::LockWritten(WrittenLock {
            lock: _,
            no_instant,
            in_no_index,
        }) => EventEntry::LockWritten {
            no_instant,
            in_no_index,
        },
        AppUpdate::SetHoldsUnnamed(unnamed) => {
            EventEntry::SetHoldsUnnamed(UnnamedShown::of(&unnamed))
        }
        AppUpdate::Removal(Removal { key, paths, came }) => {
            let (came, sets, why) = match came {
                RemovalCame::Removed {} => ("removed", Vec::new(), None),
                RemovalCame::NothingThere {} => ("nothing-there", Vec::new(), None),
                RemovalCame::HeldByOthers { sets } => ("held-by-others", sets, None),
                RemovalCame::Left { why, dropped } => {
                    let came = if dropped { "left" } else { "would-be-left" };
                    (came, Vec::new(), Some(why_left_word(why)))
                }
                RemovalCame::InUse {} => ("in-use", Vec::new(), None),
            };
            EventEntry::Removal {
                key,
                paths,
                came,
                sets,
                why,
            }
        }
        AppUpdate::VersionList(VersionList {
            manager,
            taken,
            packages,
        }) => EventEntry::VersionList {
            manager: manager.word(),
            taken: match taken {
                Taken::Before => "before",
                Taken::After => "after",
            },
            packages_total: packages.len(),
        },
        AppUpdate::RunToldToStop { by } => EventEntry::RunToldToStop { by: told_word(by) },
        AppUpdate::OperationsLeftOffline {
            resource_epoch,
            operations,
        } => {
            let lines: Vec<String> = operations
                .iter()
                .map(|operation| operation.render().to_plain_string())
                .collect();
            EventEntry::OperationsLeftOffline {
                epoch: resource_epoch + 1,
                operations: shorten("operations", &lines.join("\n"), shortened),
            }
        }
        AppUpdate::OperationsApplyEpochAdded {
            epoch_index,
            resource_epoch,
            phase,
            operations,
        } => {
            let lines: Vec<String> = operations
                .iter()
                .enumerate()
                .map(|(place, operation)| {
                    let name = operation_name((epoch_index, place));
                    format!("{name} {}", operation.render().to_plain_string())
                })
                .collect();
            EventEntry::OperationsApplyEpochAdded {
                epoch: resource_epoch + 1,
                phase: match phase {
                    Phase::Change => "change",
                    Phase::OnChange => "on-change",
                    Phase::Removal => "removal",
                },
                operations: shorten("operations", &lines.join("\n"), shortened),
            }
        }
        AppUpdate::OperationApplyStart { index } => EventEntry::OperationApplyStart {
            operation: operation_name(index),
        },
        AppUpdate::OperationApplyStdout { index, stdout } => {
            output_entry(seq, index, OutputStream::Stdout, Said::Chunk(stdout.len()))
        }
        AppUpdate::OperationApplyStderr { index, stderr } => {
            output_entry(seq, index, OutputStream::Stderr, Said::Chunk(stderr.len()))
        }
        AppUpdate::OperationApplyOutputCut { index, stream } => {
            output_entry(seq, index, stream, Said::Cut)
        }
        AppUpdate::OperationApplyOutputLeftOut {
            index,
            stream,
            chunks,
            bytes,
        } => output_entry(seq, index, stream, Said::LeftOut(LeftOut { chunks, bytes })),
        AppUpdate::OperationApplyComplete { index, error } => EventEntry::OperationApplyComplete {
            operation: operation_name(index),
            error: error.map(|error| shorten("error", &error, shortened)),
        },
        AppUpdate::ResourceApplyFailed { atom, error } => EventEntry::ResourceApplyFailed {
            atom,
            error: shorten("error", &error, shortened),
        },
        // The entry leaves the ask's token out: no tool answers an ask.
        AppUpdate::EpochReady {
            resource_epoch,
            summary,
            ..
        } => EventEntry::EpochReady {
            epoch: resource_epoch + 1,
            ask: ask_word(summary.ask),
            atoms_total: summary.atoms_total,
            atoms_changed: summary.atoms_changed,
            handlers_total: summary.handlers.len(),
        },
        AppUpdate::SudoAsks {
            prompt,
            after_wrong_password,
            ..
        } => EventEntry::SudoAsks {
            prompt: shorten("prompt", &prompt, shortened),
            after_wrong_password,
        },
        AppUpdate::UnknownsAppliedOffline {
            resource_epoch,
            summary,
        } => EventEntry::UnknownsAppliedOffline {
            epoch: resource_epoch + 1,
            atoms_total: summary.atoms_total,
            atoms_changed: summary.atoms_changed,
            // The worker cuts the event's list of changes
            // (`EpochSummary::truncated_count`), so this one is bounded
            // as it comes.
            atoms: summary
                .change_labels
                .into_iter()
                .map(|label| label.atom)
                .collect(),
            handlers_total: summary.handlers.len(),
        },
        AppUpdate::ChangeSet(change_set) => EventEntry::ChangeSet {
            digest: change_set.digest().to_owned(),
            counts: counts(&change_set),
            selection: change_set.selection().to_vec(),
        },
        AppUpdate::RunEnded(ending) => EventEntry::RunEnded {
            how: ending_word(&ending),
        },
    }
}

/// Why a read of a run's events gives no result. Its message is a tool
/// error's text.
#[derive(Error, Debug)]
pub(super) enum EventsError {
    /// The record holds no line just before the cursor, so the cursor is
    /// past what the record holds. No result of the tool gave it: ask from
    /// 0, or from a result's `next`.
    #[error(
        "the record of the run {run} holds no line {before}, so {from} is no cursor of it: \
         ask from 0, or from the `next` of a result"
    )]
    NoSuchCursor {
        run: RunName,
        from: u64,
        before: u64,
    },

    /// A line that `lusid` passed on as an event of the record does not
    /// read as one here, or its entry cannot be written: a fault of
    /// lusid's.
    #[error("a line of the record could not be read into the result: {0}")]
    Fault(#[source] serde_json::Error),

    /// The result could not be written as JSON.
    #[error("failed to encode the events as JSON: {0}")]
    Json(#[source] serde_json::Error),
}

/// The fold of one read of a run's record from a cursor: it is written a
/// part of the record, as the worker's reading mode writes one within a
/// bound ([`lusid_apply::Read::Show`], `within`), and keeps of it what the
/// events tool returns.
///
/// A part holds a window of the record's lines, from the cursor on, and of
/// every other line only what says how the run ended, and the record's
/// last line. So what a call moves of a record is bounded by
/// [`bound::MAX_READ_BYTES`] whatever the record's length, and a record
/// read a result at a time is not moved once for each result. Where a
/// list is full before its window ends, the next call moves the rest of
/// that window again.
///
/// - **The window** is each line from the cursor that comes with none
///   missing before it. Each such line stands in one entry. The first
///   line that comes after a gap is past the window, and so is every line
///   after it.
/// - **How the run ended** is folded from every line of the part, a line
///   before the cursor and one past the window among them: the final
///   event, what the run leaves owed and what told it to stop. So each
///   result of a run that has ended says so, wherever its cursor is.
/// - **The last line** says how far the record goes: whether the cursor is
///   one the record has, and how many lines are left past the result.
///
/// It keeps entries only until they are over the list's bound, so what it
/// holds is bounded whatever the record's length, but for the items owed
/// so far: no more than the plan has items, for a record a worker wrote.
#[derive(Debug)]
pub(super) struct Events {
    run: RunName,
    from: u64,

    /// The bound of the part the fold is written: the most bytes its
    /// window's lines take together.
    within: u64,

    /// The bytes of a line whose end has not been written yet.
    pending: Vec<u8>,

    /// The number the window's next line carries, and `None` once the
    /// window is over: a line was missing, or the list is full.
    window: Option<u64>,

    /// The first entries from the cursor, as many as may fit the bound.
    kept: Vec<Entry>,

    /// How many bytes of JSON `kept` took, each entry as it was added.
    kept_bytes: usize,

    /// The operation whose output the last entry of `kept` counts, and
    /// `None` where that entry is of another event.
    open: Option<(usize, usize)>,

    /// The number of the last line read: the record's last, once the part
    /// is read.
    last: Option<u64>,

    /// The final event, where the part holds it: its sequence number,
    /// when it was written, and what it says.
    ended: Option<(u64, String, RunEnding)>,

    /// The items whose handlers the lines read so far leave owed.
    owed: Vec<PlanPath>,

    /// What told the run to stop, where a line read so far says so.
    told: Option<ToldBy>,

    /// Whether the last line read is the password's ask: the record's
    /// last, once the part is read. A run that stands at that ask writes
    /// no event after it until the ask is answered or the run is told to
    /// stop, so a record that ends on it is of a run that waits there.
    at_the_password_s_ask: bool,

    /// Why a line could not be folded, the first that could not.
    fault: Option<serde_json::Error>,
}

impl Events {
    /// A fold of the record of `run`, for a result from the cursor `from`.
    pub(super) fn from_cursor(run: RunName, from: u64) -> Self {
        Self {
            run,
            from,
            within: bound::MAX_READ_BYTES,
            pending: Vec::new(),
            window: Some(from),
            kept: Vec::new(),
            kept_bytes: 0,
            open: None,
            last: None,
            ended: None,
            owed: Vec::new(),
            told: None,
            at_the_password_s_ask: false,
            fault: None,
        }
    }

    /// A fold of the record of `run` for what the run leaves owed alone
    /// ([`Events::left_owed`]): its part has a window of one line.
    pub(super) fn of_what_is_owed(run: RunName) -> Self {
        Self {
            within: 0,
            ..Self::from_cursor(run, 0)
        }
    }

    fn fold_line(&mut self, line: &[u8]) {
        if line.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        match serde_json::from_slice::<Sequenced>(line) {
            Ok(line) => self.fold(line),
            Err(error) => {
                self.fault.get_or_insert(error);
            }
        }
    }

    /// Fold one line of the part.
    fn fold(&mut self, Sequenced { seq, at, event }: Sequenced) {
        if let AppUpdate::RunEnded(ending) = &event {
            self.ended = Some((seq, time(at), ending.clone()));
        }
        fold_owed(&mut self.owed, &event);
        if let AppUpdate::RunToldToStop { by } = &event {
            self.told.get_or_insert(*by);
        }
        self.last = Some(seq);
        self.at_the_password_s_ask = matches!(event, AppUpdate::SudoAsks { .. });
        if seq < self.from {
            // A line before the cursor, which says how the run ended.
            return;
        }
        if self.window != Some(seq) {
            // A line was missing before this one, so it is past the
            // window, and so is each line after it.
            self.window = None;
            return;
        }
        self.window = Some(seq + 1);

        let output = said_of_output(&event);
        if let Some((index, stream, said)) = output
            && self.open == Some(index)
            && let Some(Entry {
                event:
                    EventEntry::OperationOutput {
                        through,
                        stdout,
                        stderr,
                        ..
                    },
                ..
            }) = self.kept.last_mut()
        {
            // One more line of the operation the last entry counts.
            *through = seq;
            match stream {
                OutputStream::Stdout => stdout.take(said),
                OutputStream::Stderr => stderr.take(said),
            }
            return;
        }

        let mut shortened = Vec::new();
        let event = event_entry(seq, event, &mut shortened);
        let mut entry = Entry {
            seq,
            at: time(at),
            event,
            shortened,
        };
        let bytes = match stub_where_too_long(&mut entry) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.fault.get_or_insert(error);
                return;
            }
        };
        // The comma before it, where it is not the first.
        self.kept_bytes += bytes + usize::from(!self.kept.is_empty());
        if self.kept_bytes + 2 > bound::MAX_LIST_BYTES {
            // The list is full: the window is over at this line.
            self.window = None;
            return;
        }
        self.open = output.map(|(index, ..)| index);
        self.kept.push(entry);
    }

    /// The items whose handlers the run leaves owed: what a cancel tool
    /// returns of a run that has ended. A part holds each line that says
    /// so, whatever its window.
    pub(super) fn left_owed(mut self) -> Result<Vec<PlanPath>, EventsError> {
        let last = std::mem::take(&mut self.pending);
        self.fold_line(&last);
        match self.fault {
            Some(fault) => Err(EventsError::Fault(fault)),
            None => Ok(self.owed),
        }
    }

    /// What the events tool returns of the read: the entries from the
    /// cursor that fit the bound with how the run ended beside them, what
    /// the record holds past them, the cursor to ask from next, and how
    /// the run ended, where the record holds its final event.
    ///
    /// `waits` is what a run whose record ends on the password's ask
    /// waits for, a person at a terminal, with the command that attaches
    /// one, and null for every other record. `machine` is the machine as
    /// `lusid runs` is handed it, for that command. No tool gives the
    /// password, so the result says who does.
    pub(super) fn result(mut self, machine: &str) -> Result<Value, EventsError> {
        let last = std::mem::take(&mut self.pending);
        self.fold_line(&last);
        if let Some(fault) = self.fault {
            return Err(EventsError::Fault(fault));
        }
        // The cursor is one the record has where the record holds the
        // line before it, which its last line says.
        let holds_the_line_before = self.last.is_some_and(|last| last + 1 >= self.from);
        if self.from > 0 && !holds_the_line_before {
            return Err(EventsError::NoSuchCursor {
                run: self.run,
                from: self.from,
                before: self.from - 1,
            });
        }
        let ended = match self.ended {
            Some((seq, at, ending)) => {
                let ended = ended(seq, at, &ending, &self.owed, self.told);
                Some(ended.map_err(EventsError::Json)?)
            }
            None => None,
        };
        let ended = serde_json::to_value(ended).map_err(EventsError::Json)?;
        // The list and how the run ended are within the bound together.
        let budget = bound::MAX_LIST_BYTES.saturating_sub(ended.to_string().len());
        let (events, _) = bound::fit(&self.kept, budget).map_err(EventsError::Json)?;
        let next = match events.len().checked_sub(1) {
            Some(last) => self.kept[last].last_seq() + 1,
            None => self.from,
        };
        let lines_left = self.last.map_or(0, |last| (last + 1).saturating_sub(next));
        debug_assert!(
            lines_left == 0 || !events.is_empty(),
            "the window holds its first line and the list has room for one entry, so a cursor \
             moves on"
        );
        let cut = (lines_left > 0).then_some(More {
            returned: events.len(),
            lines_left,
        });
        let waits = self.at_the_password_s_ask.then(|| Waits {
            waits_for: "sudo-password",
            attach: crate::tui::attach_command(machine, &self.run),
            within: lusid_apply_stdio::ask_limit_words(),
        });
        Ok(json!({
            "events": events,
            "cut": cut,
            "next": next,
            "ended": ended,
            "waits": waits,
        }))
    }
}

/// What a result of the events tool says of a run whose record ends on
/// the password's ask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Waits {
    /// What the run waits for: `sudo-password`, the word an ending that
    /// needs approval has for that ask.
    #[serde(rename = "for")]
    waits_for: &'static str,

    /// The command a person runs on a terminal to attach to the run and
    /// give the password.
    attach: String,

    /// How long the run waits from its ask, and from the last word of a
    /// front end that showed it, before it ends as one that needs
    /// approval.
    within: String,
}

/// What a result of the events tool says where the record holds lines
/// past its entries. A read goes no further into a record than a result
/// can hold, so it counts the lines that are left, and not their entries:
/// an operation's output is many lines and one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(super) struct More {
    /// How many entries the list holds.
    pub(super) returned: usize,

    /// How many lines the record holds from `next` on, as the read found
    /// it. A run in flight writes more.
    pub(super) lines_left: u64,
}

/// How many bytes of JSON `entry` takes, once an entry that is over
/// [`bound::MAX_ITEM_BYTES`] by itself has been made its
/// [`EventEntry::TooLong`].
fn stub_where_too_long(entry: &mut Entry) -> Result<usize, serde_json::Error> {
    let bytes = serde_json::to_string(entry)?.len();
    if bytes <= bound::MAX_ITEM_BYTES {
        return Ok(bytes);
    }
    // The event's name, as the entry would have written it.
    let written = serde_json::to_value(&entry.event)?;
    let Some(of) = written["event"].as_str() else {
        return Err(serde::ser::Error::custom(
            "an entry is written with no name of its event",
        ));
    };
    entry.event = EventEntry::TooLong {
        of: of.to_owned(),
        bytes,
    };
    entry.shortened.clear();
    Ok(serde_json::to_string(entry)?.len())
}

impl PartFold for Events {
    fn run(&self) -> &RunName {
        &self.run
    }

    fn part(&self) -> (u64, u64) {
        (self.from, self.within)
    }

    fn take(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        while let Some(line) = next_line(&mut self.pending) {
            self.fold_line(&line);
        }
    }
}

/// A fold of a part of one run's record, as the worker's reading mode
/// writes one within a bound ([`lusid_apply::Read::Show`], `within`):
/// what a tool keeps of the part's lines as they arrive.
pub(super) trait PartFold: Send {
    /// The run whose record the fold reads.
    fn run(&self) -> &RunName;

    /// The part of the record to write the fold: the point its window
    /// starts at, which is the cursor, and the bound on the window's
    /// lines. The version, line 0, is ahead of every part.
    fn part(&self) -> (u64, u64);

    /// Take the next bytes of the part, and fold each line they end.
    fn take(&mut self, bytes: &[u8]);
}

/// The first line of `pending` with its newline, taken off it, where
/// `pending` holds a line's end.
pub(super) fn next_line(pending: &mut Vec<u8>) -> Option<Vec<u8>> {
    let newline = pending.iter().position(|byte| *byte == b'\n')?;
    Some(pending.drain(..=newline).collect())
}

/// What a part of a record is written to: each write goes to `Fold`. The
/// fold is the tool's own, inside `lusid`, so it has no reader that goes.
pub(super) struct Written<'fold, Fold>(pub(super) &'fold mut Fold);

impl<Fold: PartFold> PassedTo for Written<'_, Fold> {
    fn reader_gone(&self) -> Gone {
        Gone::never()
    }
}

impl<Fold: PartFold> AsyncWrite for Written<'_, Fold> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.0.take(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use lusid_apply_stdio::{
        AbortedAt, Ended as ListedEnded, RunError, RunStart, says_how_a_run_ended,
    };

    use super::*;

    /// When every line of these tests was written, and as a result gives
    /// it.
    const AT: &str = "2026-12-06T02:36:43.5Z";
    const AT_SHOWN: &str = "2026-12-06T02:36:43.500Z";

    const RUN: &str = "20261206-023643-500-apply";

    fn run() -> RunName {
        RUN.parse().expect("the test's name is one")
    }

    fn key(name: &str) -> AtomKey {
        AtomKey::new("file", name)
    }

    /// `events` as the lines of a record, numbered from `first`.
    fn lines(first: u64, events: Vec<AppUpdate>) -> Vec<String> {
        events
            .into_iter()
            .zip(first..)
            .map(|(event, seq)| {
                let at = AT.parse().expect("the test's time is one");
                let line = Sequenced { seq, at, event };
                serde_json::to_string(&line).expect("encode a line") + "\n"
            })
            .collect()
    }

    /// What the events tool returns from the cursor `from` over a record
    /// of `events`, as its worker writes the part of that record that the
    /// read asks for.
    fn read(events: &[AppUpdate], from: u64) -> Result<Value, EventsError> {
        let mut fold = Events::from_cursor(run(), from);
        write_part(&mut fold, events);
        fold.result("web")
    }

    /// The lines of `record` that a part of it holds, from the point
    /// `from` within `within` bytes, as the worker's reading mode picks
    /// them (`write_part` in `lusid-apply/src/read.rs`, which the tests of
    /// the two binaries hold): the version, the window, each line that
    /// says how the run ended, and the last line.
    fn part_of(record: &[String], from: u64, within: u64) -> Vec<&String> {
        let (mut window, mut closed) = (None, false);
        let mut part = Vec::new();
        for (number, line) in record.iter().enumerate() {
            let length = line.len() as u64;
            let in_the_window = number as u64 >= from.max(1) && !closed && {
                let taken = window.map_or(length, |taken: u64| taken + length);
                closed = window.is_some() && taken > within;
                if !closed {
                    window = Some(taken);
                }
                !closed
            };
            let is_last = number + 1 == record.len();
            if number == 0 || in_the_window || is_last || says_how_a_run_ended(line.as_bytes()) {
                part.push(line);
            }
        }
        part
    }

    /// Write the part of the record of `events` that `fold` asks for to
    /// it.
    fn write_part(fold: &mut Events, events: &[AppUpdate]) {
        let (from, within) = fold.part();
        let record = lines(0, events.to_vec());
        for line in part_of(&record, from, within) {
            // A line comes in parts as well as whole.
            let (head, tail) = line.as_bytes().split_at(line.len() / 2);
            fold.take(head);
            fold.take(tail);
        }
    }

    /// As [`read`], of a part whose window is `within` bytes, in place of
    /// the tool's own bound.
    fn read_within(events: &[AppUpdate], from: u64, within: u64) -> Value {
        let mut fold = Events {
            within,
            ..Events::from_cursor(run(), from)
        };
        write_part(&mut fold, events);
        fold.result("web").expect("a result")
    }

    /// A read goes no further into a record than its window, and each
    /// result of it still says how the run ended, what the run leaves
    /// owed and what told it to stop, with the lines that say so before
    /// the cursor or past the window. A result that ends in the middle of
    /// an operation's output is carried on by the next: every line stands
    /// in one entry, and in no other.
    #[test]
    fn a_record_read_a_window_at_a_time_gives_every_line_in_one_entry_and_each_result_says_how_the_run_ended_and_how_many_lines_are_left()
     {
        let chunks = 40;
        let mut events = vec![
            AppUpdate::StreamVersion { version: 37 },
            AppUpdate::HandlersOwed {
                items: vec!["web/conf".parse().expect("a path")],
            },
            AppUpdate::OperationApplyStart { index: (0, 0) },
        ];
        events.extend((0..chunks).map(|at| AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: format!("line {at:03}\n").into_bytes(),
        }));
        events.extend([
            AppUpdate::RunToldToStop { by: ToldBy::Cancel },
            AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: None,
            },
            AppUpdate::RunEnded(RunEnding::Aborted {
                resource_epoch: 0,
                at: AbortedAt::Operation { index: (1, 0) },
                by: AbortedBy::Cancel,
            }),
        ]);
        let total = events.len() as u64;
        // A window of some five chunks.
        let within = 5 * lines(3, events[3..4].to_vec())[0].len() as u64;

        let (mut from, mut results) = (0, Vec::new());
        loop {
            let result = read_within(&events, from, within);
            let next = result["next"].as_u64().expect("a cursor");
            assert!(
                next > from || next == total,
                "the cursor moves on: {result}"
            );
            let left = total - next;
            if left == 0 {
                assert_eq!(result["cut"], Value::Null, "{result}");
            } else {
                assert_eq!(result["cut"]["lines_left"], left, "{result}");
            }
            let ended = &result["ended"];
            assert_eq!(ended["seq"], total - 1, "from {from}");
            assert_eq!(ended["how"], "aborted", "from {from}");
            assert_eq!(ended["owed"], json!(["web/conf"]), "from {from}");
            assert_eq!(ended["told_to_stop"], "cancel", "from {from}");
            from = next;
            results.push(result);
            if left == 0 {
                break;
            }
        }

        assert!(results.len() > 6, "{} results", results.len());
        // Each line once, in order, and each chunk counted once.
        let (mut at, mut counted) = (0, 0);
        for entry in results
            .iter()
            .flat_map(|result| result["events"].as_array().expect("an array"))
        {
            assert_eq!(entry["seq"], at, "{entry}");
            at = entry["through"].as_u64().unwrap_or(at) + 1;
            if entry["event"] == "OperationOutput" {
                assert_eq!(entry["operation"], "0.0");
                counted += entry["stdout"]["chunks"].as_u64().expect("a count");
            }
        }
        assert_eq!(at, total);
        assert_eq!(counted, chunks);
        // A result's last entry is of the output, and so is the next
        // one's first: the output is carried on.
        let last_of = |result: &Value| {
            result["events"]
                .as_array()
                .expect("an array")
                .last()
                .cloned()
        };
        assert!(
            results.windows(2).any(|pair| {
                last_of(&pair[0]).is_some_and(|entry| entry["event"] == "OperationOutput")
                    && pair[1]["events"][0]["event"] == "OperationOutput"
            }),
            "a result ended in the middle of the output"
        );
    }

    /// What a cancel tool reads of a run that has ended: the items owed,
    /// from a part of one line's window.
    #[test]
    fn what_a_run_leaves_owed_is_folded_from_a_part_of_one_line_s_window() {
        let mut events = two_operations();
        events.insert(
            2,
            AppUpdate::HandlersOwed {
                items: vec![
                    "web/conf".parse().expect("a path"),
                    "db".parse().expect("a path"),
                ],
            },
        );
        events.insert(
            7,
            AppUpdate::HandlersSettled {
                items: vec!["db".parse().expect("a path")],
            },
        );
        let mut fold = Events::of_what_is_owed(run());
        assert_eq!(fold.part(), (0, 0));

        write_part(&mut fold, &events);

        let owed = fold.left_owed().expect("the items owed");
        assert_eq!(owed, ["web/conf".parse::<PlanPath>().expect("a path")]);
    }

    fn failed(kind: RunErrorKind, message: &str) -> AppUpdate {
        AppUpdate::RunEnded(RunEnding::Failed {
            error: RunError {
                kind,
                message: message.to_owned(),
            },
        })
    }

    /// A run of two operations: the first prints on both of its streams
    /// and succeeds, and the second prints and fails.
    fn two_operations() -> Vec<AppUpdate> {
        let stdout = |index, text: &str| AppUpdate::OperationApplyStdout {
            index,
            stdout: text.as_bytes().to_vec(),
        };
        vec![
            AppUpdate::StreamVersion { version: 21 },
            AppUpdate::OperationApplyStart { index: (0, 0) },
            stdout((0, 0), "one\n"),
            AppUpdate::OperationApplyStderr {
                index: (0, 0),
                stderr: b"oops\n".to_vec(),
            },
            stdout((0, 0), "two two\n"),
            AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: None,
            },
            AppUpdate::OperationApplyStart { index: (0, 1) },
            stdout((0, 1), "three\n"),
            AppUpdate::OperationApplyComplete {
                index: (0, 1),
                error: Some("command failed: false (exit status: 1)".to_owned()),
            },
            failed(
                RunErrorKind::Operation {
                    atoms: vec![key("/srv/a")],
                },
                "command failed: false (exit status: 1)",
            ),
        ]
    }

    #[test]
    fn what_an_operation_printed_is_one_entry_that_counts_it_and_holds_none_of_it() {
        let result = read(&two_operations(), 0).expect("a result");

        let none = Printed::default();
        let entry = |seq: u64, event: Value| {
            let mut entry = json!({ "seq": seq, "at": AT_SHOWN, "shortened": [] });
            let fields = event.as_object().expect("an object").clone();
            entry.as_object_mut().expect("an object").extend(fields);
            entry
        };
        assert_eq!(
            result["events"],
            json!([
                entry(0, json!({ "event": "StreamVersion", "version": 21 })),
                entry(
                    1,
                    json!({ "event": "OperationApplyStart", "operation": "0.0" })
                ),
                entry(
                    2,
                    json!({
                        "event": "OperationOutput",
                        "through": 4,
                        "operation": "0.0",
                        "stdout": { "chunks": 2, "bytes": 12, "cut": false, "left_out": null },
                        "stderr": { "chunks": 1, "bytes": 5, "cut": false, "left_out": null },
                    })
                ),
                entry(
                    5,
                    json!({ "event": "OperationApplyComplete", "operation": "0.0", "error": null })
                ),
                entry(
                    6,
                    json!({ "event": "OperationApplyStart", "operation": "0.1" })
                ),
                entry(
                    7,
                    json!({
                        "event": "OperationOutput",
                        "through": 7,
                        "operation": "0.1",
                        "stdout": { "chunks": 1, "bytes": 6, "cut": false, "left_out": null },
                        "stderr": none,
                    })
                ),
                entry(
                    8,
                    json!({
                        "event": "OperationApplyComplete",
                        "operation": "0.1",
                        "error": "command failed: false (exit status: 1)",
                    })
                ),
                entry(9, json!({ "event": "RunEnded", "how": "failed" })),
            ])
        );
        assert_eq!(result["cut"], Value::Null);
        assert_eq!(result["next"], 10);
        let whole = result.to_string();
        for printed in ["one", "oops", "two two", "three"] {
            assert!(!whole.contains(printed), "{printed:?} is in {whole}");
        }
    }

    #[test]
    fn every_line_from_a_cursor_stands_in_one_entry_and_the_line_before_it_in_none() {
        let events = two_operations();

        // The cursor falls inside the first operation's output: the chunk
        // before it is no part of the result.
        let from_the_middle = read(&events, 3).expect("a result");
        // Every cursor a result can give, and the events from it.
        let seqs = |from| -> Vec<(u64, u64)> {
            let result = read(&events, from).expect("a result");
            let entries = result["events"].as_array().expect("an array").clone();
            entries
                .iter()
                .map(|entry| {
                    let seq = entry["seq"].as_u64().expect("a number");
                    (seq, entry["through"].as_u64().unwrap_or(seq))
                })
                .collect()
        };

        assert_eq!(
            from_the_middle["events"][0],
            json!({
                "seq": 3,
                "at": AT_SHOWN,
                "event": "OperationOutput",
                "through": 4,
                "operation": "0.0",
                "stdout": { "chunks": 1, "bytes": 8, "cut": false, "left_out": null },
                "stderr": { "chunks": 1, "bytes": 5, "cut": false, "left_out": null },
                "shortened": [],
            })
        );
        assert_eq!(seqs(0).first(), Some(&(0, 0)));
        assert_eq!(seqs(1).first(), Some(&(1, 1)));
        assert_eq!(seqs(5), [(5, 5), (6, 6), (7, 7), (8, 8), (9, 9)]);
        assert_eq!(seqs(9), [(9, 9)]);
    }

    /// The items whose handlers a run leaves owed are a fold of its whole
    /// record, so `ended` names them from every cursor, one past the
    /// events that said them among them. Each of the two events is an
    /// entry that names its items.
    #[test]
    fn ended_names_what_the_run_leaves_owed_from_every_cursor_and_each_event_of_it_names_its_items()
    {
        let items = |paths: &[&str]| -> Vec<PlanPath> {
            let paths = paths.iter().map(|path| path.parse().expect("a path"));
            paths.collect()
        };
        let mut events = vec![
            AppUpdate::StreamVersion { version: 37 },
            AppUpdate::HandlersOwed {
                items: items(&["web/conf", "db"]),
            },
            AppUpdate::OperationApplyStart { index: (0, 0) },
            AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: None,
            },
            AppUpdate::HandlersSettled {
                items: items(&["db"]),
            },
            AppUpdate::RunEnded(RunEnding::Aborted {
                resource_epoch: 0,
                at: AbortedAt::Operation { index: (1, 0) },
                by: AbortedBy::Cancel,
            }),
        ];

        let whole = read(&events, 0).expect("a result");
        assert_eq!(
            whole["events"][1],
            json!({
                "seq": 1,
                "at": AT_SHOWN,
                "event": "HandlersOwed",
                "items": ["web/conf", "db"],
                "shortened": [],
            })
        );
        assert_eq!(whole["events"][4]["event"], "HandlersSettled");
        assert_eq!(whole["events"][4]["items"], json!(["db"]));
        for from in 0..=6 {
            let ended = &read(&events, from).expect("a result")["ended"];
            assert_eq!(ended["owed"], json!(["web/conf"]), "from {from}: {ended}");
            assert_eq!(ended["owed_cut"], Value::Null, "from {from}");
        }

        // A run that settled each item it owed leaves none.
        events.insert(
            5,
            AppUpdate::HandlersSettled {
                items: items(&["web/conf"]),
            },
        );
        let ended = &read(&events, 7).expect("a result")["ended"];
        assert_eq!(ended["owed"], json!([]), "{ended}");
    }

    /// Whoever sent a cancel reads from `ended` that the run was told, and
    /// from `how` whether the word came in time.
    #[test]
    fn ended_says_what_told_a_run_to_stop_from_every_cursor_however_the_run_ended_and_the_event_is_an_entry()
     {
        let record = |by: Option<ToldBy>, ending: RunEnding| -> Vec<AppUpdate> {
            let mut events = vec![
                AppUpdate::StreamVersion { version: 37 },
                AppUpdate::OperationApplyStart { index: (0, 0) },
            ];
            events.extend(by.map(|by| AppUpdate::RunToldToStop { by }));
            events.push(AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: None,
            });
            events.push(AppUpdate::RunEnded(ending));
            events
        };
        let succeeded = RunEnding::Succeeded { had_changes: true };
        let aborted = RunEnding::Aborted {
            resource_epoch: 0,
            at: AbortedAt::Operation { index: (0, 1) },
            by: AbortedBy::Signal,
        };

        // Told too late: the run had nothing more to start.
        let late = record(Some(ToldBy::Cancel), succeeded.clone());
        let whole = read(&late, 0).expect("a result");
        assert_eq!(
            whole["events"][2],
            json!({
                "seq": 2,
                "at": AT_SHOWN,
                "event": "RunToldToStop",
                "by": "cancel",
                "shortened": [],
            })
        );
        for from in 0..=5 {
            let ended = &read(&late, from).expect("a result")["ended"];
            assert_eq!(ended["how"], "succeeded", "from {from}: {ended}");
            assert_eq!(ended["told_to_stop"], "cancel", "from {from}: {ended}");
        }

        let stopped = &read(&record(Some(ToldBy::Signal), aborted), 0).expect("a result")["ended"];
        assert_eq!(stopped["how"], "aborted", "{stopped}");
        assert_eq!(stopped["told_to_stop"], "signal", "{stopped}");

        let untold = &read(&record(None, succeeded), 0).expect("a result")["ended"];
        assert_eq!(untold["told_to_stop"], Value::Null, "{untold}");
    }

    /// The entry of what a run of a selection covers counts the atoms its
    /// names name apart from those they pulled in, the entry of what a
    /// run told a side leaves names the side and counts them, and each
    /// entry that
    /// names an epoch counts it from 1, where the stream counts from 0.
    #[test]
    fn the_entry_of_what_a_run_covers_counts_the_named_atoms_apart_from_those_pulled_in_and_that_of_what_a_side_leaves_names_the_side_and_each_entry_of_an_epoch_counts_it_from_1()
     {
        use lusid_apply_stdio::{AskToken, Covered, EpochSummary, STREAM_VERSION, Side};
        let covered = |name: &str, pulled_in| Covered {
            atom: key(name),
            pulled_in,
        };
        let summary = || EpochSummary {
            ask: EpochAsk::Epoch,
            atoms_total: 0,
            atoms_changed: 0,
            handlers: Vec::new(),
            change_labels: Vec::new(),
            truncated_count: 0,
        };
        let events = vec![
            AppUpdate::StreamVersion {
                version: STREAM_VERSION,
            },
            AppUpdate::RunCovers {
                covered: vec![
                    covered("/a", false),
                    covered("/b", true),
                    covered("/c", false),
                    covered("/d", false),
                ],
            },
            AppUpdate::RunLeaves {
                side: Side::Machine,
                atoms: vec![key("/a"), key("/d")],
            },
            AppUpdate::EpochReady {
                resource_epoch: 2,
                token: AskToken::of([7; AskToken::BYTES]),
                summary: summary(),
            },
            AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 2,
                phase: Phase::Change,
                operations: Vec::new(),
            },
            AppUpdate::OperationsLeftOffline {
                resource_epoch: 2,
                operations: Vec::new(),
            },
            AppUpdate::UnknownsAppliedOffline {
                resource_epoch: 2,
                summary: summary(),
            },
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: true }),
        ];

        let read = read(&events, 0).expect("a result");

        let entries = read["events"].as_array().expect("an array");
        let covers = &entries[1];
        assert_eq!(covers["event"], "RunCovers", "{read}");
        assert_eq!(covers["atoms_selected"], 3, "{read}");
        assert_eq!(covers["atoms_pulled_in"], 1, "{read}");
        let leaves = &entries[2];
        assert_eq!(leaves["event"], "RunLeaves", "{read}");
        assert_eq!(leaves["side"], "machine", "{read}");
        assert_eq!(leaves["atoms_left"], 2, "{read}");
        let of_an_epoch = [
            "EpochReady",
            "OperationsApplyEpochAdded",
            "OperationsLeftOffline",
            "UnknownsAppliedOffline",
        ];
        for (entry, event) in entries[3..7].iter().zip(of_an_epoch) {
            assert_eq!(entry["event"], event, "{read}");
            assert_eq!(entry["epoch"], 3, "{entry}");
        }
    }

    /// The events tool returns the word that a run's set names another
    /// plan file than the run's own as an entry, with the set and both
    /// files.
    #[test]
    fn the_entry_of_a_set_that_names_another_plan_file_holds_the_set_and_both_names() {
        let record = [
            AppUpdate::StreamVersion { version: 45 },
            AppUpdate::SetNamesAnotherPlan(AnotherPlan {
                set: "wormfarm".to_owned(),
                named: "plans/web.lusid".to_owned(),
                plan: "plans/db.lusid".to_owned(),
            }),
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false }),
        ];

        let whole = read(&record, 0).expect("a result");

        assert_eq!(
            whole["events"][1],
            json!({
                "seq": 1,
                "at": AT_SHOWN,
                "event": "SetNamesAnotherPlan",
                "set": "wormfarm",
                "named": "plans/web.lusid",
                "plan": "plans/db.lusid",
                "shortened": [],
            })
        );
    }

    /// The events tool returns a version list as an entry that names its
    /// manager, says when it was taken and counts its packages, and
    /// holds no package of it: a list is as long as the machine's
    /// packages are many, and a result is bounded.
    #[test]
    fn the_entry_of_a_version_list_counts_its_packages_and_holds_none_of_them() {
        let record = [
            AppUpdate::StreamVersion { version: 76 },
            AppUpdate::VersionList(VersionList {
                manager: lusid_apply_stdio::PackageManager::Apt,
                taken: Taken::After,
                packages: [("adduser:all", "3.152"), ("curl:amd64", "8.14.1-2")]
                    .into_iter()
                    .map(|(package, version)| (package.to_owned(), version.to_owned()))
                    .collect(),
            }),
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: true }),
        ];

        let whole = read(&record, 0).expect("a result");

        assert_eq!(
            whole["events"][1],
            json!({
                "seq": 1,
                "at": AT_SHOWN,
                "event": "VersionList",
                "manager": "apt",
                "taken": "after",
                "packages_total": 2,
                "shortened": [],
            })
        );
    }

    /// The events tool returns what a run's set holds that the plan
    /// stopped naming as an entry: a forgotten key, a waiting one, one
    /// that is left and one the plan names to forget, each with its
    /// paths, and a key another set holds, with that set's name. A list
    /// over its bound is cut at a whole key
    /// and says so, so the entry is under an item's bound whatever the
    /// set holds, and is never a stub.
    #[test]
    fn the_entry_of_what_a_set_holds_unnamed_gives_a_forgotten_key_a_waiting_one_a_thing_that_is_left_and_a_key_the_plan_names_to_forget_and_cuts_a_long_list()
     {
        use lusid_apply_stdio::{HeldByOthers, STREAM_VERSION, Unnamed, UnnamedKey};
        let key = |key: String, path: &str| UnnamedKey {
            key: key.parse().expect("a key"),
            paths: vec![path.parse().expect("a path")],
        };
        // Six lists of 250 keys are a line under the bytes one read of a
        // record takes.
        let many: Vec<UnnamedKey> = (0..250)
            .map(|index| key(format!("file:/srv/{index:04}"), "web/files"))
            .collect();
        let held = |key: String| HeldByOthers {
            key: key.parse().expect("a key"),
            paths: vec!["web/files".parse().expect("a path")],
            sets: vec!["wormfarm-nas".to_owned()],
        };
        let many_held: Vec<HeldByOthers> = (0..250)
            .map(|index| held(format!("file:/srv/{index:04}")))
            .collect();
        const { assert!(STREAM_VERSION >= 51) };
        let record = [
            AppUpdate::StreamVersion {
                version: STREAM_VERSION,
            },
            AppUpdate::SetHoldsUnnamed(Unnamed {
                no_set: false,
                forgotten: vec![key("file:/etc/motd".into(), "web/motd")],
                waiting: vec![key("apt:curl".into(), "web/tools")],
                left: vec![key("user:deploy".into(), "web/deploy")],
                named_to_forget: vec![key("file:/etc/kept".into(), "web/kept")],
                held_by_others: vec![held("file:/etc/issue".into())],
                removing: vec![key("file:/etc/old".into(), "web/old")],
            }),
            AppUpdate::SetHoldsUnnamed(Unnamed {
                no_set: false,
                forgotten: many.clone(),
                waiting: many.clone(),
                left: many.clone(),
                named_to_forget: many.clone(),
                held_by_others: many_held,
                removing: many,
            }),
            AppUpdate::Removal(lusid_apply_stdio::Removal {
                key: "file:/etc/old".parse().expect("a key"),
                paths: vec!["web/old".parse().expect("a path")],
                came: lusid_apply_stdio::RemovalCame::HeldByOthers {
                    sets: vec!["infra".to_owned()],
                },
            }),
            AppUpdate::Removal(lusid_apply_stdio::Removal {
                key: "file:/etc/edited".parse().expect("a key"),
                paths: vec!["web/edited".parse().expect("a path")],
                came: lusid_apply_stdio::RemovalCame::Left {
                    why: WhyLeft::NotAsWritten,
                    dropped: false,
                },
            }),
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false }),
        ];

        let whole = read(&record, 0).expect("a result");

        assert_eq!(
            whole["events"][1],
            json!({
                "seq": 1,
                "at": AT_SHOWN,
                "event": "SetHoldsUnnamed",
                "no_set": false,
                "forgotten": [{ "key": "file:/etc/motd", "paths": ["web/motd"] }],
                "forgotten_cut": null,
                "waiting": [{ "key": "apt:curl", "paths": ["web/tools"] }],
                "waiting_cut": null,
                "left": [{ "key": "user:deploy", "paths": ["web/deploy"] }],
                "left_cut": null,
                "named_to_forget": [{ "key": "file:/etc/kept", "paths": ["web/kept"] }],
                "named_to_forget_cut": null,
                "held_by_others": [{
                    "key": "file:/etc/issue",
                    "paths": ["web/files"],
                    "sets": ["wormfarm-nas"],
                }],
                "held_by_others_cut": null,
                "removing": [{ "key": "file:/etc/old", "paths": ["web/old"] }],
                "removing_cut": null,
                "shortened": [],
            })
        );
        assert_eq!(
            whole["events"][3],
            json!({
                "seq": 3,
                "at": AT_SHOWN,
                "event": "Removal",
                "key": "file:/etc/old",
                "paths": ["web/old"],
                "came": "held-by-others",
                "sets": ["infra"],
                "shortened": [],
            })
        );
        // A thing that is left says why, and a preview's says "would".
        assert_eq!(
            whole["events"][4],
            json!({
                "seq": 4,
                "at": AT_SHOWN,
                "event": "Removal",
                "key": "file:/etc/edited",
                "paths": ["web/edited"],
                "came": "would-be-left",
                "sets": [],
                "why": "not-as-written",
                "shortened": [],
            })
        );
        let long = &whole["events"][2];
        assert_eq!(long["event"], "SetHoldsUnnamed", "no stub: {long}");
        assert!(long.to_string().len() <= bound::MAX_ITEM_BYTES, "{long}");
        for (list, cut) in [
            ("forgotten", "forgotten_cut"),
            ("waiting", "waiting_cut"),
            ("left", "left_cut"),
            ("named_to_forget", "named_to_forget_cut"),
            ("held_by_others", "held_by_others_cut"),
            ("removing", "removing_cut"),
        ] {
            let returned = long[list].as_array().expect("a list").len();
            assert!(returned > 0 && returned < 250, "{returned}");
            assert_eq!(long[cut], json!({ "returned": returned, "total": 250 }));
            assert_eq!(long[list][0]["key"], "file:/srv/0000");
        }
    }

    #[test]
    fn a_cursor_just_past_the_final_event_gives_no_event_and_still_says_how_the_run_ended() {
        let events = two_operations();

        let at_the_end = read(&events, 9).expect("a result");
        let past_it = read(&events, 10).expect("a result");

        assert_eq!(at_the_end["next"], 10);
        assert_eq!(past_it["events"], json!([]));
        assert_eq!(past_it["cut"], Value::Null);
        assert_eq!(past_it["next"], 10);
        assert_eq!(past_it["ended"]["how"], "failed");
        assert_eq!(past_it["ended"], at_the_end["ended"]);
    }

    #[test]
    fn a_record_with_no_final_event_has_not_ended_and_a_later_cursor_reads_on_from_it() {
        let mut events = two_operations();
        events.truncate(4);

        let so_far = read(&events, 0).expect("a result");
        let nothing_new = read(&events, 4).expect("a result");
        events.extend(two_operations().split_off(4));
        let the_rest = read(&events, 4).expect("a result");

        assert_eq!(so_far["ended"], Value::Null);
        assert_eq!(so_far["cut"], Value::Null);
        assert_eq!(so_far["next"], 4);
        assert_eq!(
            nothing_new,
            json!({ "events": [], "cut": null, "next": 4, "ended": null, "waits": null })
        );
        // The rest of the first operation's output, which the first result
        // counted the start of.
        assert_eq!(the_rest["events"][0]["seq"], 4);
        assert_eq!(the_rest["events"][0]["event"], "OperationOutput");
        assert_eq!(
            the_rest["events"][0]["stdout"],
            json!({ "chunks": 1, "bytes": 8, "cut": false, "left_out": null })
        );
        assert_eq!(the_rest["next"], 10);
        assert_eq!(the_rest["ended"]["how"], "failed");
    }

    #[test]
    fn the_entry_of_the_password_s_ask_holds_sudo_s_prompt_whether_it_follows_a_wrong_password_and_no_token()
     {
        let events = vec![
            AppUpdate::StreamVersion { version: 41 },
            AppUpdate::SudoAsks {
                token: lusid_apply_stdio::AskToken::of([7; 16]),
                prompt: "[sudo] password for me:".into(),
                after_wrong_password: true,
            },
            AppUpdate::RunEnded(RunEnding::NeedsApproval {
                resource_epoch: 0,
                ask: EpochAsk::Sudo,
                differences: Vec::new(),
            }),
        ];

        let read = read(&events, 0).expect("a result");

        let asks = &read["events"][1];
        assert_eq!(asks["event"], "SudoAsks", "{read}");
        assert_eq!(asks["prompt"], "[sudo] password for me:", "{read}");
        assert_eq!(asks["after_wrong_password"], true, "{read}");
        assert!(asks.get("token").is_none(), "{read}");
        assert_eq!(read["ended"]["ask"], "sudo-password", "{read}");
        // The run has ended, so it waits for nothing.
        assert_eq!(read["waits"], Value::Null, "{read}");
    }

    /// No tool carries a password, so a result of a run that stands at
    /// the password's ask says who gives one: a person at a terminal, with
    /// the command that attaches, wherever the result's cursor is. A
    /// record that goes on past the ask is of a run that was answered.
    #[test]
    fn a_result_of_a_run_whose_record_ends_on_the_password_s_ask_says_that_it_waits_for_a_person_at_a_terminal_and_the_command_that_attaches()
     {
        let asks = AppUpdate::SudoAsks {
            token: lusid_apply_stdio::AskToken::of([7; 16]),
            prompt: "[sudo] password for me:".into(),
            after_wrong_password: false,
        };
        let standing = vec![
            AppUpdate::StreamVersion { version: 44 },
            AppUpdate::ResourcesStart {},
            asks.clone(),
        ];
        for from in [0, 2, 3] {
            let read = read(&standing, from).expect("a result");
            assert_eq!(
                read["waits"],
                json!({
                    "for": "sudo-password",
                    "attach": format!("lusid runs web {}", run()),
                    "within": "10 minutes",
                }),
                "{from}: {read}"
            );
            assert_eq!(read["ended"], Value::Null, "{from}: {read}");
            assert!(!read.to_string().contains(&"07".repeat(16)), "{read}");
        }

        let answered = [standing, vec![AppUpdate::ResourcesComplete {}]].concat();
        let read = read(&answered, 0).expect("a result");
        assert_eq!(read["waits"], Value::Null, "{read}");
    }

    /// The stream holds the start and the end of an output past its bound,
    /// and says so in two events between them. The entry counts the chunks
    /// the record holds, and says of each output whether the stream cut it
    /// and how much it left out. A result that opens at either word still
    /// has it in one entry.
    #[test]
    fn an_entry_says_that_the_stream_cut_an_output_and_how_much_it_left_out() {
        let stdout = |text: &str| AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: text.as_bytes().to_vec(),
        };
        let events = vec![
            AppUpdate::StreamVersion { version: 24 },
            AppUpdate::OperationApplyStart { index: (0, 0) },
            stdout("first\n"),
            AppUpdate::OperationApplyOutputCut {
                index: (0, 0),
                stream: OutputStream::Stdout,
            },
            AppUpdate::OperationApplyOutputLeftOut {
                index: (0, 0),
                stream: OutputStream::Stdout,
                chunks: 90_152,
                bytes: 538_805,
            },
            stdout("last\n"),
            AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: None,
            },
        ];

        let whole = read(&events, 0).expect("a result");
        let from_the_cut = read(&events, 3).expect("a result");
        let from_what_was_left_out = read(&events, 4).expect("a result");

        let output = &whole["events"][2];
        assert_eq!(output["event"], "OperationOutput");
        assert_eq!((&output["seq"], &output["through"]), (&json!(2), &json!(5)));
        assert_eq!(
            output["stdout"],
            json!({
                "chunks": 2,
                "bytes": 11,
                "cut": true,
                "left_out": { "chunks": 90_152, "bytes": 538_805 },
            })
        );
        assert_eq!(
            output["stderr"],
            json!({ "chunks": 0, "bytes": 0, "cut": false, "left_out": null })
        );
        assert_eq!(whole["events"][3]["event"], "OperationApplyComplete");

        assert_eq!(from_the_cut["events"][0]["seq"], 3);
        assert_eq!(
            from_the_cut["events"][0]["stdout"],
            json!({
                "chunks": 1,
                "bytes": 5,
                "cut": true,
                "left_out": { "chunks": 90_152, "bytes": 538_805 },
            })
        );
        assert_eq!(
            from_what_was_left_out["events"][0]["stdout"],
            json!({
                "chunks": 1,
                "bytes": 5,
                "cut": false,
                "left_out": { "chunks": 90_152, "bytes": 538_805 },
            })
        );
    }

    #[test]
    fn a_cursor_past_what_the_record_holds_is_refused_and_a_record_with_no_line_reads_from_0() {
        let events = two_operations();

        let past = read(&events, 12).expect_err("no cursor of the record");
        let of_no_line = read(&[], 0).expect("a result");
        let one_of_no_line = read(&[], 1).expect_err("no cursor of the record");

        assert_eq!(
            past.to_string(),
            format!(
                "the record of the run {RUN} holds no line 11, so 12 is no cursor of it: \
                 ask from 0, or from the `next` of a result"
            )
        );
        assert_eq!(
            of_no_line,
            json!({ "events": [], "cut": null, "next": 0, "ended": null, "waits": null })
        );
        assert!(
            matches!(one_of_no_line, EventsError::NoSuchCursor { from: 1, .. }),
            "{one_of_no_line:?}"
        );
    }

    /// How the events tool says a run ended whose final event holds
    /// `ending`.
    fn ended_as(ending: RunEnding) -> Value {
        let events = [
            AppUpdate::StreamVersion { version: 21 },
            AppUpdate::RunEnded(ending),
        ];
        read(&events, 0).expect("a result")["ended"].clone()
    }

    #[test]
    fn how_a_run_ended_counts_its_epoch_from_1_and_holds_each_difference_with_its_mark() {
        let differs = |name: &str, difference| Unapproved {
            atom: key(name),
            difference,
        };
        let not_as_approved = ended_as(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::NotAsApproved {
                    resource_epoch: 0,
                    differences: vec![
                        differs("/a", Difference::Change { predicted: true }),
                        differs("/b", Difference::NoChange {}),
                        differs("/c", Difference::OtherChange { predicted: false }),
                        differs("/d", Difference::WasUnknown {}),
                        differs(
                            "/e",
                            Difference::Handlers {
                                item: "web/conf".parse().expect("a path"),
                            },
                        ),
                    ],
                },
                message: "resource epoch 1 of 2 is not as its change set approved".to_owned(),
            },
        });
        let needs_approval = ended_as(RunEnding::NeedsApproval {
            resource_epoch: 1,
            ask: EpochAsk::Unknown,
            differences: vec![differs("/d", Difference::WasUnknown {})],
        });
        let unanswered = ended_as(RunEnding::NeedsApproval {
            resource_epoch: 0,
            ask: EpochAsk::Epoch,
            differences: Vec::new(),
        });
        let aborted = ended_as(RunEnding::Aborted {
            resource_epoch: 2,
            at: AbortedAt::Ask,
            by: AbortedBy::No,
        });
        let succeeded = ended_as(RunEnding::Succeeded { had_changes: true });

        let difference = |name: &str, difference: &str, predicted: Value, item: Value| {
            json!({
                "atom": format!("file:{name}"),
                "difference": difference,
                "predicted": predicted,
                "item": item,
                "package": null,
                "approved": null,
                "found": null,
            })
        };
        assert_eq!(
            not_as_approved,
            json!({
                "seq": 1,
                "at": AT_SHOWN,
                "how": "failed",
                "had_changes": null,
                "kind": "not-as-approved",
                "epoch": 1,
                "stood": null,
                "by": null,
                "message": "resource epoch 1 of 2 is not as its change set approved",
                "ask": null,
                "differences": [
                    difference("/a", "Change", json!(true), Value::Null),
                    difference("/b", "NoChange", json!(false), Value::Null),
                    difference("/c", "OtherChange", json!(false), Value::Null),
                    difference("/d", "WasUnknown", Value::Null, Value::Null),
                    difference("/e", "Handlers", Value::Null, json!("web/conf")),
                ],
                "differences_cut": null,
                "owed": [],
                "owed_cut": null,
                "shortened": [],
                "told_to_stop": null,
            })
        );
        let ending = |how: &str, had_changes: Value, epoch: Value, ask: Value, found: Value| {
            json!({
                "seq": 1,
                "at": AT_SHOWN,
                "how": how,
                "had_changes": had_changes,
                "kind": null,
                "epoch": epoch,
                "stood": null,
                "by": null,
                "message": null,
                "ask": ask,
                "differences": found,
                "differences_cut": null,
                "owed": [],
                "owed_cut": null,
                "shortened": [],
                "told_to_stop": null,
            })
        };
        assert_eq!(
            needs_approval,
            ending(
                "needs-approval",
                Value::Null,
                json!(2),
                json!("unknown"),
                json!([difference("/d", "WasUnknown", Value::Null, Value::Null)])
            )
        );
        assert_eq!(
            unanswered,
            ending(
                "needs-approval",
                Value::Null,
                json!(1),
                json!("epoch"),
                json!([])
            )
        );
        let mut aborted_as = ending("aborted", Value::Null, json!(3), Value::Null, json!([]));
        aborted_as["stood"] = json!("at its ask");
        aborted_as["by"] = json!("no");
        assert_eq!(aborted, aborted_as);
        assert_eq!(
            succeeded,
            ending(
                "succeeded",
                json!(true),
                Value::Null,
                Value::Null,
                json!([])
            )
        );
    }

    #[test]
    fn an_aborted_run_says_where_it_stood_and_what_stopped_it_and_a_run_that_ended_another_way_says_neither()
     {
        let places = [
            (AbortedAt::Probes, "before its probes"),
            (AbortedAt::Ask, "at its ask"),
            (
                AbortedAt::Operation { index: (2, 1) },
                "before its operation 2.1",
            ),
            (
                AbortedAt::SudoAsk,
                "before its probes, at the ask for the sudo password",
            ),
            (
                AbortedAt::Removals,
                "before its probes, in the removals of what the description stopped naming",
            ),
        ];
        let causes = [
            (AbortedBy::No, "no"),
            (AbortedBy::NotAnAnswer, "not-an-answer"),
            (AbortedBy::Cancel, "cancel"),
            (AbortedBy::Signal, "signal"),
        ];
        for (at, stood) in places {
            for (by, word) in causes {
                let ending = RunEnding::Aborted {
                    resource_epoch: 1,
                    at,
                    by,
                };
                let how = how_ended(AT_SHOWN.to_owned(), &ending);
                // The place is in the words `AbortedAt::words` gives it.
                assert_eq!(how.stood.as_deref(), Some(at.words().as_str()));
                assert_eq!(how.stood.as_deref(), Some(stood), "{at:?}");
                assert_eq!(how.by, Some(word), "{by:?}");
                assert_eq!(how.epoch, Some(2));
            }
        }

        let others = [
            RunEnding::Succeeded { had_changes: true },
            RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::Probe { atom: key("/a") },
                    message: "no such program".to_owned(),
                },
            },
            RunEnding::NeedsApproval {
                resource_epoch: 0,
                ask: EpochAsk::Epoch,
                differences: Vec::new(),
            },
        ];
        for ending in others {
            let how = how_ended(AT_SHOWN.to_owned(), &ending);
            assert_eq!((how.stood, how.by), (None, None), "{ending:?}");
        }
    }

    #[test]
    fn a_failed_run_s_message_holds_its_place_and_is_cut_where_it_is_long() {
        let probe = ended_as(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Probe { atom: key("/a") },
                message: "no such program".to_owned(),
            },
        });
        let long = "m".repeat(2 * bound::MAX_TEXT_BYTES);
        let cut = ended_as(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Environment,
                message: long.clone(),
            },
        });

        assert_eq!(probe["kind"], "probe");
        assert_eq!(probe["message"], "atom file:/a: no such program");
        assert_eq!(probe["epoch"], Value::Null);
        assert_eq!(cut["message"], long[..bound::MAX_TEXT_BYTES]);
        assert_eq!(
            cut["shortened"],
            json!([{ "field": "message", "bytes": long.len() }])
        );
    }

    /// An upgrade that stopped as not as approved gives an entry for
    /// each package that is not as approved, with the versions approved
    /// and the versions found: one at a newer version than approved, one
    /// that waits now and was not approved, and one that waits no
    /// longer.
    #[test]
    fn a_stopped_upgrade_s_differences_are_an_entry_for_each_package_with_the_versions_approved_and_found()
     {
        let step = |from: &str, to: &str| VersionStep {
            from: Some(from.to_owned()),
            to: to.to_owned(),
            left: false,
        };
        let package = |name: &str, approved, found| PackageDifference {
            package: name.to_owned(),
            approved,
            found,
        };
        let upgrade = Unapproved {
            atom: AtomKey::new("apt-upgrade", "packages"),
            difference: Difference::OtherUpgrade {
                predicted: false,
                packages: vec![
                    package(
                        "curl:amd64",
                        Some(step("8.14.1-1", "8.14.1-2")),
                        Some(step("8.14.1-1", "8.14.1-3")),
                    ),
                    package("jq:amd64", None, Some(step("1.7", "1.8"))),
                    package("tar:amd64", Some(step("1.35", "1.36")), None),
                ],
            },
        };
        let message = "resource epoch 1 of 1 is not as its change set approved";

        let ended = ended_as(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::NotAsApproved {
                    resource_epoch: 0,
                    differences: vec![upgrade],
                },
                message: message.to_owned(),
            },
        });

        let entry = |package: &str, approved: Value, found: Value| {
            json!({
                "atom": "apt-upgrade:packages",
                "difference": "OtherUpgrade",
                "predicted": false,
                "item": null,
                "package": package,
                "approved": approved,
                "found": found,
            })
        };
        assert_eq!(
            ended["differences"],
            json!([
                entry(
                    "curl:amd64",
                    json!({ "from": "8.14.1-1", "to": "8.14.1-2", "left": false }),
                    json!({ "from": "8.14.1-1", "to": "8.14.1-3", "left": false }),
                ),
                entry(
                    "jq:amd64",
                    Value::Null,
                    json!({ "from": "1.7", "to": "1.8", "left": false })
                ),
                entry(
                    "tar:amd64",
                    json!({ "from": "1.35", "to": "1.36", "left": false }),
                    Value::Null
                ),
            ])
        );
        assert_eq!(ended["differences_cut"], Value::Null);
        assert_eq!(ended["kind"], "not-as-approved");
    }

    /// An upgrade that differs in more packages than the bound holds is
    /// cut at a whole package, and says how many of how many it holds.
    #[test]
    fn a_stopped_upgrade_of_more_packages_than_the_bound_holds_is_cut_at_a_whole_package_and_says_so()
     {
        let packages = (0..500).map(|at| PackageDifference {
            package: format!("package-{at:05}:amd64"),
            approved: None,
            found: Some(VersionStep {
                from: Some("1.0".to_owned()),
                to: "2.0".to_owned(),
                left: false,
            }),
        });
        let upgrade = Unapproved {
            atom: AtomKey::new("apt-upgrade", "packages"),
            difference: Difference::OtherUpgrade {
                predicted: false,
                packages: packages.collect(),
            },
        };
        // Another atom's difference follows the upgrade's on the stream,
        // and stands ahead of its packages in the result, so the cut
        // never takes it.
        let other = Unapproved {
            atom: key("/etc/motd"),
            difference: Difference::NoChange {},
        };
        let kind = RunErrorKind::NotAsApproved {
            resource_epoch: 0,
            differences: vec![upgrade, other],
        };
        let events = [
            AppUpdate::StreamVersion { version: 21 },
            failed(kind, "not as approved"),
        ];

        let ended = read(&events, 0).expect("a result")["ended"].clone();

        let differences = ended["differences"].as_array().expect("an array");
        let returned = differences.len();
        assert!(1 < returned && returned < 501, "{returned}");
        assert_eq!(differences[0]["atom"], "file:/etc/motd");
        assert_eq!(differences[1]["package"], "package-00000:amd64");
        assert_eq!(
            ended["differences_cut"],
            json!({ "returned": returned, "total": 501 })
        );
        let bytes = serde_json::to_string(&ended["differences"]).expect("encode");
        assert!(bytes.len() <= bound::MAX_ITEM_BYTES, "{}", bytes.len());
    }

    /// A run that ends as not as approved for `count` atoms.
    fn not_as_approved_for(count: usize) -> AppUpdate {
        let differences = (0..count)
            .map(|at| Unapproved {
                atom: key(&format!("/srv/{at:05}")),
                difference: Difference::NoChange {},
            })
            .collect();
        failed(
            RunErrorKind::NotAsApproved {
                resource_epoch: 0,
                differences,
            },
            "not as approved",
        )
    }

    #[test]
    fn differences_over_their_bound_are_cut_at_a_whole_difference_and_say_so() {
        let events = [
            AppUpdate::StreamVersion { version: 21 },
            not_as_approved_for(500),
        ];

        let ended = read(&events, 0).expect("a result")["ended"].clone();

        let differences = ended["differences"].as_array().expect("an array");
        assert_eq!(
            ended["differences_cut"],
            json!({ "returned": differences.len(), "total": 500 })
        );
        assert_eq!(differences[0]["atom"], "file:/srv/00000");
        let bytes = ended["differences"].to_string().len();
        assert!(bytes <= bound::MAX_ITEM_BYTES, "{bytes} bytes");
        // The keys are of one length, so one difference more is as long as
        // the last, with its comma.
        let one_more = differences[0].to_string().len() + 1;
        assert!(bytes + one_more > bound::MAX_ITEM_BYTES, "cut at the bound");
    }

    /// What a run leaves owed shares the bound of its differences, so that
    /// `ended` leaves the events room for an entry. Each list cut says so,
    /// with or without differences beside it.
    #[test]
    fn what_a_run_leaves_owed_and_its_differences_are_within_one_bound_together_and_each_cut_says_so()
     {
        let owed = AppUpdate::HandlersOwed {
            items: (0..2000)
                .map(|at| format!("item{at:05}").parse().expect("a path"))
                .collect(),
        };
        let with_differences = [
            AppUpdate::StreamVersion { version: 37 },
            owed.clone(),
            not_as_approved_for(500),
        ];
        let alone = [
            AppUpdate::StreamVersion { version: 37 },
            owed,
            failed(RunErrorKind::Operation { atoms: Vec::new() }, "failed"),
        ];

        for (events, differences_total) in [(&with_differences[..], 500), (&alone[..], 0)] {
            let ended = read(events, 0).expect("a result")["ended"].clone();
            let owed = ended["owed"].as_array().expect("an array");
            assert_eq!(
                ended["owed_cut"],
                json!({ "returned": owed.len(), "total": 2000 })
            );
            let bytes = ended["differences"].to_string().len() + ended["owed"].to_string().len();
            assert!(bytes <= bound::MAX_ITEM_BYTES, "{bytes} bytes");
            if differences_total == 0 {
                // The keys are of one length: one more is as long as the
                // last, with its comma.
                assert_eq!(owed[0], "item00000");
                let one_more = owed[0].to_string().len() + 1;
                assert!(bytes + one_more > bound::MAX_ITEM_BYTES, "cut at the bound");
            }
        }
    }

    #[test]
    fn the_events_and_how_the_run_ended_are_within_the_bound_together_and_each_cut_says_so() {
        let probes = 2000;
        let mut events = vec![AppUpdate::StreamVersion { version: 21 }];
        events.extend((0..probes).map(|at| AppUpdate::ResourceStatesNodeStart {
            atom: key(&format!("/srv/{at:05}")),
        }));
        events.push(not_as_approved_for(500));
        let total = events.len();

        // Each result from the cursor the one before it gave, to the last.
        let mut results = Vec::new();
        let mut from = 0;
        loop {
            let result = read(&events, from).expect("a result");
            from = result["next"].as_u64().expect("a cursor");
            let whole = result["cut"].is_null();
            results.push(result);
            if whole {
                break;
            }
        }

        assert!(results.len() > 2, "the record is over the bound");
        let mut seqs = Vec::new();
        for result in &results {
            let entries = result["events"].as_array().expect("an array");
            let within = result["events"].to_string().len() + result["ended"].to_string().len();
            assert!(within <= bound::MAX_LIST_BYTES, "{within} bytes");
            assert_eq!(result["ended"]["how"], "failed", "whatever was cut");
            let left = total - seqs.len();
            if entries.len() < left {
                // Each line is an entry here, so the lines left are the
                // entries left.
                assert_eq!(
                    result["cut"],
                    json!({ "returned": entries.len(), "lines_left": left - entries.len() })
                );
                // The entries are of one length, so one more is as long as
                // the last, with its comma.
                let one_more = entries[entries.len() - 1].to_string().len() + 1;
                assert!(
                    within + one_more > bound::MAX_LIST_BYTES,
                    "cut at the bound"
                );
            }
            seqs.extend(entries.iter().map(|entry| entry["seq"].as_u64()));
        }
        let every: Vec<Option<u64>> = (0..total as u64).map(Some).collect();
        assert_eq!(seqs, every, "each line once, in order");
    }

    #[test]
    fn an_event_whose_entry_is_over_its_bound_is_named_and_counted_and_the_cursor_moves_on() {
        let names: Vec<SelectionName> = (0..2000)
            .map(|at| format!("web/item-{at:05}").parse().expect("a path"))
            .collect();
        let start = RunStart::new(run(), "plans/web.lusid".to_owned(), names);
        let events = [
            AppUpdate::StreamVersion { version: 21 },
            AppUpdate::RunStarted(start),
            AppUpdate::ResourcesStart {},
        ];

        let result = read(&events, 0).expect("a result");

        let entry = &result["events"][1];
        assert_eq!(entry["event"], "TooLong");
        assert_eq!(entry["of"], "RunStarted");
        assert_eq!(entry["seq"], 1);
        assert!(
            entry["bytes"].as_u64() > Some(bound::MAX_ITEM_BYTES as u64),
            "{entry}"
        );
        assert_eq!(result["events"][2]["event"], "ResourcesStart");
        assert_eq!(result["next"], 3);
        assert_eq!(result["cut"], Value::Null);
    }

    #[test]
    fn a_long_text_of_an_entry_is_cut_and_the_entry_says_which() {
        let long = "e".repeat(2 * bound::MAX_TEXT_BYTES);
        let events = [
            AppUpdate::StreamVersion { version: 21 },
            AppUpdate::ResourceApplyFailed {
                atom: key("/srv/a"),
                error: long.clone(),
            },
        ];

        let result = read(&events, 0).expect("a result");

        assert_eq!(
            result["events"][1],
            json!({
                "seq": 1,
                "at": AT_SHOWN,
                "event": "ResourceApplyFailed",
                "atom": "file:/srv/a",
                "error": long[..bound::MAX_TEXT_BYTES],
                "shortened": [{ "field": "error", "bytes": long.len() }],
            })
        );
    }

    /// What an upgrade leaves is as long as the machine's packages, so
    /// its entry is cut as any text is, and says so.
    #[test]
    fn the_entry_of_the_packages_an_upgrade_leaves_is_cut_to_the_bound_and_says_so() {
        let packages = (0..500).map(|at| lusid_resource::LeftPackage {
            package: format!("package-{at:05}:amd64"),
            at: "1.0".to_owned(),
            waits: "2.0".to_owned(),
            reason: None,
        });
        let left = lusid_resource::Left::Packages(packages.collect());
        let whole = left.to_string();
        let events = [
            AppUpdate::StreamVersion { version: 21 },
            AppUpdate::ResourceLeftOffline {
                atom: AtomKey::new("apt-upgrade", "packages"),
                left,
            },
        ];

        let result = read(&events, 0).expect("a result");

        assert!(whole.len() > bound::MAX_TEXT_BYTES);
        assert_eq!(
            result["events"][1],
            json!({
                "seq": 1,
                "at": AT_SHOWN,
                "event": "ResourceLeftOffline",
                "atom": "apt-upgrade:packages",
                "left": whole[..bound::MAX_TEXT_BYTES],
                "shortened": [{ "field": "left", "bytes": whole.len() }],
            })
        );
    }

    #[test]
    fn a_row_says_how_its_run_ended_in_words_of_a_fixed_length_and_cuts_why_a_record_is_unread() {
        let listed = |ended: Option<RunEnding>, unread: Option<String>| ListedRun {
            run: run(),
            began: Some(AT.parse().expect("the test's time is one")),
            started: Some(RunStart::new(
                run(),
                "plans/web.lusid".to_owned(),
                vec!["web/conf".parse().expect("a path")],
            )),
            ended: ended.map(|ending| ListedEnded {
                at: AT.parse().expect("the test's time is one"),
                ending,
            }),
            in_flight: false,
            unread,
        };
        let long = "m".repeat(2 * bound::MAX_TEXT_BYTES);
        let AppUpdate::RunEnded(stopped) = not_as_approved_for(3) else {
            panic!("a final event");
        };

        let written =
            |listed: &ListedRun| serde_json::to_value(row(listed).expect("a row")).expect("encode");
        let failed = written(&listed(Some(stopped), None));
        let in_flight = written(&ListedRun {
            in_flight: true,
            ..listed(None, None)
        });
        let unread = written(&ListedRun {
            began: None,
            started: None,
            ..listed(None, Some(long.clone()))
        });
        // A run of a great many names: its row holds none of them, and
        // says so, where it would else be over the list's bound alone.
        let names: Vec<SelectionName> = (0..2000)
            .map(|at| format!("web/item-{at:05}").parse().expect("a path"))
            .collect();
        let names_bytes = serde_json::to_string(&names).expect("encode").len();
        let many = written(&ListedRun {
            started: Some(RunStart::new(run(), "plans/web.lusid".to_owned(), names)),
            ..listed(None, None)
        });

        assert_eq!(
            failed,
            json!({
                "run": RUN,
                "kind": "apply",
                "began": AT_SHOWN,
                "plan": "plans/web.lusid",
                "selection": ["web/conf"],
                "change_set": null,
                "ended": {
                    "at": AT_SHOWN,
                    "how": "failed",
                    "had_changes": null,
                    "kind": "not-as-approved",
                    "epoch": 1,
                    "stood": null,
                    "by": null,
                },
                "in_flight": false,
                "unread": null,
                "shortened": [],
            })
        );
        assert_eq!(in_flight["ended"], Value::Null);
        assert_eq!(in_flight["in_flight"], true);
        assert_eq!(unread["unread"], long[..bound::MAX_TEXT_BYTES]);
        assert_eq!(
            unread["shortened"],
            json!([{ "field": "unread", "bytes": long.len() }])
        );
        assert_eq!(unread["plan"], Value::Null);
        assert_eq!(unread["began"], Value::Null);
        assert!(names_bytes > bound::MAX_LIST_BYTES, "{names_bytes} bytes");
        assert_eq!(many["selection"], json!([]));
        assert_eq!(
            many["shortened"],
            json!([{ "field": "selection", "bytes": names_bytes }])
        );
        assert_eq!(many["plan"], "plans/web.lusid");
    }

    #[test]
    fn a_row_of_three_texts_of_any_length_is_under_the_list_s_bound_and_says_what_it_cut() {
        let long = "p".repeat(2 * bound::MAX_LIST_BYTES);
        let names: Vec<SelectionName> = (0..2000)
            .map(|at| format!("web/item-{at:05}").parse().expect("a path"))
            .collect();
        // The longest places an aborted run can stand at: before an
        // operation of the largest index, and in the removals, whose words
        // are longer still.
        let largest = AbortedAt::Operation {
            index: (usize::MAX, usize::MAX),
        };
        for at in [largest, AbortedAt::Removals] {
            let listed = ListedRun {
                run: run(),
                began: Some(AT.parse().expect("the test's time is one")),
                started: Some(RunStart::new(run(), long.clone(), names.clone())),
                ended: Some(ListedEnded {
                    at: AT.parse().expect("the test's time is one"),
                    ending: RunEnding::Aborted {
                        resource_epoch: usize::MAX - 1,
                        at,
                        by: AbortedBy::NotAnAnswer,
                    },
                }),
                in_flight: false,
                unread: Some(long.clone()),
            };

            let row = serde_json::to_value(row(&listed).expect("a row")).expect("encode");

            let bytes = row.to_string().len();
            assert!(bytes < bound::MAX_LIST_BYTES - 2, "{at:?}: {bytes} bytes");
            // The doc of `row` counts a row as under 13 KiB.
            assert!(bytes < 13 * 1024, "{at:?}: {bytes} bytes");
            assert_eq!(row["ended"]["stood"], at.words(), "{at:?}");
            assert_eq!(row["ended"]["by"], "not-an-answer", "{at:?}");
            assert_eq!(row["plan"], long[..bound::MAX_TEXT_BYTES]);
            let fields: Vec<&Value> = row["shortened"]
                .as_array()
                .expect("an array")
                .iter()
                .map(|shortened| &shortened["field"])
                .collect();
            assert_eq!(fields, ["selection", "plan", "unread"]);
        }
    }
}
