//! The core of a run: what the worker decides once a plan is a tree of
//! atoms in epochs, and none of what it does.
//!
//! A [`Run`] is where one run stands. [`Run::start`] and [`Run::step`] are
//! pure: each returns the [`Effect`]s the driver is to do, in order, and
//! the driver feeds back what came of each as an [`Input`]. Nothing here
//! reads a machine, a clock or a stream, so a test steps a whole run with
//! values alone. The driver is `drive` in `lib.rs`.
//!
//! What the core decides, per resource epoch:
//!
//! - **The probes.** Every atom of the epoch is probed, all asked for in
//!   one effect. Nothing is diffed until every probe is back, and then the
//!   atoms are taken in the epoch's order, whatever order the probes came
//!   back in.
//! - **The approval.** No operation is asked for that no approval covers.
//!   An approval is one thing, given in one of two ways. With no change
//!   set ([`Writes::Asked`]) it is given a step at a time: an epoch in
//!   which an atom changes, or a handler is due, asks
//!   ([`Effect::AskApproval`], which the driver writes as
//!   [`AppUpdate::EpochReady`]), and a yes approves what that ask
//!   showed. An epoch with nothing to do asks nothing. With a change set
//!   ([`Writes::Approved`]) it was given whole, before the run: the epoch
//!   asks nothing, and goes on only where what it found is what the
//!   change set holds for it. One thing such a run still asks about: a
//!   change the preview could not know, below.
//! - **An ask nobody answers.** The core does not know who is there to
//!   answer, nor the token an answer names the ask by, which is random:
//!   it says what to ask and the driver says what came of it. Where
//!   nobody is there ([`Input::Unanswered`]) the run ends as one that
//!   needs approval ([`Ending::NeedsApproval`]), before the epoch's first
//!   operation.
//! - **The managed set.** An apply records every atom of an epoch in its
//!   set ([`Effect::Record`]) as the epoch's change phase begins: once the
//!   epoch's changes are approved, and before its first operation is asked
//!   for. Each atom is recorded with what lusid did first to its thing,
//!   read from this epoch's probe, one that stands as it is among them, as
//!   found. An epoch that no approval covers records nothing, and neither
//!   does a preview.
//! - **What the plan stopped naming.** Before its first probe a run is
//!   handed the entries of its managed set ([`Run::begin`]), and reads
//!   them against the whole tree ([`candidates`]). A key the set holds
//!   and no part of the tree names is a candidate, whatever part of the
//!   plan the run covers, and a run of a part has as candidates only the
//!   keys recorded at a path under its selection. One lusid found or
//!   changed is forgotten: an apply asks for its entry to be dropped
//!   ([`Effect::Forget`]), and a preview only says so. One lusid made
//!   goes by its type's undo ([`Undo`]): it is removed, below; or it is
//!   left, where the type says lusid never takes such a thing back, and
//!   its entry is dropped by the same effect, with no probe; or it
//!   stays in the set and waits, where the type's undo is not built. A
//!   candidate that another set of the machine holds ([`Others`]) is
//!   dropped from the run's set the same way, whatever lusid did first
//!   to it, and never waits: the thing is that description's still. A
//!   candidate the plan names to forget ([`Planned::forget`]), which
//!   no other set holds, is dropped the same way, whatever lusid did
//!   first to it and whatever its type's undo, and the refusal below
//!   counts a key named to forget neither as dropped nor as kept. The
//!   run says each ([`AppUpdate::SetHoldsUnnamed`]), the last with each
//!   such set's name, and says where the machine has no set, which
//!   leaves nothing to read. No operation is asked for a key that is
//!   forgotten, left or dropped: its thing stays as it is.
//! - **The removals.** A candidate lusid made whose type's undo is an
//!   atom ([`Resource::undo`], [`Undo::Remove`]) is removed by an apply,
//!   before the first epoch's probes, so before every addition. The undo
//!   is the atom that wants the thing gone, and a removal is that atom's
//!   probe and its change.
//!   - An apply reads the sets again once it is their writer
//!     ([`Effect::Reread`]): the candidates came of a read that held no
//!     lock. A key another set has come to hold is dropped and left.
//!   - Each removal is probed ([`Effect::ProbeRemovals`]). One that
//!     finds nothing there has its entry dropped, with nothing asked.
//!     So has one that finds its thing there and not as lusid wrote it
//!     ([`Resource::left`]): the thing is left, and the run says why.
//!     A directory lusid made is removed only where it is empty, so one
//!     that holds anything is left so. One dropped together with what
//!     lusid made in it is removed after those things
//!     ([`removal_order`]), and is read as holding what its probe found
//!     less what the run takes from it ([`Resource::counted_out`]): the
//!     probes are all made before the first removal.
//!     The undo of a secret's file holds no digest here: the driver
//!     probes it against the one beside the set
//!     ([`Run::removals_of_secrets`]).
//!   - With no change set the rest are asked about in one ask
//!     ([`EpochAsk::Removals`]), and a yes removes them one at a time, a
//!     thing before what it required ([`removal_order`]). An entry is
//!     dropped as its thing is removed, so a run that stops in the
//!     middle leaves the entries of what it did not remove. A removal
//!     fires no handler.
//!   - A preview probes them too, with no second read, since it takes no
//!     lock and removes nothing. Its change set holds each whose thing
//!     is there, as lusid wrote it ([`RemovedChange`]), and every answer
//!     of such a change set follows a change: an apply makes the
//!     removals first.
//!   - An apply held to a change set asks nothing: it makes the removals
//!     its change set holds, and ends before any removal and any
//!     operation where they are not as approved
//!     ([`Ending::RemovalsNotAsApproved`]): the set gives one the change
//!     set does not hold or holds another way, or the change set holds
//!     one the run would not make.
//! - **A plan that names nothing lusid made.** Where the set records a
//!   key as made, and every such key is a candidate, the run ends as it
//!   begins ([`Ending::EveryMadeDropped`]), an apply and a preview alike:
//!   a description emptied by mistake would read so. It is the one
//!   effect of that call, so nothing is forgotten, no key is dropped as
//!   another set's and nothing is probed. A candidate another set holds
//!   counts, and so does one whose type leaves the thing or has no
//!   undo built.
//! - **The change phase** ([`Phase::Change`]). The operations of the
//!   epoch's changes are ordered into operation epochs, merged by family
//!   within each, and run one at a time.
//! - **The on-change phase** ([`Phase::OnChange`]). The handlers of each
//!   plan item whose last atom is in this epoch, and of which an atom
//!   changed in this epoch or an earlier one, run the same way. A handler
//!   fires once. An atom that several items declare is an atom of each of
//!   them, so a change to it fires the handlers of each, once each.
//! - **What is owed.** A handler is owed from the start of the change
//!   phase that holds a change which fires it, until every operation that
//!   ran for its item has ended well. The core says each item as it comes
//!   to be owed ([`AppUpdate::HandlersOwed`]) and as it is settled
//!   ([`AppUpdate::HandlersSettled`]), by the item's path, so the stream
//!   of a run that stops at any point between the two says what the run
//!   leaves owed. On a machine that is not booted, an item whose every
//!   handler is nothing to do there is never owed.
//! - **What is carried in.** A run on a machine that is booted is handed
//!   ([`Run::start`]) the items of its plan file whose handlers the apply
//!   before left owed, each by its path. The core matches each to the
//!   plan as it is now. An item the plan gives handlers, of which the run
//!   covers an atom, has them due in the on-change phase of its last
//!   epoch the run covers, as a change would have them: once, with what
//!   this run's own changes fire, behind that epoch's approval. Where no
//!   atom of the item changed, their operations run for the atoms of the
//!   item the run covers. An item the plan gives no handlers to fire is
//!   dropped, and an apply says so ([`AppUpdate::HandlersDropped`]). One
//!   of which the run covers no atom is carried on, with nothing said.
//!   - An apply with no change set shows them as owed in that epoch's
//!     ask.
//!   - A preview fires nothing and drops nothing: its change set holds
//!     each as owed ([`FiredHandler::owed`]), and each counts as a change
//!     for the atoms of the epochs after it.
//!   - An apply held to a change set fires those the change set holds as
//!     owed, and that mark approves the item's handlers whole, whichever
//!     atoms fire them. One the change set does not hold so is carried
//!     on: the run goes on, and the item is settled only where one of the
//!     run's own approved changes fires it.
//! - **A failure.** The first probe or operation that fails ends the run.
//!   The text of an operation's failure goes into its events through the
//!   run's redactor ([`message_for_stream`]).
//!
//! A run held to a change set stops before the first operation of an epoch
//! that is not as approved ([`Ending::NotAsApproved`]): an atom would change
//! where no change was approved, would change another way, or would not
//! change where a change was approved on an answer that was no prediction,
//! or a handler is due that the change set does not hold so. The core
//! cannot tell a machine or a plan that changed from a prediction that
//! missed, so both stop the run, and the ending says which answers were
//! predictions.
//!
//! A change approved as a prediction, ahead of an earlier change, that
//! turns out not to be needed stops nothing: the atom is as the plan wants
//! it, nothing is done for it, and the epoch goes on. Its item's handlers
//! fire for those of their approved atoms that did change, with the
//! operations approved for them, and not at all where none did. Nor does
//! a predicted write of a file that leaves what the approved one does and
//! replaces other bytes, where something the run does before it can write
//! a file: a change of an earlier epoch, handlers that are owed and fire
//! in one, or a removal of anything but a file or an empty directory
//! ([`Approved::difference`]).
//!
//! An atom the preview could not probe is as approved where it turns out
//! not to change. Where it turns out to change, nothing has approved that
//! change, nor the handlers it fires, and nothing is wrong either: the
//! preview could not know. Such an epoch, with nothing else in it that is
//! not as approved, is asked about ([`AppUpdate::EpochReady`], which shows
//! those changes alone), and a yes approves them and the handlers they
//! fire, in this epoch or a later one. An epoch that also holds an atom
//! that is not as approved stops as any such epoch does.
//!
//! On a machine that is not booted ([`Machine::Offline`]) such an epoch
//! is not asked about: a run into a root is a rehearsal, which runs to
//! its end. The run applies those changes and the handlers they fire, and
//! says that it did so with no approval
//! ([`AppUpdate::UnknownsAppliedOffline`]). Nothing else of the change set
//! is loosened there: an epoch that is not as approved stops the run.
//!
//! A preview is the same run with the writes off ([`Writes::Off`]). Every
//! epoch is probed and diffed as above, and none asks and none runs an
//! operation, so each atom is probed before any change is made. The run
//! keeps each atom's answer, and ends by sending the whole plan's
//! [`ChangeSet`]: the answers, and the handlers that would fire.
//!
//! A preview's probe may meet something that is not there yet, such as a
//! program an earlier item is to put in place. Where the atom's type says
//! so ([`ResourceStateError::cannot_probe_yet`]) and something the atom
//! requires is still to be applied, the atom is unknown: it has no state,
//! no change and no event of the epoch, and the change set says so. Where
//! nothing it requires is still to be applied, the probe has failed. An
//! apply probes an atom once what it requires has been applied, so there
//! such a probe has always failed.
//!
//! A run may cover a part of the plan alone: the atoms a selection names,
//! and every atom those require ([`Selected`]). An atom that is left out is
//! in no epoch, so it is never probed and never changed, and a handler
//! fires as it would in a run of the whole plan, for the atoms that are
//! covered. Such a run opens by saying which atoms it covers
//! ([`AppUpdate::RunCovers`]), so that a reader of its stream knows each
//! other atom as left out, and names an atom it leaves out in no event. A
//! preview's change set then holds the selection's names, and marks each
//! atom that was pulled in.
//!
//! A run may be told a side of the description ([`Sided`]). It then
//! leaves each atom of the other side as a selection leaves an atom out:
//! in no epoch, never probed and never changed. It says which it leaves
//! as it opens ([`AppUpdate::RunLeaves`]), after what its selection
//! covers, and a preview's change set holds the side. A side wins over a
//! selection: an atom of the other side is left though a name names it
//! or a named atom requires it. One thing is refused and not left: a
//! user's run that was asked by name for what needs root
//! ([`Run::of_a_user`]). No atom waits on one the run leaves: where an
//! atom of one side requires one of the other, the other side's run goes
//! first.
//!
//! The core addresses an atom by its arena index in the tree, which is its
//! own address for the atom, and the driver's in a probe and its answer.
//! Every event the core makes names the atom by its key, and so does the
//! ending of a run that failed: an index is no name, and goes no further
//! than the driver.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Display;
use std::mem::Discriminant;

use lusid_apply_stdio::{
    AbortedAt, AbortedBy, Answer, AppUpdate, AtomAnswer, Carried, ChangeLabel, ChangeSet, Covered,
    Difference, Dropped, DroppedWhy, EpochAsk, EpochSummary, FiredHandler, HeldByOthers, ListCheck,
    OffTheList, Phase, Removal, RemovalCame, RemovedChange, RunName, Unapproved, Unnamed,
    UnnamedKey, WhyLeft, written_alike,
};
use lusid_causality::{EpochError, compute_epochs};
use lusid_operation::Operation;
use lusid_plan::{
    Atom, ItemPlace, PlanFlatTree, PlanFlatTreeNode, PlanMeta, PlanNodeId, PlanPath, PlanTree,
    Selected, SubItemScope, map_plan_subitems,
};
use lusid_resource::{
    AtomKey, Fetch, Left, Made, Offline, Resource, ResourceChange, ResourceChangeTrait,
    ResourceState, ResourceStateError, Undo,
    apt::{Compared, Differs, Held, Installed, compared},
};
use lusid_secrets::Redactor;
use lusid_tree::Tree;

use crate::approval::Approved;
use crate::list::{List, handlers_off, is_a_command};
use crate::message::message_for_stream;
use crate::offline::{Machine, RefusedOffline, RefusedPart};
use crate::pinned::Unpinned;
use crate::set::{Entry, Others};
use crate::side::{NeedsRoot, NeverAsRoot, Sided};
use crate::sources::Source;

/// Whether a run makes the changes it finds, and what approves them.
#[derive(Debug)]
pub(crate) enum Writes {
    /// An apply with no change set: the changes of each epoch are asked
    /// about, and made before the next epoch is probed. A yes to an ask
    /// approves what that ask showed.
    Asked,

    /// An apply held to a change set, which approved its changes before
    /// it began: an epoch found as the change set holds it is applied with
    /// nothing asked, and the run stops before the first operation of one
    /// that is not. It asks about one thing: an atom the preview could not
    /// probe that turns out to change. On a machine that is not booted it
    /// asks about nothing, and applies that change. Its removals are
    /// those the change set holds, made with nothing asked.
    Approved { approved: Approved },

    /// A preview: every epoch is probed and diffed, and the run asks for
    /// no approval and no operation. It ends by sending the change set.
    Off,
}

/// What the driver feeds the core: what came of an effect, or a cancel.
///
/// `F` is the driver's account of why an operation failed, which may be
/// the operation's own error or a fault in carrying its output. The core
/// reads no more of it than its message, which it redacts for its events,
/// and hands it back as it was in [`Ending::OperationFailed`].
#[derive(Debug)]
pub(crate) enum Input<F> {
    /// What a probe found: the atom's state, or why it could not be read.
    /// `atom` is the [`Probe::atom`] of the probe this answers.
    Probed {
        atom: usize,
        found: Result<ResourceState, ResourceStateError>,
    },

    /// What the operation that was out did.
    OperationDone(Result<(), F>),

    /// A yes to the approval the run asked for.
    Approved,

    /// The machine's other sets as they are now that the run is the
    /// sets' one writer, which answers [`Effect::Reread`]: the driver
    /// has held the run's own set to the entries that effect named.
    Reread { others: Others },

    /// Nobody is there to answer the ask: no front end that answers was
    /// attached when the driver looked, or each that was has left with no
    /// answer. The run ends as one that needs approval
    /// ([`Ending::NeedsApproval`]), and asks for no operation of the
    /// epoch.
    Unanswered,

    /// Stop the run, which `by` asked for. A cancel may come at any step.
    /// The run ends at once, as aborted at the epoch it stands in, and
    /// asks for no probe and no operation more. Nothing is undone: the
    /// operations of that epoch that have run stay run.
    ///
    /// It is fed in place of the answer the run waits on, so the ending
    /// says where the run stood by what that was
    /// ([`Ending::Aborted`]). An operation that is out when a cancel
    /// comes is the driver's to wait for: it feeds that operation's end
    /// first, and the cancel in place of the next thing the run asks for.
    /// What is fed after the end is dropped, as every input is.
    Canceled { by: AbortedBy },
}

/// What the core asks of the driver. The driver does a step's effects in
/// order. [`Emit`](Effect::Emit), [`Record`](Effect::Record),
/// [`Forget`](Effect::Forget) and [`End`](Effect::End) take no answer, and
/// each other effect is answered with one [`Input`], a set of probes with
/// one for each.
#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "an effect lives for one step, in a list the driver drains, so a box around each event would save nothing"
)]
pub(crate) enum Effect<F> {
    /// Write this event as the next line of the stream.
    Emit(AppUpdate),

    /// Make the probes of this epoch, which may be made together, and
    /// answer each with [`Input::Probed`].
    Probe {
        resource_epoch: usize,
        probes: Vec<Probe>,
    },

    /// Make the probes of the run's removals, as [`Effect::Probe`] has
    /// those of an epoch, and answer each with [`Input::Probed`]. A
    /// probe's `atom` is the removal's place among them, and it has no
    /// start event: its key is of no atom of the tree.
    ProbeRemovals { probes: Vec<Probe> },

    /// Read the machine's sets again, now that the run is their one
    /// writer: hold the run's own set to `entries`, each whole as the
    /// run was handed it, and answer with [`Input::Reread`], the other
    /// sets' keys as they are now. `entries` are those the run is to
    /// remove the things of. A set that holds one of them otherwise
    /// ends the run, as it does for an entry to forget.
    Reread { entries: Vec<Entry> },

    /// Ask for an approval of what `summary` shows: an epoch, the run's
    /// removals, or in a run
    /// held to a change set the changes of an epoch that the preview could
    /// not know. The driver writes the ask, [`AppUpdate::EpochReady`], of
    /// `resource_epoch` and `summary`, with a token it makes up for this
    /// ask alone, which an answer names the ask by. The core holds no
    /// token: it is random, and the core's steps are the same from run to
    /// run. Answer with [`Input::Approved`], [`Input::Canceled`] or
    /// [`Input::Unanswered`].
    AskApproval {
        resource_epoch: usize,
        summary: EpochSummary,
    },

    /// Run this operation, and answer with [`Input::OperationDone`], or
    /// with [`Input::Canceled`] in its place, the operation not started.
    /// `index` is the operation's place in the stream, and `atoms` are the
    /// keys of the atoms it runs for, in the tree's order: each has a
    /// change that an approval covers. One operation is out at a time.
    /// `started` is the event that says the operation has started, which
    /// the driver writes as it starts the operation and no sooner, so the
    /// stream never says of an operation that was not run that it started.
    RunOperation {
        index: (usize, usize),
        atoms: Vec<AtomKey>,
        operation: Operation,
        started: AppUpdate,
    },

    /// Record these entries in the run's managed set, and go on once they
    /// are on disk: the atoms of `resource_epoch` that the run covers, in
    /// the epoch's order, each as this epoch's probe read it. It comes
    /// before the effect of the epoch's first operation, so the set names
    /// a thing before the run touches it, and a run that stops anywhere
    /// after leaves what it did. Only an apply asks for it.
    Record {
        resource_epoch: usize,
        entries: Vec<Entry>,
    },

    /// Forget these entries of the run's managed set, and go on once the
    /// set is on disk without them: the keys the plan stopped naming
    /// that lusid found or changed, and then those another set of the
    /// machine holds, each entry whole as the run was handed it. Nothing
    /// is done to the thing an entry names by this effect. It comes before
    /// the run's first probe of its plan, and only an apply asks for it.
    /// A removal asks for it too, of its own entry, once the thing is
    /// removed, was found not to be there, or is another set's.
    Forget { entries: Vec<Entry> },

    /// The run has ended. It is a step's last effect, and the run's.
    End(Ending<F>),
}

/// What a run holds of one atom of an epoch whose probes are out.
#[derive(Debug)]
enum ProbeEnd {
    /// The atom's state, as its probe read it.
    State(ResourceState),

    /// A preview's atom of which nothing says whether it would change: it
    /// cannot be probed yet, or it stands behind a probe that failed and
    /// was not probed.
    Unknown,

    /// A preview's atom whose probe failed, with the failure's message as
    /// the stream gives it.
    Failed(String),
}

/// One probe to make.
#[derive(Debug)]
pub(crate) struct Probe {
    /// The core's address for the atom, to hand back in
    /// [`Input::Probed`].
    pub(crate) atom: usize,
    pub(crate) resource: Resource,
    /// Whether a failure of the probe is an answer, which the driver
    /// feeds back with the epoch's others: the run is a preview, which
    /// goes on past a probe that fails. In an apply it is fed alone, and
    /// ends the run.
    pub(crate) goes_on_past_a_failure: bool,
    /// The event that says this probe has started. The driver sends it as
    /// the probe starts and no sooner, so the stream never says of a probe
    /// that was not made that it started. `None` for a removal's probe.
    pub(crate) started: Option<AppUpdate>,
}

/// How a run ended.
#[derive(Debug)]
pub(crate) enum Ending<F> {
    /// Every epoch was processed. `had_changes` says whether the run
    /// changed an atom or fired a handler it carried in, which a preview
    /// never does.
    Succeeded { had_changes: bool },

    /// The run was canceled in this epoch. `at` is where it stood, read
    /// off what the run waited on as the cancel was fed: the epoch's
    /// probes, its ask, or an operation, which the cancel was fed in place
    /// of. `by` is what asked for the cancel.
    Aborted {
        resource_epoch: usize,
        at: AbortedAt,
        by: AbortedBy,
    },

    /// The atom of this key could not be probed, in an apply.
    ProbeFailed {
        atom: AtomKey,
        error: ResourceStateError,
    },

    /// A preview went on past each probe that failed, and sent its change
    /// set, which answers failed for each. `failed` holds each such atom's
    /// key with its probe's message as the change set gives it, in the
    /// order of the keys, never empty.
    ProbesFailed { failed: Vec<(AtomKey, String)> },

    /// An operation failed. `atoms` are the keys of the atoms it ran for,
    /// in the tree's order.
    OperationFailed { atoms: Vec<AtomKey>, failure: F },

    /// The operations of an epoch's changes could not be ordered.
    Unordered(EpochError<PlanNodeId>),

    /// The machine is not booted, and the run covers what cannot be
    /// applied to one: `refused`, never empty. Nothing was probed.
    RefusedOffline { refused: Vec<RefusedOffline> },

    /// Every key the run's set records as made is one the plan stopped
    /// naming: `dropped`, never empty. The run ended as it began, with
    /// this as the one effect of [`Run::begin`]: nothing was forgotten,
    /// no key was dropped as another set's, and nothing was probed.
    EveryMadeDropped { dropped: Vec<DroppedMade> },

    /// The machine is locked, and packages of it are installed at a
    /// later version than its lock holds: `ahead`, never empty. The run
    /// ended as the one effect of [`Run::held_to`], before it began:
    /// nothing was probed, and no set was read.
    AheadOfLock { ahead: Vec<Differs> },

    /// The machine is locked, and the run covers a fetch that is not
    /// pinned, `fetches`, or the machine holds a source of apt's that
    /// its lock does not, `sources`: one of the two is never empty. The
    /// run ended as the one effect of [`Run::pinned_to`], before it
    /// began: nothing was probed, and no set was read.
    NotPinned {
        fetches: Vec<Unpinned>,
        sources: Vec<Source>,
    },

    /// The run is held to a change set, and its removals are not as
    /// that approved: `differences`, never empty, each of a removal
    /// ([`Difference::of_a_removal`]). Nothing was removed, and no
    /// operation was asked for.
    ///
    /// Where the change set holds a removal that the first read of the
    /// set does not give, the run ended as it began, with this as the
    /// one effect of [`Run::begin`]: nothing was forgotten and nothing
    /// probed. Any other is found once the run is its sets' writer and
    /// has forgotten what the plan stopped naming that lusid found or
    /// changed.
    RemovalsNotAsApproved { differences: Vec<Unapproved> },

    /// A removal the run was to make takes a thing the run keeps:
    /// `taken`, never empty ([`TakenKept`]). A package's removal takes
    /// every package that needs it, and one of those is one the plan
    /// still wants there or one another set of the machine holds. Found
    /// once the removal's probe is back, an apply and a preview alike.
    ///
    /// Of the removals the set gives, it ends the run before any of
    /// them is made and before an entry of one is dropped. Of an item
    /// that wants a package gone, it ends the run as that item's epoch
    /// is diffed, before the epoch's ask and its record: what the run
    /// did before that epoch is done.
    TakesKept { taken: Vec<TakenKept> },

    /// What is at the thing of this key, which the run was to remove,
    /// could not be read. Nothing was removed.
    RemovalProbeFailed {
        key: AtomKey,
        error: ResourceStateError,
    },

    /// An operation that removes the thing of this key failed. Its entry
    /// stays in the set, and the removals before it stay done.
    RemovalFailed { key: AtomKey, failure: F },

    /// What the run found in this epoch is not what its change set
    /// approved, so it stopped before the epoch's first operation.
    /// `differences` are the atoms that are not as approved, in the epoch's
    /// order, and after them those that fire a handler the change set does
    /// not hold.
    NotAsApproved {
        resource_epoch: usize,
        differences: Vec<Unapproved>,
    },

    /// The run asked in this epoch and nobody was there to answer, so it
    /// stopped before the epoch's first operation. `ask` is which ask it
    /// was.
    ///
    /// The removals' ask is of no epoch: `resource_epoch` is 0, the
    /// epoch the run had not begun, and `differences` is empty.
    ///
    /// For an unknown's, nothing else of the epoch is other than its
    /// change set approved, and `differences` are the atoms the preview
    /// could not probe that turn out to change, in the epoch's order, and
    /// after them the handlers their changes fire, each under the atoms
    /// that fire it. For an epoch's, in a run held to no change set,
    /// `differences` is empty.
    NeedsApproval {
        resource_epoch: usize,
        ask: EpochAsk,
        differences: Vec<Unapproved>,
    },

    /// The run is a user's own, which starts no `sudo`, and it holds
    /// what needs root: `needs`, never empty. The run ended as the one
    /// effect of [`Run::of_a_user`], before it began, with no set read,
    /// or of [`Run::begin`], where the set says to remove a thing under
    /// `sudo`: nothing was probed or forgotten, and the set is as it
    /// was.
    NeedsRoot { needs: Vec<NeedsRoot> },

    /// The machine holds a list, and the run holds what the list does
    /// not allow: `off`, never empty and never cut. `check` is the check
    /// that refused the run ([`Run::listed`]). The whole change set's:
    /// no removal and no operation was asked for, and a preview sent
    /// its change set first, but for one that covers a `command` atom,
    /// which ended before any probe. The removals': none was made. An
    /// epoch's: the run stopped before that epoch's ask and its first
    /// operation, and what it did before stays done.
    OffTheList {
        check: ListCheck,
        off: Vec<OffTheList>,
    },
}

/// What an operation runs for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RunsFor {
    /// The atoms, each by its arena index: the one atom of a change, and
    /// the atoms that fired a handler. An operation that fails names
    /// them.
    atoms: BTreeSet<usize>,
    /// The plan-item branches whose handler the operation is, each by its
    /// arena index, and none for the operation of a change. An item is
    /// settled once each operation that runs for it has ended well.
    items: BTreeSet<usize>,
}

impl RunsFor {
    /// An operation of the change of `atom`.
    fn change_of(atom: usize) -> Self {
        Self {
            atoms: BTreeSet::from([atom]),
            items: BTreeSet::new(),
        }
    }

    /// Runs for what `other` runs for too.
    fn extend(&mut self, other: &RunsFor) {
        self.atoms.extend(&other.atoms);
        self.items.extend(&other.items);
    }
}

/// An operation, or a subtree of them, with what it runs for.
type Attributed<T> = (RunsFor, T);

/// A plan as a run is given it: read, and its atoms ordered.
pub(crate) struct Planned {
    /// The tree of atoms, in which a key names one atom.
    pub(crate) tree: PlanTree<Atom>,
    /// The atoms in their resource epochs, each with its arena index in
    /// `tree`.
    pub(crate) epochs: Vec<Vec<(usize, Resource)>>,
    /// For each atom that requires another, the atoms it requires
    /// directly, each by its arena index: the edges `epochs` was ordered
    /// by.
    pub(crate) requires: HashMap<usize, BTreeSet<usize>>,
    /// The keys the plan names to forget, of every plan file of it.
    pub(crate) forget: BTreeSet<AtomKey>,
}

/// One run of a planned tree, and where it stands.
pub(crate) struct Run {
    /// The tree of atoms, by arena index.
    tree: PlanFlatTree<Atom>,
    /// For each atom, the branches whose handlers a change to it fires:
    /// one for each of its items that has handlers.
    handler_branches_of: HashMap<usize, BTreeSet<usize>>,
    /// For each plan-item branch with handlers, the last resource epoch an
    /// atom that fires them is in, which is the epoch its handlers fire in. A
    /// `BTreeMap` so that handlers fire in the same order on every run.
    latest_epoch_by_branch: BTreeMap<usize, usize>,
    /// The atoms of each resource epoch not yet begun, those the run
    /// covers alone. An epoch's atoms are taken as it begins.
    epochs: Vec<Vec<(usize, Resource)>>,
    /// The part of the plan the run covers, and `None` for the whole
    /// plan.
    cover: Option<Selected>,
    /// The side the run was told, with the atoms it leaves for it, and
    /// `None` for a run told none, which applies both.
    sided: Option<Sided>,
    /// For each atom, the atoms it requires directly. An atom with no
    /// entry requires none.
    requires: HashMap<usize, BTreeSet<usize>>,
    /// The keys the plan names to forget. A candidate among them is
    /// dropped from the set and nothing is done to its thing.
    forget: BTreeSet<AtomKey>,
    /// A preview's atoms, of the epochs diffed so far, that an apply would
    /// not find as they were probed: each would change, is unknown, or
    /// requires an atom that is here. An atom whose probe failed is here
    /// too: nothing says how an apply would find it. An apply keeps none.
    unsettled: BTreeSet<usize>,
    /// Those of `unsettled` whose own answer is why: each would change,
    /// is unknown or has a probe that failed. An unknown atom waits on
    /// the ones it requires.
    waited_on: BTreeSet<usize>,
    /// A preview's atoms that no probe answers for because one failed:
    /// each atom whose probe failed, and each that requires an atom that
    /// is here, which is unknown and not probed.
    behind_a_failure: BTreeSet<usize>,
    /// The atoms that changed, under each branch whose handlers they
    /// fire, until that branch's handlers fire. Which atoms, and not only
    /// which branches, so a handler that fails names the atoms that fired
    /// it.
    changed_atoms_by_branch: HashMap<usize, BTreeSet<usize>>,
    /// The branches whose handlers the run has said are owed and has not
    /// said are settled.
    owed: BTreeSet<usize>,
    /// The branches whose handlers the run carried in and has due, each
    /// with the run that left them owed: those of the plan's items that
    /// have handlers and an atom the run covers, and in a run held to a
    /// change set those of them the change set holds as owed.
    carried_in: BTreeMap<usize, RunName>,
    /// The atoms a handler the run carried in runs for though none of
    /// them changed: no change of theirs was applied, so none is said to
    /// have failed where the handler does.
    fired_unchanged: BTreeSet<usize>,
    /// Whether the run found something to do, in an epoch already diffed:
    /// an atom to change, or a handler it carried in that is due. An apply
    /// that reaches its good end has done it, and to a preview an atom of
    /// a later epoch follows it.
    found_changes: bool,
    /// For a run held to a change set: whether the approved run does
    /// something that can write a file in an epoch already diffed. Its
    /// change set holds a change of such an epoch, or handlers the run
    /// carried in fire in one. A removal sets nothing here: the change
    /// set says which removals can write a file
    /// ([`Approved::difference`]). No other run reads it.
    wrote_in_an_epoch: bool,
    /// The atoms whose change an ask approved in a run held to a change
    /// set: the preview could not probe them. A yes to that ask covers the
    /// handlers they fire, which may be due in a later epoch. On a machine
    /// that is not booted nobody is asked, and such an atom is here from
    /// the epoch that found its change.
    asked: BTreeSet<usize>,
    /// An apply's entries for the atoms of the epoch in hand, from its
    /// diff until its change phase begins and records them. An epoch that
    /// stops the run before that leaves them here, recorded nowhere.
    to_record: Vec<Entry>,
    writes: Writes,
    /// A preview's answer for each atom diffed so far. An apply keeps
    /// none.
    answers: Vec<AtomAnswer>,
    /// A preview's removals: each thing it probed and found there. An
    /// apply keeps none.
    removals: Vec<RemovedChange>,
    /// How many operation epochs the run has sent, which numbers the next.
    operation_epochs_sent: usize,
    /// How many operations of the operation epoch in hand a removal has
    /// asked for, which numbers its next.
    removal_operations_sent: usize,
    /// What an error's text goes through before it is in an event.
    redactor: Redactor,
    /// Whether the machine is booted, as the worker was told.
    machine: Machine,
    /// Whether the run may start `sudo`: [`Run::has_privileged_step`].
    privileged: bool,
    /// Whether the run is a user's own, which starts no `sudo`:
    /// [`Run::of_a_user`].
    of_a_user: bool,
    /// The keys of the removals that are the run's one reason to start
    /// `sudo`, and none where the plan gives it another or no removal
    /// runs under it: [`Run::privileged_by_removals_alone`].
    removed_under_sudo_alone: Vec<AtomKey>,
    /// The keys of the removals of a secret's file:
    /// [`Run::removals_of_secrets`].
    removed_secrets: Vec<AtomKey>,
    /// The keys the machine's other sets hold, as the run was last
    /// handed them: as it began, and again once an apply read the sets
    /// under their lock. A removal never takes a thing one of them
    /// holds.
    others: Others,
    /// The machine's list, where it holds one and the run is held to it
    /// ([`Run::listed`]).
    list: Option<List>,
    /// Whether the run is the first pass of an apply with no change set
    /// on a listed machine ([`Run::first_pass`]).
    first_pass: bool,
    stage: Stage,
}

/// One removal a run is to make: the entry of a thing lusid made that
/// the plan stopped naming, and its undo, the atom that wants the thing
/// gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Removing {
    pub(crate) entry: Entry,
    pub(crate) undo: Resource,
}

/// A removal that found its thing there: its entry, and the operations
/// that remove the thing, in the order they run, an operation epoch at a
/// time.
struct Removes {
    entry: Entry,
    operations: VecDeque<Vec<Operation>>,
}

/// Where a run stands, and so which input it waits on.
enum Stage {
    /// The run has started and has not begun: it waits to be handed its
    /// managed set ([`Run::begin`]), and has asked for no probe.
    Started,

    /// The run waits on the second read of the sets, made under their
    /// lock, with the removals it read off the first.
    Rereading { removing: Vec<Removing> },

    /// The probes of the run's removals are out, in the order the
    /// removals are made in. `states` holds what has come back, each
    /// under its removal's place in `removing`.
    ProbingRemovals {
        removing: Vec<Removing>,
        states: BTreeMap<usize, ResourceState>,
    },

    /// The run waits on an approval of its removals, each with the
    /// operations that make it.
    AskingRemovals { removes: VecDeque<Removes> },

    /// One operation of a removal is out: that of `entry`, whose
    /// operations still to run are `rest`, of the operation epoch in
    /// hand, and `later`. `removes` are the removals after it.
    Removing {
        index: (usize, usize),
        entry: Entry,
        rest: VecDeque<Operation>,
        later: VecDeque<Vec<Operation>>,
        removes: VecDeque<Removes>,
    },

    /// The epoch's probes are out. `states` holds what has come back,
    /// and what a preview knows with no probe: an atom behind a probe
    /// that failed is unknown from the epoch's start.
    Probing {
        resource_epoch: usize,
        atoms: Vec<(usize, Resource)>,
        states: BTreeMap<usize, ProbeEnd>,
    },

    /// The epoch waits on an approval, with the operations of its changes.
    /// `unknown` are the atoms the ask is about in a run held to a change
    /// set, which the preview could not probe, and none in a run that asks
    /// about each epoch whole. `ask` is which ask it is, and `needs` what
    /// the run ends on where nobody answers: those atoms and the handlers
    /// their changes fire, as differences from the change set, and
    /// nothing for an epoch's ask.
    Asking {
        resource_epoch: usize,
        changes: Vec<Attributed<PlanTree<Operation>>>,
        unknown: BTreeSet<usize>,
        ask: EpochAsk,
        needs: Vec<Unapproved>,
    },

    /// One operation of the epoch is out.
    Operating {
        index: (usize, usize),
        runs_for: RunsFor,
        queue: OperationQueue,
    },

    /// The run has ended, and takes no input more.
    Ended,
}

/// The operations of one phase of an epoch that have not been asked for.
struct OperationQueue {
    resource_epoch: usize,
    phase: Phase,
    /// The number of the operation epoch in hand.
    operation_epoch: usize,
    /// The place in that operation epoch of the next operation.
    next: usize,
    /// The rest of the operation epoch in hand.
    rest: VecDeque<Attributed<Operation>>,
    /// The operation epochs after it, each merged.
    later: VecDeque<Vec<Attributed<Operation>>>,
}

impl Run {
    /// A run of `planned`. `cover` is the part of the plan the run covers, and
    /// `None` for the whole plan: an atom it leaves out is dropped from
    /// its epoch, which keeps its number. `sided` is the side the run was
    /// told, and `None` for a run told none: an atom of the other side is
    /// dropped from its epoch too, though the selection covers it.
    /// `writes` says whether it is an apply or a preview. `redactor` is
    /// the run's, which the text of an operation's failure goes through
    /// before it is in an event.
    /// `machine` is whether the machine is booted, as the worker was told.
    /// `owed` are the items of the run's plan file whose handlers the
    /// apply before left owed, which an apply or a preview on a machine
    /// that is booted read as it began, and none on any other machine.
    /// The run matches each to the plan as it starts
    /// ([`Run::match_carried`]), and holds none after.
    /// Returns the run at its start and the effects that open it: what the
    /// run covers, where that is a part of the plan, what it leaves to
    /// the other side, where it was told one, and the items it
    /// carried in and drops. It asks for no probe: the run goes on once it
    /// is handed its managed set ([`Run::begin`]).
    ///
    /// On a machine that is not booted, a run that covers what cannot be
    /// applied there ends as it starts, with no other effect: an apply
    /// and a preview alike, before any probe.
    pub(crate) fn start<F>(
        planned: Planned,
        cover: Option<Selected>,
        sided: Option<Sided>,
        writes: Writes,
        owed: Vec<Carried>,
        redactor: Redactor,
        machine: Machine,
    ) -> (Self, Vec<Effect<F>>) {
        debug_assert!(
            machine == Machine::Live || owed.is_empty(),
            "only a run on a machine that is booted is handed what is owed",
        );
        let Planned {
            tree,
            mut epochs,
            requires,
            forget,
        } = planned;
        let tree: PlanFlatTree<Atom> = tree.into();
        debug_assert!(
            epochs
                .iter()
                .flatten()
                .all(|(atom, _)| matches!(tree.get(*atom), Ok(PlanFlatTreeNode::Leaf { .. }))),
            "an epoch holds each atom with the arena index of its leaf",
        );
        if let Some(cover) = &cover {
            debug_assert!(
                cover.named().iter().chain(cover.pulled_in()).all(|atom| {
                    let mut required = requires.get(atom).into_iter().flatten();
                    required.all(|required| cover.covers(*required))
                }),
                "a selection covers what each atom it covers requires",
            );
            for epoch in &mut epochs {
                epoch.retain(|(atom, _)| cover.covers(*atom));
            }
        }
        // What the side leaves of what the selection covers, for the
        // event that opens the run.
        let mut left = Vec::new();
        if let Some(sided) = &sided {
            for epoch in &mut epochs {
                epoch.retain(|(atom, _)| {
                    let leaves = sided.leaves(*atom);
                    if leaves {
                        left.push(*atom);
                    }
                    !leaves
                });
            }
        }
        let handler_branches_of = build_handler_branches_of(&tree);
        // Over the atoms the run covers alone, so a handler is due in the
        // last epoch of an atom that can fire it in this run.
        let latest_epoch_by_branch = build_latest_epoch_by_branch(&epochs, &handler_branches_of);

        let mut run = Run {
            tree,
            handler_branches_of,
            latest_epoch_by_branch,
            epochs,
            cover,
            sided,
            requires,
            forget,
            unsettled: BTreeSet::new(),
            waited_on: BTreeSet::new(),
            behind_a_failure: BTreeSet::new(),
            changed_atoms_by_branch: HashMap::new(),
            owed: BTreeSet::new(),
            carried_in: BTreeMap::new(),
            fired_unchanged: BTreeSet::new(),
            found_changes: false,
            wrote_in_an_epoch: false,
            asked: BTreeSet::new(),
            to_record: Vec::new(),
            writes,
            answers: Vec::new(),
            removals: Vec::new(),
            operation_epochs_sent: 0,
            removal_operations_sent: 0,
            redactor,
            machine,
            privileged: false,
            of_a_user: false,
            removed_under_sudo_alone: Vec::new(),
            removed_secrets: Vec::new(),
            others: Others::default(),
            list: None,
            first_pass: false,
            stage: Stage::Ended,
        };
        // Read before the first epoch's atoms are taken.
        run.privileged = run.may_start_sudo();
        if machine == Machine::Offline {
            let refused = run.refused_offline();
            if !refused.is_empty() {
                let effects = vec![Effect::End(Ending::RefusedOffline { refused })];
                run.debug_assert_end_is_said(false, &effects);
                return (run, effects);
            }
        }
        let mut effects = Vec::new();
        if let Some(cover) = &run.cover {
            let covered = run.covered(cover);
            effects.push(Effect::Emit(AppUpdate::RunCovers { covered }));
        }
        if let Some(sided) = &run.sided {
            let mut atoms: Vec<AtomKey> = left.into_iter().map(|atom| run.key_of(atom)).collect();
            atoms.sort();
            let side = sided.side();
            effects.push(Effect::Emit(AppUpdate::RunLeaves { side, atoms }));
        }
        run.match_carried(owed, &mut effects);
        run.stage = Stage::Started;
        (run, effects)
    }

    /// Hold a locked machine's run to what is pinned: `not_held` is
    /// every source of apt's the machine holds that its lock does not,
    /// as the driver read and compared them. The driver of a locked
    /// machine's run calls it once, after [`Run::start`] and before
    /// [`Run::held_to`], and never for a run that ended as it started.
    ///
    /// Where the run covers an atom whose fetch is not pinned
    /// ([`Fetch::NotPinned`]), or `not_held` holds a source, the run
    /// ends here, with that as the call's one effect: an apply and a
    /// preview alike, before any probe and any operation. Else it
    /// returns nothing, and the run goes on.
    pub(crate) fn pinned_to<F>(&mut self, not_held: Vec<Source>) -> Vec<Effect<F>> {
        debug_assert!(
            matches!(self.stage, Stage::Started),
            "a run is held to what is pinned once, after its start and before it begins",
        );
        let fetches = self.not_pinned();
        match fetches.is_empty() && not_held.is_empty() {
            true => Vec::new(),
            false => self.end_as_begun(Ending::NotPinned {
                fetches,
                sources: not_held,
            }),
        }
    }

    /// Hold the machine to its lock: `held` is every package the run's
    /// atoms hold to the lock, and `installed` every package the machine has installed,
    /// as the driver read it. The driver of a locked machine's run
    /// calls it once, after [`Run::start`] and before [`Run::begin`],
    /// and never for a run that ended as it started.
    ///
    /// Where a package is installed at a later version than the lock
    /// holds, the run ends here, with that as the call's one effect: an
    /// apply and a preview alike, before any probe and any operation.
    /// Lusid never takes a package back. Else it returns nothing, and
    /// the run goes on: a package behind the lock is its atom's to
    /// change, in its epoch.
    pub(crate) fn held_to<F>(&mut self, held: &[Held], installed: &[Installed]) -> Vec<Effect<F>> {
        debug_assert!(
            matches!(self.stage, Stage::Started),
            "a run is held to its lock once, after its start and before it begins",
        );
        let Compared { ahead, behind: _ } = compared(held, installed);
        match ahead.is_empty() {
            true => Vec::new(),
            false => self.end_as_begun(Ending::AheadOfLock { ahead }),
        }
    }

    /// Make this a user's own run, as the worker was told
    /// ([`Side::User`](crate::Side)): one that starts no `sudo`. The
    /// driver of such a run calls it once, after [`Run::start`] and
    /// before [`Run::begin`], and never for a run that ended as it
    /// started.
    ///
    /// The run leaves each atom that needs root, which is the machine's
    /// side. Where it was asked for what needs root all the same
    /// ([`Run::asked_for_what_needs_root`]), it ends here, with that as
    /// the call's one effect: an apply and a preview alike, before any
    /// probe and before its set is read. Else it returns nothing, and
    /// the run goes on. Its set may still say to remove a thing under
    /// `sudo`, which [`Run::begin`] refuses the same way.
    pub(crate) fn of_a_user<F>(&mut self) -> Vec<Effect<F>> {
        debug_assert!(
            matches!(self.stage, Stage::Started),
            "a run is said to be a user's once, after its start and before it begins",
        );
        debug_assert!(
            self.sided.as_ref().map(Sided::side) == Some(crate::Side::User),
            "a user's own run was started as one told the user's side",
        );
        self.of_a_user = true;
        let needs = self.asked_for_what_needs_root();
        match needs.is_empty() {
            true => Vec::new(),
            false => self.end_as_begun(Ending::NeedsRoot { needs }),
        }
    }

    /// Hold the run to `list`, its machine's list of the kinds of change
    /// it takes. The driver of a run on a listed machine calls it once,
    /// after [`Run::start`] and before [`Run::begin`], and never for a
    /// run that ended as it started or on its lock. `handed` is the
    /// change set an apply was handed, and `None` for every other run.
    ///
    /// The run ends here, with that as the call's one effect and before
    /// any probe, where it covers a `command` atom, whose probe runs the
    /// plan's own words, or where the change set it was handed holds
    /// what the list does not allow ([`List::off`]). Else it returns
    /// nothing, and the run goes on, held to the list from here:
    ///
    /// - A preview ends as [`Ending::OffTheList`] once it sent its
    ///   change set, where that holds what the list does not allow.
    /// - An apply holds its removals to the list as it reads them again,
    ///   and each epoch as found, each ahead of every other stop and of
    ///   any ask there: a prediction that missed, or a predicted write
    ///   of another kind than approved, is refused before its first
    ///   operation.
    ///
    /// An apply with no change set is held whole by a run of its own
    /// first: [`Run::first_pass`].
    pub(crate) fn listed<F>(&mut self, list: List, handed: Option<&ChangeSet>) -> Vec<Effect<F>> {
        debug_assert!(
            matches!(self.stage, Stage::Started),
            "a run is held to its machine's list once, after its start and before it begins",
        );
        let off: Vec<OffTheList> = match handed {
            Some(change_set) => list.off(change_set),
            None => {
                let covered = self.epochs.iter().flatten();
                let keys: BTreeSet<AtomKey> = covered.map(|(atom, _)| self.key_of(*atom)).collect();
                let commands = keys.into_iter().filter(is_a_command);
                commands.map(|key| OffTheList::Command { key }).collect()
            }
        };
        if !off.is_empty() {
            return self.end_as_begun(Ending::OffTheList {
                check: ListCheck::Whole {},
                off,
            });
        }
        self.list = Some(list);
        Vec::new()
    }

    /// Make this preview the first pass of an apply with no change set
    /// on a listed machine: the run that makes the apply's whole change
    /// set, which is held to the list before the apply's first ask and
    /// its first operation. It ends at its first probe that failed, as
    /// the apply would ([`Ending::ProbeFailed`]), where a preview goes
    /// on. The driver sends none of its events, and starts the apply's
    /// own run only where this one ended well.
    pub(crate) fn first_pass(&mut self) {
        debug_assert!(
            matches!(self.writes, Writes::Off) && matches!(self.stage, Stage::Started),
            "a first pass is a preview, said to be one before it begins",
        );
        self.first_pass = true;
    }

    /// Begin the run: hand it `held`, the entries of its managed set as
    /// the driver read it, or `None` where the machine has no set of the
    /// run's name, and `others`, the keys the machine's other sets hold.
    /// Returns what the run says and asks of the set, then the first
    /// epoch's probes. The driver calls it once, after [`Run::start`]
    /// and before it does any effect that asks for a probe, and never
    /// for a run that ended as it started.
    ///
    /// The run reads the entries against the whole tree ([`candidates`]).
    /// Where a key is forgotten, left, named to forget by the plan, or
    /// dropped as another set's, an apply asks for that first
    /// ([`Effect::Forget`]), so the stream says it
    /// of a set that is written. Then the run says what the set holds
    /// that the plan stopped naming ([`AppUpdate::SetHoldsUnnamed`]):
    /// where there is such a key, and where there is no set.
    ///
    /// Where the set gives removals, an apply makes them before the
    /// first epoch's probes, and asks first for the sets to be read
    /// again ([`Effect::Reread`]): this call's reading held no lock. A
    /// preview takes no lock and removes nothing, so it asks for their
    /// probes at once ([`Effect::ProbeRemovals`]).
    ///
    /// Two runs end here, each with its ending as the one effect, which
    /// the driver reads out of what this returns, and then never becomes
    /// the set's writer: one in which every key the set records as made
    /// is a candidate ([`Ending::EveryMadeDropped`],
    /// [`Candidates::every_made`]), and after that check one held to a
    /// change set that holds a removal the set does not give
    /// ([`Ending::RemovalsNotAsApproved`]).
    pub(crate) fn begin<F>(&mut self, held: Option<Vec<Entry>>, others: &Others) -> Vec<Effect<F>> {
        debug_assert!(
            matches!(self.stage, Stage::Started),
            "a run begins once, after its start",
        );
        let mut effects = Vec::new();
        let mut removing = Vec::new();
        self.others = others.clone();
        let unnamed = match held {
            None => Unnamed {
                no_set: true,
                ..Unnamed::default()
            },
            Some(held) => {
                let made = held.iter().filter(|entry| entry.first.made()).count();
                let cover = self.cover.as_ref();
                let candidates = candidates(held, &self.tree, cover, others, &self.forget);
                let every_made = candidates.every_made(made);
                let Candidates {
                    forgotten,
                    made,
                    named_to_forget,
                    held_by_others,
                    shared_and_named_to_forget: _,
                } = candidates;
                let mut waiting = Vec::new();
                let mut left = Vec::new();
                let mut to_remove = Vec::new();
                for (entry, undo) in made {
                    match undo {
                        // What cannot be undone on a machine that is not
                        // booted, as a container, waits for a run on one
                        // that is: dropped, the thing would be lusid's no
                        // longer, and never removed.
                        Undo::Remove(undo)
                            if self.machine == Machine::Offline
                                && undo.offline() == Offline::PlanError =>
                        {
                            waiting.push(entry)
                        }
                        Undo::Remove(undo) => to_remove.push(Removing { entry, undo }),
                        Undo::Leave => left.push(entry),
                        Undo::Wait => waiting.push(entry),
                    }
                }
                removing = removal_order(told_what_is_removed_beside(to_remove));
                let key_of = |entry: &Entry| UnnamedKey {
                    key: entry.key.clone(),
                    paths: entry.paths.clone(),
                };
                if let Some(dropped) = every_made {
                    return self.end_as_begun(Ending::EveryMadeDropped { dropped });
                }
                let said =
                    |entries: &[Entry]| -> Vec<UnnamedKey> { entries.iter().map(key_of).collect() };
                let unnamed = Unnamed {
                    no_set: false,
                    forgotten: said(&forgotten),
                    waiting: said(&waiting),
                    left: said(&left),
                    named_to_forget: said(&named_to_forget),
                    held_by_others: held_by_others
                        .iter()
                        .map(|(entry, sets)| HeldByOthers {
                            key: entry.key.clone(),
                            paths: entry.paths.clone(),
                            sets: sets.clone(),
                        })
                        .collect(),
                    removing: removing
                        .iter()
                        .map(|Removing { entry, .. }| key_of(entry))
                        .collect(),
                };
                // One write of the set drops all four kinds. A thing
                // that is left, and one the plan names to forget, is
                // dropped as a forgotten one is: with no probe, no
                // operation and nobody asked.
                let mut entries = forgotten;
                entries.extend(left);
                entries.extend(named_to_forget);
                entries.extend(held_by_others.into_iter().map(|(entry, _)| entry));
                if !entries.is_empty() && !matches!(self.writes, Writes::Off) {
                    effects.push(Effect::Forget { entries });
                }
                unnamed
            }
        };
        // Before anything is forgotten: a removal the change set holds
        // that the set does not give, as where the machine has no set.
        let given = |key: &&AtomKey| removing.iter().any(|removing| removing.entry.key == **key);
        let differences = match &self.writes {
            Writes::Approved { approved } => {
                self.approved_and_not_removed(approved.removals().filter(|key| !given(key)))
            }
            Writes::Asked | Writes::Off => Vec::new(),
        };
        if !differences.is_empty() {
            return self.end_as_begun(Ending::RemovalsNotAsApproved { differences });
        }
        // Before anything is forgotten too: a user's run removes nothing
        // under `sudo`, an apply and a preview alike. No such run
        // records an entry that asks it, so the set was written another
        // way.
        if self.of_a_user {
            let under_sudo = |removing: &&Removing| {
                let under_sudo = removing.undo.under_sudo();
                under_sudo.probe || under_sudo.change
            };
            let needs: Vec<NeedsRoot> = removing
                .iter()
                .filter(under_sudo)
                .map(|removing| NeedsRoot::Removal {
                    key: removing.entry.key.clone(),
                })
                .collect();
            if !needs.is_empty() {
                return self.end_as_begun(Ending::NeedsRoot { needs });
            }
        }
        if unnamed != Unnamed::default() {
            effects.push(Effect::Emit(AppUpdate::SetHoldsUnnamed(unnamed)));
        }
        if !removing.is_empty() {
            self.note_removals_under_sudo(&removing);
            self.removed_secrets = removing
                .iter()
                .filter(|removing| removing.undo.undoes_a_secret().is_some())
                .map(|removing| removing.entry.key.clone())
                .collect();
            if matches!(self.writes, Writes::Off) {
                self.probe_removals(removing, &mut effects);
                return effects;
            }
            let entries = removing.iter().map(|removing| removing.entry.clone());
            effects.push(Effect::Reread {
                entries: entries.collect(),
            });
            self.stage = Stage::Rereading { removing };
            return effects;
        }
        // As a step does: the epoch sets the stage the run goes on in,
        // and a run of no epoch has ended.
        self.stage = Stage::Ended;
        self.begin_epoch(0, &mut effects);
        self.debug_assert_end_is_said(false, &effects);
        effects
    }

    /// End the run in [`Run::begin`], [`Run::pinned_to`],
    /// [`Run::held_to`], [`Run::listed`] or [`Run::of_a_user`], with
    /// `ending` as that call's one effect.
    fn end_as_begun<F>(&mut self, ending: Ending<F>) -> Vec<Effect<F>> {
        self.stage = Stage::Ended;
        let effects = vec![Effect::End(ending)];
        self.debug_assert_end_is_said(false, &effects);
        effects
    }

    /// The removals that are not as the run's change set approved, each
    /// as a difference: those of `not_removed`, keys of things the run
    /// would not remove, that the change set holds. None in a run held
    /// to no change set.
    fn approved_and_not_removed<'key>(
        &self,
        not_removed: impl Iterator<Item = &'key AtomKey>,
    ) -> Vec<Unapproved> {
        let Writes::Approved { approved } = &self.writes else {
            return Vec::new();
        };
        not_removed
            .filter_map(|key| {
                let difference = approved.removal_difference(key, None)?;
                Some(Unapproved {
                    atom: key.clone(),
                    difference,
                })
            })
            .collect()
    }

    /// What keeps the thing of `key` on the machine, and `None` where
    /// nothing the run knows does: an atom of the whole plan that wants
    /// it there, whether or not the run covers that atom, or else
    /// another set of the machine that holds it. A thing an atom of the
    /// plan wants gone is not kept by the plan, and is kept still where
    /// another set holds it.
    fn keeps(&self, key: &AtomKey) -> Option<KeptBy> {
        let named = self.tree.nodes_indexed().find_map(|(_, node)| match node {
            PlanFlatTreeNode::Leaf { node, .. } if node.key == *key => Some(node),
            _ => None,
        });
        match (named, self.others.holding(key)) {
            (Some(atom), _) if !atom.resource.wants_gone() => Some(KeptBy::Plan {
                paths: atom.paths.clone(),
            }),
            (_, []) => None,
            (_, sets) => Some(KeptBy::Sets {
                sets: sets.to_vec(),
            }),
        }
    }

    /// The things `change`, which removes the thing of `removed`, takes
    /// beside it that the run keeps ([`ResourceChange::takes`]): each
    /// that an atom of the whole plan wants there, whether or not the
    /// run covers it, and each that another set of the machine holds.
    /// The thing of `removed` itself is none of them, and neither is
    /// one an atom of the plan wants gone too
    /// ([`Resource::wants_gone`]): the plan keeps no such thing.
    fn takes_kept(&self, removed: &AtomKey, change: &ResourceChange) -> Vec<TakenKept> {
        let mut kept = Vec::new();
        for taken in change.takes() {
            if taken == *removed {
                continue;
            }
            let Some(by) = self.keeps(&taken) else {
                continue;
            };
            kept.push(TakenKept {
                removed: removed.clone(),
                taken,
                by,
            });
        }
        kept
    }

    /// Count the removals the run is to make, or a preview to probe,
    /// among what may start `sudo`: a removal reaches its thing as the
    /// entry says the item did. Where the plan gave the run no other
    /// reason, the keys of those removals are kept, for the refusal of a
    /// `sudo` that grants nothing to name.
    fn note_removals_under_sudo(&mut self, removing: &[Removing]) {
        if self.machine == Machine::Offline {
            return;
        }
        let changes = !matches!(self.writes, Writes::Off);
        let under_sudo = |removing: &&Removing| {
            let under_sudo = removing.undo.under_sudo();
            under_sudo.probe || (changes && under_sudo.change)
        };
        let keys: Vec<AtomKey> = removing
            .iter()
            .filter(under_sudo)
            .map(|removing| removing.entry.key.clone())
            .collect();
        if keys.is_empty() {
            return;
        }
        if !self.privileged {
            self.removed_under_sudo_alone = keys;
        }
        self.privileged = true;
    }

    /// The keys of the removals that are the run's one privileged step,
    /// and none where the plan gives it another, or no removal runs
    /// under `sudo`. Known once the run has begun.
    pub(crate) fn privileged_by_removals_alone(&self) -> &[AtomKey] {
        &self.removed_under_sudo_alone
    }

    /// The keys of the removals the run is to make, or a preview to
    /// probe, of a secret's file: the driver holds each against what
    /// lusid wrote of it, which is in a file only the set's owner reads,
    /// so a worker that is not that user reads it under `sudo`. Known
    /// once the run has begun.
    pub(crate) fn removals_of_secrets(&self) -> &[AtomKey] {
        &self.removed_secrets
    }

    /// The sets were read again under their lock, and `others` is what
    /// the machine's other sets hold now. A removal whose key one of
    /// them has come to hold is theirs: its entry is dropped, the thing
    /// is left, and the run says so. The rest are probed.
    ///
    /// In a run held to a change set, one of theirs that the change set
    /// holds is not as approved, and ends the run with no entry dropped.
    fn reread<F>(
        &mut self,
        removing: Vec<Removing>,
        others: &Others,
        effects: &mut Vec<Effect<F>>,
    ) {
        self.others = others.clone();
        let (theirs, ours): (Vec<Removing>, Vec<Removing>) = removing
            .into_iter()
            .partition(|removing| !others.holding(&removing.entry.key).is_empty());
        let differences =
            self.approved_and_not_removed(theirs.iter().map(|removing| &removing.entry.key));
        if !differences.is_empty() {
            effects.push(Effect::End(Ending::RemovalsNotAsApproved { differences }));
            return;
        }
        if !theirs.is_empty() {
            let entries = theirs.iter().map(|removing| removing.entry.clone());
            effects.push(Effect::Forget {
                entries: entries.collect(),
            });
            effects.extend(theirs.into_iter().map(|Removing { entry, .. }| {
                let sets = others.holding(&entry.key).to_vec();
                Effect::Emit(AppUpdate::Removal(Removal {
                    key: entry.key,
                    paths: entry.paths,
                    came: RemovalCame::HeldByOthers { sets },
                }))
            }));
        }
        if ours.is_empty() {
            return self.begin_epoch(0, effects);
        }
        self.probe_removals(ours, effects);
    }

    /// Ask for the probe of each of `removing`, never empty, in the
    /// order the removals are made in.
    fn probe_removals<F>(&mut self, removing: Vec<Removing>, effects: &mut Vec<Effect<F>>) {
        // Of the things an undo would take with its own, as the packages
        // an install added, none that the run keeps: such a thing is
        // needed, so the removal names it never.
        let removing: Vec<Removing> = removing
            .into_iter()
            .map(|Removing { entry, undo }| {
                let undo = undo.taking_none_of(|key| self.keeps(key).is_some());
                Removing { entry, undo }
            })
            .collect();
        effects.push(Effect::ProbeRemovals {
            probes: removing
                .iter()
                .enumerate()
                .map(|(place, removing)| Probe {
                    atom: place,
                    resource: removing.undo.clone(),
                    goes_on_past_a_failure: false,
                    started: None,
                })
                .collect(),
        });
        self.stage = Stage::ProbingRemovals {
            removing,
            states: BTreeMap::new(),
        };
    }

    /// Every removal's probe is back. One that found nothing there has
    /// nothing to do: its entry is dropped, with nothing asked, and the
    /// run says so. So has one that found its thing there and not as
    /// lusid wrote it ([`Resource::left`]): the thing is left as it is,
    /// and the run says why. A directory is one that holds anything the
    /// run does not take: every removal is probed before any is made, so
    /// what a directory was found to hold is read less the entries that
    /// the removals before it take ([`Resource::counted_out`]). With no
    /// change set the rest are asked about in one ask, which shows each
    /// removal, and none is made before a yes.
    ///
    /// A preview drops nothing and asks nothing: it keeps each removal
    /// that found its thing there, as lusid wrote it, for its change set,
    /// says each thing an apply would leave, and goes on to the first
    /// epoch, whose answers then follow a change.
    ///
    /// A run held to a change set holds each removal against it first,
    /// with what its probe found. Where one is not as approved the run
    /// ends here, with no entry dropped. Where all are, it makes them
    /// with nothing asked: the change set approved them.
    fn diff_removals<F>(
        &mut self,
        removing: Vec<Removing>,
        mut states: BTreeMap<usize, ResourceState>,
        effects: &mut Vec<Effect<F>>,
    ) {
        let total = removing.len();
        let mut nothing_there: Vec<Entry> = Vec::new();
        let mut left: Vec<(Entry, WhyLeft)> = Vec::new();
        let mut in_use: Vec<Entry> = Vec::new();
        let mut removes: VecDeque<Removes> = VecDeque::new();
        let mut labels: Vec<ChangeLabel> = Vec::new();
        let mut unapproved: Vec<Unapproved> = Vec::new();
        // The keys of the removals that are made, in the order they are
        // made in: a directory comes after what the run takes from it.
        let mut taken: Vec<AtomKey> = Vec::new();
        let mut takes_kept: Vec<TakenKept> = Vec::new();
        // What an apply's removals hold that its machine's list does not
        // allow. A preview's are held with its whole change set.
        let mut off: Vec<OffTheList> = Vec::new();
        for (place, Removing { entry, undo }) in removing.into_iter().enumerate() {
            let state = states.remove(&place).expect("every removal was probed");
            let state = undo.counted_out(state, &taken);
            let change = undo.change(&state);
            if let Writes::Approved { approved } = &self.writes
                && let Some(difference) = approved.removal_difference(&entry.key, change.as_ref())
            {
                unapproved.push(Unapproved {
                    atom: entry.key.clone(),
                    difference,
                });
            }
            let Some(change) = change else {
                match undo.left(&state) {
                    Some(why) => left.push((entry, why)),
                    None if undo.waits(&state) => in_use.push(entry),
                    None => nothing_there.push(entry),
                }
                continue;
            };
            taken.push(entry.key.clone());
            takes_kept.extend(self.takes_kept(&entry.key, &change));
            if let Some(list) = &self.list
                && !matches!(self.writes, Writes::Off)
            {
                list.change_off(&entry.key, &change, true, &mut off);
            }
            if matches!(self.writes, Writes::Off) {
                self.removals
                    .push(RemovedChange::new(entry.key, entry.paths, change));
                continue;
            }
            labels.push(ChangeLabel {
                atom: entry.key.clone(),
                kind: change.kind(),
                summary: change.to_string(),
            });
            let operations = match removal_operations(&entry.key, change) {
                Ok(operations) => operations,
                Err(error) => {
                    effects.push(Effect::End(Ending::Unordered(*error)));
                    return;
                }
            };
            removes.push_back(Removes { entry, operations });
        }
        // Ahead of every other stop: the list is a ceiling, whatever an
        // approval holds.
        if !off.is_empty() {
            effects.push(Effect::End(Ending::OffTheList {
                check: ListCheck::Removals {},
                off,
            }));
            return;
        }
        if !unapproved.is_empty() {
            effects.push(Effect::End(Ending::RemovalsNotAsApproved {
                differences: unapproved,
            }));
            return;
        }
        if !takes_kept.is_empty() {
            effects.push(Effect::End(Ending::TakesKept { taken: takes_kept }));
            return;
        }
        let preview = matches!(self.writes, Writes::Off);
        let mut left_entries: Vec<Entry> = Vec::new();
        let mut said_kept_or_left: Vec<Effect<F>> = Vec::new();
        for (entry, why) in left {
            said_kept_or_left.push(Effect::Emit(AppUpdate::Removal(Removal {
                key: entry.key.clone(),
                paths: entry.paths.clone(),
                came: RemovalCame::Left {
                    why,
                    dropped: !preview,
                },
            })));
            left_entries.push(entry);
        }
        // A thing kept while something comes from it keeps its entry, so
        // a later apply removes it: nothing is forgotten, in an apply too.
        said_kept_or_left.extend(in_use.into_iter().map(|entry| {
            Effect::Emit(AppUpdate::Removal(Removal {
                key: entry.key,
                paths: entry.paths,
                came: RemovalCame::InUse {},
            }))
        }));
        if preview {
            effects.extend(said_kept_or_left);
            // An apply makes these before it probes the plan's first atom.
            self.found_changes = self.found_changes || !self.removals.is_empty();
            return self.begin_epoch(0, effects);
        }
        // One write of the set drops both kinds, and neither is asked
        // about: nothing is done to the machine for either.
        let mut entries = nothing_there.clone();
        entries.extend(left_entries);
        if !entries.is_empty() {
            effects.push(Effect::Forget { entries });
            effects.extend(nothing_there.into_iter().map(|entry| {
                Effect::Emit(AppUpdate::Removal(Removal {
                    key: entry.key,
                    paths: entry.paths,
                    came: RemovalCame::NothingThere {},
                }))
            }));
        }
        effects.extend(said_kept_or_left);
        if removes.is_empty() {
            return self.begin_epoch(0, effects);
        }
        if matches!(self.writes, Writes::Approved { .. }) {
            return self.make_removals(removes, effects);
        }
        // Every removal is named, however many: a deletion cannot be
        // taken back, so the list is not cut as an epoch's changes are.
        effects.push(Effect::AskApproval {
            resource_epoch: 0,
            summary: EpochSummary {
                ask: EpochAsk::Removals,
                atoms_total: total,
                atoms_changed: removes.len(),
                handlers: Vec::new(),
                change_labels: labels,
                truncated_count: 0,
            },
        });
        self.stage = Stage::AskingRemovals { removes };
    }

    /// Make `removes`, never empty, which an approval covers: a yes to
    /// their ask, or the run's change set.
    fn make_removals<F>(&mut self, mut removes: VecDeque<Removes>, effects: &mut Vec<Effect<F>>) {
        let first = removes
            .pop_front()
            .expect("the run makes a removal where it has one to make");
        self.next_removal_operation(
            first.entry,
            VecDeque::new(),
            first.operations,
            removes,
            effects,
        );
    }

    /// Ask for the next operation of the removal of `entry`, whose
    /// operations still to run are `rest` and `later`. Where it has none
    /// left the thing is removed: its entry is dropped, the run says so,
    /// and the next of `removes` begins. After the last removal comes
    /// the first epoch.
    fn next_removal_operation<F>(
        &mut self,
        mut entry: Entry,
        mut rest: VecDeque<Operation>,
        mut later: VecDeque<Vec<Operation>>,
        mut removes: VecDeque<Removes>,
        effects: &mut Vec<Effect<F>>,
    ) {
        loop {
            if let Some(operation) = rest.pop_front() {
                // An undo's probe reads nothing a machine that is not
                // booted cannot answer, so its change makes no operation
                // that is nothing to do there.
                debug_assert!(
                    !self.is_nothing_to_do(&operation),
                    "a removal asked for {operation}, which is nothing to do offline"
                );
                // The operation epoch in hand is the last one sent.
                let index = (self.operation_epochs_sent - 1, self.removal_operations_sent);
                self.removal_operations_sent += 1;
                effects.push(Effect::RunOperation {
                    index,
                    atoms: vec![entry.key.clone()],
                    operation,
                    started: AppUpdate::OperationApplyStart { index },
                });
                self.stage = Stage::Removing {
                    index,
                    entry,
                    rest,
                    later,
                    removes,
                };
                return;
            }
            if let Some(operations) = later.pop_front() {
                effects.push(Effect::Emit(AppUpdate::OperationsApplyEpochAdded {
                    epoch_index: self.operation_epochs_sent,
                    resource_epoch: 0,
                    phase: Phase::Removal,
                    operations: operations.clone(),
                }));
                self.operation_epochs_sent += 1;
                self.removal_operations_sent = 0;
                rest = operations.into();
                continue;
            }
            // The thing is gone, so the run has changed the machine.
            self.found_changes = true;
            effects.push(Effect::Forget {
                entries: vec![entry.clone()],
            });
            effects.push(Effect::Emit(AppUpdate::Removal(Removal {
                key: entry.key,
                paths: entry.paths,
                came: RemovalCame::Removed {},
            })));
            let Some(next) = removes.pop_front() else {
                return self.begin_epoch(0, effects);
            };
            entry = next.entry;
            later = next.operations;
        }
    }

    /// Match what the run was handed as owed to the plan as it is: each
    /// item by its path. An item whose handlers the run can fire is owed
    /// in this run from here, and due in its last epoch. One the plan
    /// gives no handlers to fire is dropped, and an apply's stream says
    /// so. One of which the run covers no atom is carried on as it is.
    ///
    /// A run held to a change set has due those the change set holds as
    /// owed alone: no approval covers any other, which is carried on. A
    /// preview drops nothing, since it carries nothing: the apply after it
    /// is handed the same, and says what it drops.
    fn match_carried<F>(&mut self, carried: Vec<Carried>, effects: &mut Vec<Effect<F>>) {
        let mut dropped = Vec::new();
        for Carried { item, run } in carried {
            match self.carried_to(&item) {
                CarriedTo::Due { branch } => {
                    let approved = match &self.writes {
                        Writes::Asked | Writes::Off => true,
                        Writes::Approved { approved } => approved.holds_as_owed(&item),
                    };
                    if approved {
                        self.owed.insert(branch);
                        self.carried_in.insert(branch, run);
                    }
                }
                CarriedTo::Dropped(why) => dropped.push(Dropped { item, why }),
                CarriedTo::NotCovered => {}
            }
        }
        if !dropped.is_empty() && !matches!(self.writes, Writes::Off) {
            effects.push(Effect::Emit(AppUpdate::HandlersDropped { items: dropped }));
        }
    }

    /// What becomes of the handlers carried in for the item at `item`, as
    /// the plan is now.
    fn carried_to(&self, item: &PlanPath) -> CarriedTo {
        let found = self.tree.nodes_indexed().find(|(_, node)| {
            let (PlanFlatTreeNode::Branch { meta, .. } | PlanFlatTreeNode::Leaf { meta, .. }) =
                node;
            meta.item_path() == Some(item)
        });
        let Some((branch, node)) = found else {
            return CarriedTo::Dropped(DroppedWhy::ItemGone);
        };
        let has_handlers = matches!(
            node,
            PlanFlatTreeNode::Branch { meta, .. } if !meta.handlers.is_empty()
        );
        if !has_handlers {
            return CarriedTo::Dropped(DroppedWhy::NoOnChange);
        }
        if self.latest_epoch_by_branch.contains_key(&branch) {
            return CarriedTo::Due { branch };
        }
        let fired_by_an_atom = self
            .handler_branches_of
            .values()
            .any(|branches| branches.contains(&branch));
        match fired_by_an_atom {
            true => CarriedTo::NotCovered,
            false => CarriedTo::Dropped(DroppedWhy::NoAtom),
        }
    }

    /// Have the handlers the run carried in, and that are due in this
    /// epoch, fire though no atom of their item changed: each runs for the
    /// atoms of its item that the run covers. A branch under which an atom
    /// did change fires for those atoms, as it would with nothing carried
    /// in. Either way the run has found something to do.
    fn fire_carried_in(&mut self, resource_epoch: usize) {
        for &branch in self.carried_in.keys() {
            if self.latest_epoch_by_branch.get(&branch) != Some(&resource_epoch) {
                continue;
            }
            self.found_changes = true;
            self.wrote_in_an_epoch = true;
            if self.changed_atoms_by_branch.contains_key(&branch) {
                continue;
            }
            // Every atom of the branch that the run covers is in an epoch
            // by now diffed, this one the last, so in no epoch still held.
            let covered = |atom: &usize| {
                let selected = self.cover.as_ref().is_none_or(|cover| cover.covers(*atom));
                let left = self.sided.as_ref().is_some_and(|sided| sided.leaves(*atom));
                selected && !left
            };
            let atoms: BTreeSet<usize> = self
                .handler_branches_of
                .iter()
                .filter(|(atom, branches)| branches.contains(&branch) && covered(atom))
                .map(|(atom, _)| *atom)
                .collect();
            debug_assert!(
                !atoms.is_empty(),
                "a branch with a last epoch has an atom the run covers",
            );
            self.fired_unchanged.extend(&atoms);
            self.changed_atoms_by_branch.insert(branch, atoms);
        }
    }

    /// Whether the run has a privileged step: something it covers may
    /// start `sudo`. The driver authenticates such a run to `sudo` before
    /// it does the run's first effect, so before any probe and any ask
    /// about a change. Of any other run it asks nothing of `sudo`, but
    /// for an apply by a worker that is not root, which keeps its managed
    /// set as root: that step is the driver's own, and no part of this.
    ///
    /// It is read from the plan alone, and never from the machine: a
    /// preview has one where an atom it covers is probed under `sudo`, and
    /// an apply where an atom it covers is probed or changed under `sudo`,
    /// or an `on_change` operation that such an atom can fire runs under
    /// it ([`Resource::under_sudo`], [`Operation::under_sudo`]). So an
    /// apply that finds nothing to change has one all the same. A run on
    /// a machine that is not booted has none: nothing there is wrapped in
    /// `sudo`.
    ///
    /// One thing more is read from the run's set, once the run has begun
    /// ([`Run::begin`]): an apply that is to remove a thing under `sudo`
    /// has a privileged step, whatever its plan holds, and so has a
    /// preview that is to probe one under it. So the driver asks this
    /// after that call.
    pub(crate) fn has_privileged_step(&self) -> bool {
        self.privileged
    }

    /// [`Run::has_privileged_step`], worked out from the epochs before
    /// the first has begun.
    fn may_start_sudo(&self) -> bool {
        if self.machine == Machine::Offline {
            return false;
        }
        let changes = !matches!(self.writes, Writes::Off);
        let by_an_atom = self.epochs.iter().flatten().any(|(_, resource)| {
            let under_sudo = resource.under_sudo();
            under_sudo.probe || (changes && under_sudo.change)
        });
        let by_a_handler = changes
            && self.latest_epoch_by_branch.keys().any(|branch| {
                let handlers = &self.handler_branch_at(*branch).handlers;
                handlers.iter().any(Operation::under_sudo)
            });
        by_an_atom || by_a_handler
    }

    /// Hold `redactor` in the place of the run's: the driver's, once it
    /// has come to hold a secret the run was given after its start, as the
    /// password `sudo` asked for.
    pub(crate) fn redact_with(&mut self, redactor: Redactor) {
        self.redactor = redactor;
    }

    /// Take one input, and return the effects it leads to, in order.
    ///
    /// # Panics
    ///
    /// On an input the run did not ask for, while it has not ended. After
    /// the end every input is dropped.
    pub(crate) fn step<F: Display>(&mut self, input: Input<F>) -> Vec<Effect<F>> {
        let mut effects = Vec::new();
        let had_ended = matches!(self.stage, Stage::Ended);
        // The stage is taken, and each arm sets the one the run goes on
        // in. An arm that sets none has ended the run.
        match (std::mem::replace(&mut self.stage, Stage::Ended), input) {
            (Stage::Ended, _) => {}

            (stage, Input::Canceled { by }) => {
                let (resource_epoch, at) = match stage {
                    // Nothing is out yet: the first epoch's probes are
                    // what the run would ask for next.
                    Stage::Started => (0, AbortedAt::Probes),
                    // The removals are ahead of the first epoch, which
                    // the run had not begun.
                    Stage::Rereading { .. }
                    | Stage::ProbingRemovals { .. }
                    | Stage::AskingRemovals { .. }
                    | Stage::Removing { .. } => (0, AbortedAt::Removals),
                    Stage::Probing { resource_epoch, .. } => (resource_epoch, AbortedAt::Probes),
                    Stage::Asking { resource_epoch, .. } => (resource_epoch, AbortedAt::Ask),
                    Stage::Operating { index, queue, .. } => {
                        (queue.resource_epoch, AbortedAt::Operation { index })
                    }
                    Stage::Ended => unreachable!("a run that has ended takes no input"),
                };
                effects.push(Effect::End(Ending::Aborted {
                    resource_epoch,
                    at,
                    by,
                }));
            }

            (Stage::Rereading { removing }, Input::Reread { others }) => {
                self.reread(removing, &others, &mut effects);
            }

            (
                Stage::ProbingRemovals { removing, .. },
                Input::Probed {
                    atom,
                    found: Err(error),
                },
            ) => effects.push(Effect::End(Ending::RemovalProbeFailed {
                key: removing[atom].entry.key.clone(),
                error,
            })),

            (
                Stage::ProbingRemovals {
                    removing,
                    mut states,
                },
                Input::Probed {
                    atom,
                    found: Ok(state),
                },
            ) => {
                let probed_before = states.insert(atom, state).is_some();
                debug_assert!(!probed_before, "removal {atom} was probed twice");
                if states.len() == removing.len() {
                    self.diff_removals(removing, states, &mut effects);
                } else {
                    self.stage = Stage::ProbingRemovals { removing, states };
                }
            }

            (Stage::AskingRemovals { removes }, Input::Approved) => {
                self.make_removals(removes, &mut effects);
            }

            (Stage::AskingRemovals { .. }, Input::Unanswered) => {
                effects.push(Effect::End(Ending::NeedsApproval {
                    resource_epoch: 0,
                    ask: EpochAsk::Removals,
                    differences: Vec::new(),
                }));
            }

            (
                Stage::Removing {
                    index,
                    entry,
                    rest,
                    later,
                    removes,
                },
                Input::OperationDone(Ok(())),
            ) => {
                effects.push(Effect::Emit(AppUpdate::OperationApplyComplete {
                    index,
                    error: None,
                }));
                self.next_removal_operation(entry, rest, later, removes, &mut effects);
            }

            (Stage::Removing { index, entry, .. }, Input::OperationDone(Err(failure))) => {
                let error = message_for_stream(&failure, &self.redactor);
                effects.push(Effect::Emit(AppUpdate::OperationApplyComplete {
                    index,
                    error: Some(error),
                }));
                effects.push(Effect::End(Ending::RemovalFailed {
                    key: entry.key,
                    failure,
                }));
            }

            (
                Stage::Probing { .. },
                Input::Probed {
                    atom,
                    found: Err(error),
                },
            ) if !matches!(self.writes, Writes::Off)
                || (self.first_pass && !self.is_unknown(atom, &error)) =>
            {
                effects.push(Effect::End(Ending::ProbeFailed {
                    atom: self.key_of(atom),
                    error,
                }));
            }

            (
                Stage::Probing {
                    resource_epoch,
                    atoms,
                    mut states,
                },
                Input::Probed { atom, found },
            ) => {
                debug_assert!(
                    atoms.iter().any(|(index, _)| *index == atom),
                    "atom {atom} was probed, and is not of resource epoch {resource_epoch}",
                );
                // A probe that failed is here only in a preview, which
                // goes on past it.
                let found = match found {
                    Ok(state) => ProbeEnd::State(state),
                    Err(error) if self.is_unknown(atom, &error) => ProbeEnd::Unknown,
                    Err(error) => ProbeEnd::Failed(message_for_stream(&error, &self.redactor)),
                };
                let probed_before = states.insert(atom, found).is_some();
                debug_assert!(!probed_before, "atom {atom} was probed twice");
                if states.len() == atoms.len() {
                    self.diff_epoch(resource_epoch, atoms, states, &mut effects);
                } else {
                    self.stage = Stage::Probing {
                        resource_epoch,
                        atoms,
                        states,
                    };
                }
            }

            (
                Stage::Asking {
                    resource_epoch,
                    changes,
                    unknown,
                    ask: _,
                    needs: _,
                },
                Input::Approved,
            ) => {
                self.asked.extend(unknown);
                self.begin_phase(resource_epoch, Phase::Change, changes, &mut effects);
            }

            (
                Stage::Asking {
                    resource_epoch,
                    ask,
                    needs,
                    ..
                },
                Input::Unanswered,
            ) => effects.push(Effect::End(Ending::NeedsApproval {
                resource_epoch,
                ask,
                differences: needs,
            })),

            (
                Stage::Operating {
                    index,
                    runs_for,
                    queue,
                },
                Input::OperationDone(Ok(())),
            ) => {
                effects.push(Effect::Emit(AppUpdate::OperationApplyComplete {
                    index,
                    error: None,
                }));
                // An item is settled once no operation that runs for it
                // is still to run: each that ran has ended well, or the
                // run would have ended.
                let settled: Vec<usize> = runs_for
                    .items
                    .into_iter()
                    .filter(|item| !queue.runs_for_item(*item))
                    .collect();
                if !settled.is_empty() {
                    for item in &settled {
                        self.owed.remove(item);
                    }
                    effects.push(Effect::Emit(AppUpdate::HandlersSettled {
                        items: settled.iter().map(|&item| self.item_at(item)).collect(),
                    }));
                }
                self.next_operation(queue, &mut effects);
            }

            (
                Stage::Operating {
                    index,
                    runs_for: RunsFor { atoms, .. },
                    ..
                },
                Input::OperationDone(Err(failure)),
            ) => {
                let error = message_for_stream(&failure, &self.redactor);
                effects.push(Effect::Emit(AppUpdate::OperationApplyComplete {
                    index,
                    error: Some(error.clone()),
                }));
                // An atom whose change the run made is said to have
                // failed. One that a handler carried in ran for, with no
                // change of its own, is named by the ending alone: its
                // leaf holds no change to have failed.
                let changed = atoms
                    .iter()
                    .filter(|atom| !self.fired_unchanged.contains(atom));
                effects.extend(changed.map(|&atom| {
                    Effect::Emit(AppUpdate::ResourceApplyFailed {
                        atom: self.key_of(atom),
                        error: error.clone(),
                    })
                }));
                // A set of arena indices, so the keys are in the tree's
                // order.
                let atoms: Vec<AtomKey> = atoms.iter().map(|&atom| self.key_of(atom)).collect();
                effects.push(Effect::End(Ending::OperationFailed { atoms, failure }));
            }

            (stage, input) => panic!(
                "a run that is {} was fed {}, which it did not ask for",
                stage.name(),
                input.name(),
            ),
        }
        self.debug_assert_end_is_said(had_ended, &effects);
        effects
    }

    /// A step ends the run exactly when its last effect is
    /// [`Effect::End`]: a run never ends without saying how, and never
    /// goes on past its end. `had_ended` is whether the run had ended
    /// before the step.
    fn debug_assert_end_is_said<F>(&self, had_ended: bool, effects: &[Effect<F>]) {
        debug_assert_eq!(
            matches!(self.stage, Stage::Ended),
            had_ended || matches!(effects.last(), Some(Effect::End(_))),
            "a run ends with `Effect::End`, and only then",
        );
    }

    /// The plan file of each item of the tree, by the item's path.
    fn plan_of_each_item(&self) -> HashMap<&PlanPath, &lusid_plan::PlanId> {
        let nodes = self.tree.nodes_indexed();
        nodes
            .filter_map(|(_, node)| {
                let (PlanFlatTreeNode::Branch { meta, .. } | PlanFlatTreeNode::Leaf { meta, .. }) =
                    node;
                meta.item()
            })
            .collect()
    }

    /// What the run covers whose fetch is not pinned: each atom whose
    /// type says so, under each item that declares it, in the epochs'
    /// order. An atom the run leaves out is not asked.
    fn not_pinned(&self) -> Vec<Unpinned> {
        let plan_of = self.plan_of_each_item();
        let mut unpinned = Vec::new();
        for (index, resource) in self.epochs.iter().flatten() {
            let Fetch::NotPinned(why) = resource.fetch() else {
                continue;
            };
            let atom = self.atom_at(*index);
            for path in &atom.paths {
                let plan_id = *plan_of
                    .get(path)
                    .expect("each path of an atom is that of a plan item in the tree");
                unpinned.push(Unpinned {
                    item: ItemPlace {
                        path: path.clone(),
                        plan_id: plan_id.clone(),
                    },
                    atom: atom.key.clone(),
                    why: why.clone(),
                });
            }
        }
        unpinned
    }

    /// What the run covers that cannot be applied to a machine that is
    /// not booted: each atom whose type says so, under each item that
    /// declares it, in the epochs' order, and after them each `on_change`
    /// operation that says so, of the items an atom the run covers can
    /// fire, in the tree's order. An atom the run leaves out is not
    /// asked, and neither are the handlers of an item whose atoms are all
    /// left out.
    fn refused_offline(&self) -> Vec<RefusedOffline> {
        let plan_of = self.plan_of_each_item();
        let mut refused = Vec::new();
        for (index, resource) in self.epochs.iter().flatten() {
            if resource.offline() != Offline::PlanError {
                continue;
            }
            let atom = self.atom_at(*index);
            for path in &atom.paths {
                let plan_id = *plan_of
                    .get(path)
                    .expect("each path of an atom is that of a plan item in the tree");
                refused.push(RefusedOffline {
                    item: ItemPlace {
                        path: path.clone(),
                        plan_id: plan_id.clone(),
                    },
                    part: RefusedPart::Atom(atom.key.clone()),
                });
            }
        }
        for branch in self.latest_epoch_by_branch.keys() {
            let meta = match self.tree.get(*branch) {
                Ok(PlanFlatTreeNode::Branch { meta, .. }) => meta,
                _ => unreachable!("`latest_epoch_by_branch` holds branches with handlers alone"),
            };
            let (path, plan_id) = meta
                .item()
                .expect("a branch with handlers is a plan item's");
            for handler in &meta.handlers {
                if handler.offline() == Offline::PlanError {
                    refused.push(RefusedOffline {
                        item: ItemPlace {
                            path: path.clone(),
                            plan_id: plan_id.clone(),
                        },
                        part: RefusedPart::OnChange(handler.to_string()),
                    });
                }
            }
        }
        refused
    }

    /// What a user's own run was asked for that needs root, read from
    /// the plan alone: each atom a name of its selection names that is
    /// the machine's side, which the run leaves, and each `on_change`
    /// operation under `sudo` of an item an atom the run covers can
    /// fire. An atom that needs root and that no name names is left with
    /// nothing refused: the machine's side is another run's. A preview
    /// is asked as an apply is: it previews an apply that would be
    /// refused.
    fn asked_for_what_needs_root(&self) -> Vec<NeedsRoot> {
        let named = self.cover.iter().flat_map(|cover| cover.named());
        let left = |atom: &&usize| {
            self.sided
                .as_ref()
                .is_some_and(|sided| sided.leaves(**atom))
        };
        self.needs_root(named.filter(left).copied())
    }

    /// What a run of the machine's side covers that needs root, for the
    /// refusal of one that `sudo` granted nothing: each atom it covers
    /// that is probed or changed under `sudo`, in the epochs' order, and
    /// each `on_change` operation under it. Read before the run begins,
    /// which takes its first epoch's atoms.
    pub(crate) fn covers_what_needs_root(&self) -> Vec<NeedsRoot> {
        let of_the_machine = |(_, resource): &&(usize, Resource)| {
            crate::side::side_of(resource) == crate::Side::Machine
        };
        let atoms = self.epochs.iter().flatten().filter(of_the_machine);
        self.needs_root(atoms.map(|(atom, _)| *atom))
    }

    /// What the run covers that a worker that is root never probes or
    /// changes, read from the plan alone: each such atom
    /// ([`Resource::never_as_root`]), under each item that declares it, in
    /// the epochs' order. An atom a selection or a side leaves out is not
    /// asked. Read before the run begins, which takes its first epoch's
    /// atoms.
    ///
    /// Note(cc): a removal is not asked. A root worker's run whose set
    /// holds a `brew` thing the plan dropped probes its undo, and fails
    /// there by Homebrew's own word. Trigger: a set of a machine whose
    /// runs are root's and that holds a `brew` entry.
    pub(crate) fn covers_what_never_runs_as_root(&self) -> Vec<NeverAsRoot> {
        let plan_of = self.plan_of_each_item();
        let atoms = self.epochs.iter().flatten();
        let mut refused = Vec::new();
        for (index, _) in atoms.filter(|(_, resource)| resource.never_as_root()) {
            let atom = self.atom_at(*index);
            for path in &atom.paths {
                let plan_id = *plan_of
                    .get(path)
                    .expect("each path of an atom is that of a plan item in the tree");
                refused.push(NeverAsRoot {
                    item: ItemPlace {
                        path: path.clone(),
                        plan_id: plan_id.clone(),
                    },
                    key: atom.key.clone(),
                });
            }
        }
        refused
    }

    /// Each of `atoms` under each item that declares it, as a thing that
    /// needs root, and after them each `on_change` operation that runs
    /// under `sudo` ([`Operation::under_sudo`]), of the items an atom the
    /// run covers can fire, in the tree's order.
    fn needs_root(&self, atoms: impl Iterator<Item = usize>) -> Vec<NeedsRoot> {
        let plan_of = self.plan_of_each_item();
        let mut needs = Vec::new();
        for index in atoms {
            let atom = self.atom_at(index);
            for path in &atom.paths {
                let plan_id = *plan_of
                    .get(path)
                    .expect("each path of an atom is that of a plan item in the tree");
                needs.push(NeedsRoot::Item {
                    item: ItemPlace {
                        path: path.clone(),
                        plan_id: plan_id.clone(),
                    },
                    part: RefusedPart::Atom(atom.key.clone()),
                });
            }
        }
        for branch in self.latest_epoch_by_branch.keys() {
            let meta = self.handler_branch_at(*branch);
            let (path, plan_id) = meta
                .item()
                .expect("a branch with handlers is a plan item's");
            for handler in meta.handlers.iter().filter(|handler| handler.under_sudo()) {
                needs.push(NeedsRoot::Item {
                    item: ItemPlace {
                        path: path.clone(),
                        plan_id: plan_id.clone(),
                    },
                    part: RefusedPart::OnChange(handler.to_string()),
                });
            }
        }
        needs
    }

    /// The atom at `atom`, the arena index of its leaf.
    fn atom_at(&self, atom: usize) -> &Atom {
        match self.tree.get(atom) {
            Ok(PlanFlatTreeNode::Leaf { node, .. }) => node,
            _ => unreachable!("the core addresses an atom by the arena index of its leaf"),
        }
    }

    /// The meta of the plan-item branch at `branch`, one with handlers.
    fn handler_branch_at(&self, branch: usize) -> &PlanMeta {
        match self.tree.get(branch) {
            Ok(PlanFlatTreeNode::Branch { meta, .. }) => meta,
            _ => unreachable!("a handler is held under the arena index of its item's branch"),
        }
    }

    /// The path of the plan item whose branch is at `branch`: what an
    /// event names an item by.
    fn item_at(&self, branch: usize) -> PlanPath {
        self.handler_branch_at(branch)
            .item_path()
            .expect("a branch with handlers is a plan item's")
            .clone()
    }

    /// The key of the atom at `atom`, the arena index of its leaf: what an
    /// event names the atom by.
    fn key_of(&self, atom: usize) -> AtomKey {
        self.atom_at(atom).key.clone()
    }

    /// What the run's set holds of the atom at `atom`, which is `resource`
    /// and was probed as `state`: where the plan declares it and what it
    /// requires, as this run read them, and what lusid did first to its
    /// thing and what this apply leaves written of it, each as its type
    /// reads `state`.
    fn entry_of(&self, atom: usize, resource: &Resource, state: &ResourceState) -> Entry {
        let Atom { key, paths, .. } = self.atom_at(atom);
        let required = self.requires.get(&atom).into_iter().flatten();
        Entry {
            key: key.clone(),
            paths: paths.clone(),
            requires: required.map(|&required| self.key_of(required)).collect(),
            // A probe runs under `sudo` by its item's own word, `sudo:
            // true`, or always, as a `pacman-upgrade` atom's does: that
            // atom never reads as made, so no undo reads its entry.
            sudo: resource.under_sudo().probe,
            first: resource.first(state),
            wrote: resource.wrote(state),
            // No probe reads it: the driver records it once the key's
            // download has ended.
            key_file: None,
            added: resource.added(state),
        }
    }

    /// The atoms of `cover`, as the event that opens the run names them:
    /// each by its key, in the order of the keys, so that two runs of one
    /// plan and one selection write the same line.
    fn covered(&self, cover: &Selected) -> Vec<Covered> {
        let named = cover.named().iter().map(|&atom| (atom, false));
        let pulled_in = cover.pulled_in().iter().map(|&atom| (atom, true));
        let mut covered: Vec<Covered> = named
            .chain(pulled_in)
            .map(|(atom, pulled_in)| Covered {
                atom: self.key_of(atom),
                pulled_in,
            })
            .collect();
        covered.sort_by(|a, b| a.atom.cmp(&b.atom));
        covered
    }

    /// `answer`, a preview's answer for the atom at `atom`, marked as
    /// pulled in where the run covers the atom only because a selected
    /// atom requires it.
    fn marked(&self, atom: usize, answer: AtomAnswer) -> AtomAnswer {
        let pulled_in = self
            .cover
            .as_ref()
            .is_some_and(|cover| cover.pulled_in().contains(&atom));
        AtomAnswer {
            pulled_in,
            ..answer
        }
    }

    /// Whether something `atom` requires is still to be applied, as a
    /// preview has found so far: an atom it requires would change or is
    /// unknown, or requires one that is, however far back. Every atom an
    /// atom requires is in an earlier epoch, so each is diffed by the time
    /// this one is probed. In an apply nothing is: what an atom requires
    /// has been applied by the time it is probed.
    fn requires_unsettled(&self, atom: usize) -> bool {
        let mut required = self.requires.get(&atom).into_iter().flatten();
        required.any(|required| self.unsettled.contains(required))
    }

    /// Whether the probe of `atom`, which failed with `error`, leaves the
    /// atom unknown: its type says it cannot be probed yet, and something
    /// it requires is still to be applied. Any other failed probe has
    /// failed.
    fn is_unknown(&self, atom: usize, error: &ResourceStateError) -> bool {
        error.cannot_probe_yet() && self.requires_unsettled(atom)
    }

    /// Whether a preview makes no probe of `atom`: an atom it requires,
    /// directly or through other atoms, has a probe that failed.
    fn requires_a_failure(&self, atom: usize) -> bool {
        let mut required = self.requires.get(&atom).into_iter().flatten();
        required.any(|required| self.behind_a_failure.contains(required))
    }

    /// The keys of the atoms an unknown `atom` waits on, in their order:
    /// the nearest atoms it requires that would change, are unknown or
    /// have a probe that failed. An atom that would not change is passed
    /// through and not named. The walk stops at each atom it names, which
    /// names what it waits on itself, so a chain's answers grow with its
    /// edges and not with its length squared.
    fn waits_on(&self, atom: usize) -> Vec<AtomKey> {
        let mut seen = BTreeSet::new();
        let mut keys = BTreeSet::new();
        let mut next = vec![atom];
        while let Some(at) = next.pop() {
            for &required in self.requires.get(&at).into_iter().flatten() {
                // What an unsettled atom rests on is unsettled, so the
                // walk goes no further back than it has to.
                if self.unsettled.contains(&required) && seen.insert(required) {
                    if self.waited_on.contains(&required) {
                        keys.insert(self.key_of(required));
                    } else {
                        next.push(required);
                    }
                }
            }
        }
        debug_assert!(
            !keys.is_empty(),
            "an unknown atom requires one that would change, is unknown or has a failed probe",
        );
        keys.into_iter().collect()
    }

    /// Begin a resource epoch: ask for a probe of each of its atoms. Past
    /// the last epoch, the run ends, and a preview sends its change set
    /// first. A preview that went on past a failed probe ends as failed,
    /// after its change set.
    ///
    /// A preview asks for no probe of an atom behind a probe that
    /// failed: what the atom requires is not known to be there, so its
    /// own probe would say nothing an apply could rest on. The atom is
    /// unknown.
    fn begin_epoch<F>(&mut self, resource_epoch: usize, effects: &mut Vec<Effect<F>>) {
        let Some(atoms) = self.epochs.get_mut(resource_epoch).map(std::mem::take) else {
            let had_changes = match self.writes {
                Writes::Asked | Writes::Approved { .. } => self.found_changes,
                Writes::Off => {
                    let change_set = self.take_change_set();
                    let failed: Vec<(AtomKey, String)> = change_set
                        .answers()
                        .iter()
                        .filter_map(|answer| match &answer.answer {
                            Answer::Failed { error } => Some((answer.atom.clone(), error.clone())),
                            _ => None,
                        })
                        .collect();
                    // The whole change set, held to the machine's list.
                    let off = match &self.list {
                        Some(list) => list.off(&change_set),
                        None => Vec::new(),
                    };
                    effects.push(Effect::Emit(AppUpdate::ChangeSet(change_set)));
                    // A probe that failed ends the run as it does on any
                    // machine, ahead of what is off the list.
                    if !failed.is_empty() {
                        effects.push(Effect::End(Ending::ProbesFailed { failed }));
                        return;
                    }
                    if !off.is_empty() {
                        effects.push(Effect::End(Ending::OffTheList {
                            check: ListCheck::Whole {},
                            off,
                        }));
                        return;
                    }
                    false
                }
            };
            effects.push(Effect::End(Ending::Succeeded { had_changes }));
            return;
        };
        let previews = matches!(self.writes, Writes::Off);
        let states: BTreeMap<usize, ProbeEnd> = atoms
            .iter()
            .filter(|(atom, _)| self.requires_a_failure(*atom))
            .map(|(atom, _)| (*atom, ProbeEnd::Unknown))
            .collect();
        debug_assert!(
            previews || states.is_empty(),
            "an apply ends at its first failed probe",
        );
        if states.len() == atoms.len() {
            return self.diff_epoch(resource_epoch, atoms, states, effects);
        }
        effects.push(Effect::Probe {
            resource_epoch,
            probes: atoms
                .iter()
                .filter(|(atom, _)| !states.contains_key(atom))
                .map(|(atom, resource)| Probe {
                    atom: *atom,
                    resource: resource.clone(),
                    goes_on_past_a_failure: previews,
                    started: Some(AppUpdate::ResourceStatesNodeStart {
                        atom: self.key_of(*atom),
                    }),
                })
                .collect(),
        });
        self.stage = Stage::Probing {
            resource_epoch,
            atoms,
            states,
        };
    }

    /// Every probe of the epoch is back. Send each atom's state and its
    /// change, in the epoch's order, then ask for the epoch where it has
    /// something to do, and go on to its operations where it has not.
    ///
    /// In an apply the probes are made after every earlier epoch's
    /// operations have run, so a state is what those operations left. A
    /// preview runs none: it keeps each atom's answer and goes on to the
    /// next epoch, so a state is what the machine held before any change.
    ///
    /// A preview's atom with no state is unknown, or its probe failed.
    /// Its answer says which, and it has no event here: no state was
    /// read, and nothing says whether it would change.
    fn diff_epoch<F>(
        &mut self,
        resource_epoch: usize,
        atoms: Vec<(usize, Resource)>,
        mut states: BTreeMap<usize, ProbeEnd>,
        effects: &mut Vec<Effect<F>>,
    ) {
        let atoms_total = atoms.len();
        // Whether an apply would probe this epoch after a change it made:
        // an atom of an earlier epoch changes, or a handler that is owed
        // fires in one.
        let follows_a_change = self.found_changes;
        let mut epoch_changes = false;
        // Whether the run's change set holds a change of this epoch.
        let mut approved_changes = false;
        let mut changes: Vec<Attributed<PlanTree<Operation>>> = Vec::new();
        let mut change_labels: Vec<ChangeLabel> = Vec::new();
        // The atoms of this epoch that are not as a change set approved,
        // and those of them that the preview could not probe.
        let mut unapproved: Vec<Unapproved> = Vec::new();
        let mut unknown: BTreeSet<usize> = BTreeSet::new();
        let mut takes_kept: Vec<TakenKept> = Vec::new();
        // What an apply's epoch holds that its machine's list does not
        // allow, and the atoms of the epoch that change. A preview's
        // epochs are held with its whole change set.
        let mut off: Vec<OffTheList> = Vec::new();
        let mut changed: BTreeSet<usize> = BTreeSet::new();
        for (atom, resource) in atoms {
            let found = states
                .remove(&atom)
                .expect("every atom of the epoch was probed");
            let state = match found {
                ProbeEnd::State(state) => state,
                no_state => {
                    debug_assert!(
                        matches!(self.writes, Writes::Off),
                        "an apply holds no atom that is unknown or whose probe failed",
                    );
                    if matches!(no_state, ProbeEnd::Failed(_)) || self.requires_a_failure(atom) {
                        self.behind_a_failure.insert(atom);
                    }
                    let answer = match no_state {
                        ProbeEnd::Failed(error) => {
                            AtomAnswer::failed(self.atom_at(atom), follows_a_change, error)
                        }
                        ProbeEnd::State(_) => unreachable!("the arm above takes a state"),
                        ProbeEnd::Unknown => {
                            let waits_on = self.waits_on(atom);
                            AtomAnswer::unknown(self.atom_at(atom), follows_a_change, waits_on)
                        }
                    };
                    // What a machine that is not booted leaves of the
                    // atom is read off the atom alone, so it is known
                    // though the atom's state is not. What an upgrade
                    // leaves is read off its state, and is not.
                    let answer = AtomAnswer {
                        left_offline: self.left_offline(&resource),
                        ..answer
                    };
                    self.answers.push(self.marked(atom, answer));
                    self.unsettled.insert(atom);
                    self.waited_on.insert(atom);
                    continue;
                }
            };
            let key = self.key_of(atom);
            let change = resource.change(&state);
            // What the run leaves of the atom: what a machine that is
            // not booted cannot give it, or what its probe found that
            // its change does not move.
            let left = self
                .left_offline(&resource)
                .or_else(|| resource.leaves(&state));
            if !matches!(self.writes, Writes::Off) {
                let entry = self.entry_of(atom, &resource, &state);
                self.to_record.push(entry);
            }
            effects.push(Effect::Emit(AppUpdate::ResourceStatesNodeComplete {
                atom: key.clone(),
                state,
            }));

            match &self.writes {
                Writes::Asked => {}
                Writes::Approved { approved, .. } => {
                    approved_changes |= approved.holds_a_change(&key);
                    let after_a_write = self.wrote_in_an_epoch;
                    if let Some(difference) =
                        approved.difference(&key, change.as_ref(), left.as_ref(), after_a_write)
                    {
                        if let Difference::WasUnknown {} = difference {
                            unknown.insert(atom);
                        }
                        unapproved.push(Unapproved {
                            atom: key.clone(),
                            difference,
                        });
                    }
                }
                Writes::Off => {
                    let answer = AtomAnswer {
                        left_offline: left.clone(),
                        ..AtomAnswer::new(self.atom_at(atom), follows_a_change, change.clone())
                    };
                    self.answers.push(self.marked(atom, answer));
                    if change.is_some() {
                        self.waited_on.insert(atom);
                    }
                    if change.is_some() || self.requires_unsettled(atom) {
                        self.unsettled.insert(atom);
                    }
                }
            }

            if let Some(change) = &change {
                epoch_changes = true;
                takes_kept.extend(self.takes_kept(&key, change));
                changed.insert(atom);
                if let Some(list) = &self.list
                    && !matches!(self.writes, Writes::Off)
                {
                    list.change_off(&key, change, false, &mut off);
                }
                for &branch in self.handler_branches_of.get(&atom).into_iter().flatten() {
                    self.changed_atoms_by_branch
                        .entry(branch)
                        .or_default()
                        .insert(atom);
                }
                change_labels.push(ChangeLabel {
                    atom: key.clone(),
                    kind: change.kind(),
                    summary: change.to_string(),
                });
            }
            // Ahead of the atom's change, so that a reader of the change
            // knows by then that the atom is not as wanted without one.
            if let Some(left) = left {
                effects.push(Effect::Emit(AppUpdate::ResourceLeftOffline {
                    atom: key.clone(),
                    left,
                }));
            }
            effects.push(Effect::Emit(AppUpdate::ResourceChangesNode {
                atom: key.clone(),
                change: change.clone(),
            }));

            if let Some(change) = change {
                // A key names one atom, so it scopes the ids of that
                // atom's operations apart from every other atom's.
                let operations: Vec<PlanTree<Operation>> =
                    map_plan_subitems(SubItemScope::Operations(key.clone()), change, |change| {
                        change.operations()
                    })
                    .collect();
                effects.push(Effect::Emit(AppUpdate::OperationsNode {
                    atom: key,
                    operations: PlanTree::Branch {
                        meta: PlanMeta::default(),
                        children: operations.clone(),
                    },
                }));
                changes.extend(
                    operations
                        .into_iter()
                        .map(|subtree| (RunsFor::change_of(atom), subtree)),
                );
            }
        }

        self.found_changes |= epoch_changes;
        self.wrote_in_an_epoch |= approved_changes;
        // After every change of the epoch is recorded, so that a handler
        // carried in fires for the atoms that changed where any did.
        self.fire_carried_in(resource_epoch);

        // An apply's epoch as found is held to the machine's list, ahead
        // of every other stop of the epoch and of its ask: its changes,
        // the handlers those fire, in whichever epoch each is due, and
        // the handlers due here. No list allows a handler.
        if self.list.is_some() && !matches!(self.writes, Writes::Off) {
            let mut fires = self.fired_by(&changed);
            for (branch, atoms) in self.due_handlers(resource_epoch) {
                let fired = self.fired_handler(branch, atoms);
                if fires.iter().all(|other| other.item != fired.item) {
                    fires.push(fired);
                }
            }
            off.extend(fires.iter().map(handlers_off));
            if !off.is_empty() {
                effects.push(Effect::End(Ending::OffTheList {
                    check: ListCheck::Epoch { resource_epoch },
                    off,
                }));
                return;
            }
        }

        // Before anything of the epoch is asked about or recorded in the
        // set: an item that wants a package gone would take a thing the
        // run keeps. The removals and the epochs before this one are
        // done.
        if !takes_kept.is_empty() {
            effects.push(Effect::End(Ending::TakesKept { taken: takes_kept }));
            return;
        }

        match &self.writes {
            // A preview asks nothing and runs nothing. What this epoch
            // would change, and which handlers it would fire, are in the
            // change set the run ends with.
            Writes::Off => return self.begin_epoch(resource_epoch + 1, effects),

            // The change set approved this epoch before the run, where
            // the epoch is as the change set holds it: each atom's change,
            // and each handler that is due. Then nothing is asked. Where
            // it is not, nothing approves it, and no operation of it is
            // asked for.
            Writes::Approved { approved } => {
                // Whether the epoch stops the run: something in it is not
                // as approved, other than a change the preview could not
                // know and what comes of one.
                let mut stops = unapproved
                    .iter()
                    .any(|found| !matches!(found.difference, Difference::WasUnknown {}));
                let mut unheld: Vec<Unapproved> = Vec::new();
                for (branch, atoms) in self.due_handlers(resource_epoch) {
                    let fired = self.fired_handler(branch, atoms);
                    // An approval covers an atom's firing of the handler
                    // where the change set holds the handler for that atom,
                    // or a yes to an ask covered the atom's change. An atom
                    // of this epoch that the preview could not know has no
                    // approval yet, and the ask about it covers it. Any
                    // other atom that no approval covers stops the run.
                    let uncovered: BTreeSet<usize> = atoms
                        .iter()
                        .copied()
                        .filter(|&atom| {
                            !self.asked.contains(&atom)
                                && !approved.holds_for(&fired, &self.key_of(atom))
                        })
                        .collect();
                    if uncovered.is_empty() {
                        continue;
                    }
                    stops |= uncovered.iter().any(|atom| !unknown.contains(atom));
                    unheld.extend(not_held(self.fired_handler(branch, &uncovered)));
                }
                if stops {
                    unapproved.extend(unheld);
                    effects.push(Effect::End(Ending::NotAsApproved {
                        resource_epoch,
                        differences: unapproved,
                    }));
                    return;
                }
                if unknown.is_empty() {
                    return self.begin_phase(resource_epoch, Phase::Change, changes, effects);
                }

                // What is left is a change the preview could not know,
                // each one `WasUnknown` in `unapproved`, and the handlers
                // those changes fire, whichever epoch each is due in.
                let fires = self.fired_by(&unknown);
                // The ask shows those changes alone: the rest of the
                // epoch is approved already.
                change_labels.retain(|label| {
                    unapproved
                        .iter()
                        .any(|unapproved| unapproved.atom == label.atom)
                });
                let summary = build_epoch_summary(
                    EpochAsk::Unknown,
                    atoms_total,
                    unknown.len(),
                    fires.clone(),
                    change_labels,
                );
                // A run on a machine that is not booted is a rehearsal:
                // it runs to its end and asks nobody. No approval covers
                // these changes, so the stream says that they are applied
                // without one, and they count from here as a yes would
                // have them, for the handlers they fire in a later epoch.
                if self.machine == Machine::Offline {
                    effects.push(Effect::Emit(AppUpdate::UnknownsAppliedOffline {
                        resource_epoch,
                        summary,
                    }));
                    self.asked.extend(unknown);
                    return self.begin_phase(resource_epoch, Phase::Change, changes, effects);
                }
                unapproved.extend(fires.into_iter().flat_map(not_held));
                effects.push(Effect::AskApproval {
                    resource_epoch,
                    summary,
                });
                self.stage = Stage::Asking {
                    resource_epoch,
                    changes,
                    unknown,
                    ask: EpochAsk::Unknown,
                    needs: unapproved,
                };
                return;
            }

            Writes::Asked => {}
        }
        let handlers: Vec<FiredHandler> = self
            .due_handlers(resource_epoch)
            .map(|(branch, atoms)| self.fired_handler(branch, atoms))
            .collect();
        let atoms_changed = change_labels.len();

        // An epoch with no change and no handler due changes nothing on the
        // target, so nobody is asked about it. Neither does one whose
        // handlers hold only what is nothing to do offline.
        let runs_a_handler = handlers.iter().any(|fired| fired.runs().next().is_some());
        if atoms_changed > 0 || runs_a_handler {
            effects.push(Effect::AskApproval {
                resource_epoch,
                summary: build_epoch_summary(
                    EpochAsk::Epoch,
                    atoms_total,
                    atoms_changed,
                    handlers,
                    change_labels,
                ),
            });
            self.stage = Stage::Asking {
                resource_epoch,
                changes,
                unknown: BTreeSet::new(),
                ask: EpochAsk::Epoch,
                needs: Vec::new(),
            };
        } else {
            self.begin_phase(resource_epoch, Phase::Change, changes, effects);
        }
    }

    /// Begin a phase of an epoch with the operations it is to run, each
    /// subtree with what it runs for: one atom for a change, and for a
    /// handler its item and the atoms that fired it.
    ///
    /// By the time an epoch's change phase begins, the run is to make
    /// each change the epoch found, so that phase begins by recording the
    /// epoch's atoms in the run's set and saying which handlers those
    /// changes leave owed.
    ///
    /// The operations are ordered into operation epochs, and merged by
    /// family within each. A merge joins what the merged operations run
    /// for, so an operation that fails names every atom it ran for, and
    /// one that ends well counts for every item it ran for.
    fn begin_phase<F>(
        &mut self,
        resource_epoch: usize,
        phase: Phase,
        subtrees: Vec<Attributed<PlanTree<Operation>>>,
        effects: &mut Vec<Effect<F>>,
    ) {
        if phase == Phase::Change {
            let entries = std::mem::take(&mut self.to_record);
            if !entries.is_empty() {
                effects.push(Effect::Record {
                    resource_epoch,
                    entries,
                });
            }
            self.say_owed(effects);
        }
        if subtrees.is_empty() {
            return self.end_phase(resource_epoch, phase, effects);
        }
        let combined: PlanTree<Attributed<Operation>> = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: subtrees
                .into_iter()
                .map(|(runs_for, subtree)| tag_subtree(&runs_for, subtree))
                .collect(),
        };
        match compute_epochs(combined.map(Some).map_meta(PlanMeta::to_causality)) {
            Err(error) => effects.push(Effect::End(Ending::Unordered(error))),
            Ok(operation_epochs) => {
                let queue = OperationQueue {
                    resource_epoch,
                    phase,
                    operation_epoch: 0,
                    next: 0,
                    rest: VecDeque::new(),
                    later: operation_epochs
                        .into_iter()
                        .map(merge_with_attributions)
                        .collect(),
                };
                self.next_operation(queue, effects);
            }
        }
    }

    /// Say which handlers have come to be owed, as an epoch's change phase
    /// begins: those of each branch under which an atom was found to
    /// change, in this epoch or an earlier one, that the run has not said
    /// before. The run makes every such change: an epoch's changes are
    /// approved before its change phase, or on a machine that is not
    /// booted said as applied with no approval, and a run stops at the
    /// first epoch that is neither.
    ///
    /// A branch whose every handler is nothing to do on a machine that is
    /// not booted is never owed: the run starts none of them.
    fn say_owed<F>(&mut self, effects: &mut Vec<Effect<F>>) {
        // A set of arena indices, so the items are in the tree's order.
        let newly: BTreeSet<usize> = self
            .changed_atoms_by_branch
            .keys()
            .copied()
            .filter(|branch| !self.owed.contains(branch) && self.runs_a_handler(*branch))
            .collect();
        if newly.is_empty() {
            return;
        }
        effects.push(Effect::Emit(AppUpdate::HandlersOwed {
            items: newly.iter().map(|&branch| self.item_at(branch)).collect(),
        }));
        self.owed.extend(newly);
    }

    /// Whether this run starts an operation for the handlers of `branch`:
    /// one of them is other than nothing to do on a machine that is not
    /// booted.
    fn runs_a_handler(&self, branch: usize) -> bool {
        let handlers = &self.handler_branch_at(branch).handlers;
        handlers
            .iter()
            .any(|handler| !self.is_nothing_to_do(handler))
    }

    /// Ask for the next operation of a phase. Where the operation epoch in
    /// hand has none left, send the next operation epoch, and where the
    /// phase has none left, end it.
    ///
    /// An operation epoch's number counts the operation epochs of the
    /// whole run, both phases of every resource epoch, so it rises by one
    /// with each that is sent.
    fn next_operation<F>(&mut self, mut queue: OperationQueue, effects: &mut Vec<Effect<F>>) {
        loop {
            if let Some((runs_for, operation)) = queue.rest.pop_front() {
                debug_assert!(
                    !runs_for.atoms.is_empty(),
                    "an operation runs for no atom, so its failure would name none",
                );
                debug_assert!(
                    !self.is_nothing_to_do(&operation),
                    "{operation} is nothing to do on a machine that is not booted, and is never started there",
                );
                let index = (queue.operation_epoch, queue.next);
                queue.next += 1;
                effects.push(Effect::RunOperation {
                    index,
                    // A set of arena indices, so the keys are in the
                    // tree's order.
                    atoms: runs_for
                        .atoms
                        .iter()
                        .map(|&atom| self.key_of(atom))
                        .collect(),
                    operation,
                    started: AppUpdate::OperationApplyStart { index },
                });
                self.stage = Stage::Operating {
                    index,
                    runs_for,
                    queue,
                };
                return;
            }
            let Some(operations) = queue.later.pop_front() else {
                return self.end_phase(queue.resource_epoch, queue.phase, effects);
            };
            queue.operation_epoch = self.operation_epochs_sent;
            queue.next = 0;
            self.operation_epochs_sent += 1;
            effects.push(Effect::Emit(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: queue.operation_epoch,
                resource_epoch: queue.resource_epoch,
                phase: queue.phase,
                operations: operations
                    .iter()
                    .map(|(_, operation)| operation.clone())
                    .collect(),
            }));
            queue.rest = operations.into();
        }
    }

    /// A phase's operations have all run. After the change phase comes the
    /// epoch's on-change phase, and after that the next epoch. So a
    /// handler fires after the atoms it watches have changed, and before
    /// anything that requires its plan item is probed.
    fn end_phase<F>(&mut self, resource_epoch: usize, phase: Phase, effects: &mut Vec<Effect<F>>) {
        match phase {
            Phase::Change => {
                let (handlers, left) = self.take_due_handlers(resource_epoch);
                if !left.is_empty() {
                    effects.push(Effect::Emit(AppUpdate::OperationsLeftOffline {
                        resource_epoch,
                        operations: left,
                    }));
                }
                self.begin_phase(resource_epoch, Phase::OnChange, handlers, effects);
            }
            Phase::Removal => unreachable!("a removal's operations are no phase of an epoch"),
            Phase::OnChange => {
                debug_assert!(
                    self.owed
                        .iter()
                        .all(|branch| self.latest_epoch_by_branch.get(branch)
                            != Some(&resource_epoch)),
                    "a handler due in resource epoch {resource_epoch} is still owed once the epoch's handlers have all ended well",
                );
                self.begin_epoch(resource_epoch + 1, effects)
            }
        }
    }

    /// The branches whose handlers are due in this epoch, each with the
    /// atoms that fire them: a branch whose last atom is in this epoch,
    /// and under which an atom has changed, in this epoch or an earlier
    /// one, or whose handlers the run carried in
    /// ([`Run::fire_carried_in`]).
    fn due_handlers(
        &self,
        resource_epoch: usize,
    ) -> impl Iterator<Item = (usize, &BTreeSet<usize>)> {
        self.latest_epoch_by_branch
            .iter()
            .filter(move |(_, latest)| **latest == resource_epoch)
            .filter_map(|(branch, _)| Some((*branch, self.changed_atoms_by_branch.get(branch)?)))
    }

    /// The handlers of `branch` as they fire for the changes of `atoms`,
    /// as a change set holds them.
    fn fired_handler(&self, branch: usize, atoms: &BTreeSet<usize>) -> FiredHandler {
        let meta = self.handler_branch_at(branch);
        let left_offline = meta
            .handlers
            .iter()
            .filter(|handler| self.is_nothing_to_do(handler))
            .cloned()
            .collect();
        FiredHandler {
            item: self.item_at(branch),
            // A set of arena indices, so sorted here by key.
            atoms: atoms
                .iter()
                .map(|&atom| self.key_of(atom))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            operations: meta.handlers.clone(),
            left_offline,
            owed: self.carried_in.get(&branch).cloned(),
        }
    }

    /// What the atom `resource` wants that this run leaves since its
    /// machine is not booted: what its type says an atom that applies in
    /// part is left without. On a live machine, nothing. What an atom's
    /// state says the run leaves is [`Resource::leaves`]'s to give.
    fn left_offline(&self, resource: &Resource) -> Option<Left> {
        match (self.machine, resource.offline()) {
            (Machine::Offline, Offline::InPart { left }) => left,
            _ => None,
        }
    }

    /// Whether this run starts no `operation`, since its machine is not
    /// booted and the operation says it is nothing to do there.
    fn is_nothing_to_do(&self, operation: &Operation) -> bool {
        self.machine == Machine::Offline && operation.offline() == Offline::NothingToDo
    }

    /// The handlers that the changes of `atoms` fire, in the tree's order:
    /// those of each item of each atom, as they fire for these atoms
    /// alone, in whichever epoch each is due.
    fn fired_by(&self, atoms: &BTreeSet<usize>) -> Vec<FiredHandler> {
        let mut fires: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for &atom in atoms {
            for &branch in self.handler_branches_of.get(&atom).into_iter().flatten() {
                fires.entry(branch).or_default().insert(atom);
            }
        }
        fires
            .iter()
            .map(|(branch, atoms)| self.fired_handler(*branch, atoms))
            .collect()
    }

    /// The handlers due in this epoch, each with its item and the atoms
    /// that fired it, so that a handler that fails marks those and no
    /// sibling that stood, and one that ends well counts for its item.
    /// A branch's changed atoms are taken as its handlers are, and a
    /// branch has one last epoch, so a handler fires once.
    ///
    /// Beside them, the handlers that are nothing to do on a machine that
    /// is not booted, each once, in the order they fire: the run starts
    /// none of those, and says so.
    fn take_due_handlers(
        &mut self,
        resource_epoch: usize,
    ) -> (Vec<Attributed<PlanTree<Operation>>>, Vec<Operation>) {
        let mut due = Vec::new();
        let mut left: Vec<Operation> = Vec::new();
        for (branch, latest) in &self.latest_epoch_by_branch {
            if *latest != resource_epoch {
                continue;
            }
            let Some(trigger_atoms) = self.changed_atoms_by_branch.remove(branch) else {
                continue;
            };
            debug_assert!(
                !trigger_atoms.is_empty(),
                "a handler is due with no atom that fired it",
            );
            let handlers = match self.tree.get(*branch) {
                Ok(PlanFlatTreeNode::Branch { meta, .. }) => &meta.handlers,
                _ => unreachable!("`latest_epoch_by_branch` holds branches with handlers alone"),
            };
            for handler in handlers {
                if self.is_nothing_to_do(handler) {
                    if !left.iter().any(|held| written_alike(held, handler)) {
                        left.push(handler.clone());
                    }
                    continue;
                }
                due.push((
                    RunsFor {
                        atoms: trigger_atoms.clone(),
                        items: BTreeSet::from([*branch]),
                    },
                    PlanTree::Leaf {
                        meta: PlanMeta::default(),
                        node: handler.clone(),
                    },
                ));
            }
        }
        (due, left)
    }

    /// The change set of a preview whose every epoch is diffed: the answer
    /// kept for each atom, and the handlers of every branch under which an
    /// atom would change or whose handlers are owed, those marked as owed.
    /// An apply fires those handlers in each branch's last epoch, and no
    /// others, where the machine is as it was probed.
    /// The change set of a run that was told a side holds the side.
    /// The change set of a run that covers a part of the plan holds the
    /// names of its selection. It holds the removals the preview found
    /// too, which with a selection are of keys recorded under it
    /// ([`candidates`]).
    fn take_change_set(&mut self) -> ChangeSet {
        let handlers = self
            .changed_atoms_by_branch
            .iter()
            .map(|(branch, atoms)| self.fired_handler(*branch, atoms))
            .collect();
        let selection = match &self.cover {
            Some(cover) => cover.names().to_vec(),
            None => Vec::new(),
        };
        ChangeSet::of_selection(selection, std::mem::take(&mut self.answers), handlers)
            .with_removals(std::mem::take(&mut self.removals))
            .of_side(self.sided.as_ref().map(Sided::side))
    }
}

/// What becomes of the handlers a run carried in for an item.
enum CarriedTo {
    /// The plan gives the item handlers, and the run covers an atom that
    /// fires them: they are due in the item's last epoch, at `branch`.
    Due { branch: usize },

    /// The plan gives the item's path no handlers to fire.
    Dropped(DroppedWhy),

    /// The plan gives the item handlers, and the run covers no atom of
    /// it: carried on.
    NotCovered,
}

impl OperationQueue {
    /// Whether an operation that is still to be asked for runs for the
    /// item whose branch is at `item`.
    fn runs_for_item(&self, item: usize) -> bool {
        let later = self.later.iter().flatten();
        let mut to_run = self.rest.iter().chain(later);
        to_run.any(|(runs_for, _)| runs_for.items.contains(&item))
    }
}

impl Stage {
    /// What the run is doing, for the message of an input it did not ask
    /// for.
    fn name(&self) -> &'static str {
        match self {
            Stage::Started => "started, and not begun",
            Stage::Rereading { .. } => "reading its sets again",
            Stage::ProbingRemovals { .. } => "probing its removals",
            Stage::AskingRemovals { .. } => "asking for an approval of its removals",
            Stage::Removing { .. } => "running an operation of a removal",
            Stage::Probing { .. } => "probing",
            Stage::Asking { .. } => "asking for an approval",
            Stage::Operating { .. } => "running an operation",
            Stage::Ended => "ended",
        }
    }
}

impl<F> Input<F> {
    fn name(&self) -> &'static str {
        match self {
            Input::Probed { .. } => "a probe's answer",
            Input::OperationDone(_) => "an operation's end",
            Input::Approved => "an approval",
            Input::Reread { .. } => "the sets as read again",
            Input::Unanswered => "an ask nobody answered",
            Input::Canceled { .. } => "a cancel",
        }
    }
}

/// The keys a managed set holds that the plan stopped naming, by what
/// becomes of each. Each list is in the set's order.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Candidates {
    /// Those lusid found or changed, which no other set holds. An apply
    /// forgets each: its entry is dropped, and the thing stays as lusid
    /// last left it.
    pub(crate) forgotten: Vec<Entry>,
    /// Those lusid made, which no other set holds, each with its type's
    /// undo ([`Resource::undo`]). An apply removes one whose undo is an
    /// atom, leaves and forgets one whose type says the thing is left,
    /// and one whose type's undo is not built stays in the set and
    /// waits on it.
    pub(crate) made: Vec<(Entry, Undo<Resource>)>,
    /// Those the plan names to forget, which no other set holds,
    /// whatever lusid did first to each. An apply drops each entry, and
    /// nothing is done to the thing.
    pub(crate) named_to_forget: Vec<Entry>,
    /// Those another set of the machine holds, whatever lusid did first
    /// to each, with the names of the sets that hold it. An apply drops
    /// each entry, and the thing is never removed: it is another
    /// description's still.
    pub(crate) held_by_others: Vec<(Entry, Vec<String>)>,
    /// The keys of `held_by_others` that the plan names to forget. Each
    /// is dropped and said as another set's, and the refusal counts it
    /// as it counts one of `named_to_forget`.
    pub(crate) shared_and_named_to_forget: BTreeSet<AtomKey>,
}

/// A thing a removal would take that the run keeps, as the refusal of
/// such a run names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenKept {
    /// The thing the run was to remove: a package lusid installed that
    /// the plan stopped naming, or one an item wants gone.
    pub removed: AtomKey,
    /// The thing its removal would take with it.
    pub taken: AtomKey,
    /// What keeps that thing.
    pub by: KeptBy,
}

/// What keeps a thing that a removal would take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeptBy {
    /// The plan still names it, at these items.
    Plan { paths: Vec<PlanPath> },
    /// These other sets of the machine hold it, and no atom of the
    /// plan wants it there.
    Sets { sets: Vec<String> },
}

/// A key a managed set records as made that the plan stopped naming, as
/// the refusal of a run that dropped every such key names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedMade {
    /// What the thing is on the machine.
    pub key: AtomKey,
    /// Where the plan declared it, as the set recorded it.
    pub paths: Vec<PlanPath>,
    /// The machine's other sets that hold the key, and none where it is
    /// this set's alone.
    pub sets: Vec<String>,
}

impl Candidates {
    /// The candidates lusid made, where they are every key the set
    /// records as made, of which there are `made`, those the plan names
    /// to forget aside: those no other set holds, then those another
    /// holds, each list in the set's order. `None` where the set
    /// records no such key, or keeps one: a made key the plan still
    /// names, or one a run of a part passes over.
    ///
    /// The line is read the stricter way. A candidate counts whatever
    /// its undo would do, and whether another set holds it: a plan that
    /// stopped naming everything lusid made reads as a description
    /// emptied by mistake, whatever would become of each thing.
    ///
    /// A candidate the plan names to forget is the
    /// one that does not count, on either side, whether another set
    /// holds it: the plan said what becomes of it, so it is no key
    /// dropped by mistake, and it is no key the plan keeps. So a plan
    /// that names each made key it dropped to forget is refused
    /// nothing, and one that names some of them is held against the
    /// rest. A key of `forget` that a run of a part passes over is no
    /// candidate, and counts as kept, as any key it passes over does.
    fn every_made(&self, made: usize) -> Option<Vec<DroppedMade>> {
        let named = |entry: &Entry| self.shared_and_named_to_forget.contains(&entry.key);
        let shared = self.held_by_others.iter().map(|(entry, _)| entry);
        let uncounted = self
            .named_to_forget
            .iter()
            .chain(shared.filter(|entry| named(entry)));
        let uncounted = uncounted.filter(|entry| entry.first.made()).count();
        debug_assert!(uncounted <= made, "each candidate is an entry of the set");
        let counted = made - uncounted;
        let dropped = |entry: &Entry, sets: &[String]| DroppedMade {
            key: entry.key.clone(),
            paths: entry.paths.clone(),
            sets: sets.to_vec(),
        };
        let ours = self.made.iter().map(|(entry, _)| dropped(entry, &[]));
        let shared = self.held_by_others.iter();
        let shared = shared.filter(|(entry, _)| entry.first.made() && !named(entry));
        let all: Vec<DroppedMade> = ours
            .chain(shared.map(|(entry, sets)| dropped(entry, sets)))
            .collect();
        (counted > 0 && all.len() == counted).then_some(all)
    }
}

/// Read `held`, the entries of a run's managed set, against `tree`, the
/// whole plan, `cover`, the part of it the run covers, `None` for the
/// whole, `others`, the keys the machine's other sets hold, and
/// `forget`, the keys the plan names to forget. A pure function of the
/// five.
///
/// An entry is a candidate where no atom of the whole tree has its key: a
/// key the plan still names is none, though the run's selection leaves its
/// atom out. A run of a part has as candidates only the entries recorded
/// at a path under its selection ([`Selected::is_over`]), and passes over
/// every other with nothing said: a run of the whole plan, or of the part
/// that held the thing, reads it.
///
/// A candidate that another set holds is that set's, under any reading
/// of what lusid did first, and whether the plan names it to forget: no
/// removal is to read it as its own, and it is said with that set's
/// name. Of the rest, one the plan names to forget is listed as that,
/// whatever lusid did first to it. A key of `forget` that is no
/// candidate does nothing here: one the set does not hold, and in a run
/// of a part one recorded outside the selection, which the run of the
/// whole plan drops. Of the rest, one lusid made
/// ([`First::made`](lusid_resource::First::made)) is listed with its
/// type's undo ([`Resource::undo`]), by which it is to be removed, to be
/// left and dropped, or to wait. Any other is forgotten.
pub(crate) fn candidates(
    held: Vec<Entry>,
    tree: &PlanFlatTree<Atom>,
    cover: Option<&Selected>,
    others: &Others,
    forget: &BTreeSet<AtomKey>,
) -> Candidates {
    let named: HashSet<&AtomKey> = tree
        .nodes_indexed()
        .filter_map(|(_, node)| match node {
            PlanFlatTreeNode::Leaf { node, .. } => Some(&node.key),
            PlanFlatTreeNode::Branch { .. } => None,
        })
        .collect();
    let mut candidates = Candidates::default();
    for entry in held {
        let under_the_selection = cover.is_none_or(|cover| cover.is_over(&entry.paths));
        if named.contains(&entry.key) || !under_the_selection {
            continue;
        }
        let sets = others.holding(&entry.key);
        if !sets.is_empty() {
            if forget.contains(&entry.key) {
                let key = entry.key.clone();
                candidates.shared_and_named_to_forget.insert(key);
            }
            candidates.held_by_others.push((entry, sets.to_vec()));
            continue;
        }
        if forget.contains(&entry.key) {
            candidates.named_to_forget.push(entry);
            continue;
        }
        if !entry.first.made() {
            candidates.forgotten.push(entry);
            continue;
        }
        let made = Made {
            key: &entry.key,
            sudo: entry.sudo,
            first: entry.first,
            wrote: entry.wrote.as_ref(),
            key_file: entry.key_file.as_ref(),
            added: &entry.added,
        };
        let undo = Resource::undo(&made);
        candidates.made.push((entry, undo));
    }
    candidates
}

/// The order removals are made in: `removing`, in the set's order, put
/// so that a thing is removed before what it required. An entry's
/// `requires` are the keys its atom required in the apply that last
/// applied it, and those among the removals are the edges. Place in the
/// set orders only what no edge orders, the later entry first: the set's
/// order is of first writing, which a run of a part and a plan that
/// changes each leave stale.
///
/// A directory is removed after every removal the set records under its
/// path ([`Resource::holds`]), whether or not a `requires` says so: its
/// removal takes it only where it holds nothing, so what the run takes
/// from it goes first.
///
/// A set written by hand may hold a cycle. Its entries are taken by
/// place, the latest first, as if the cycle's edges were not there.
pub(crate) fn removal_order(removing: Vec<Removing>) -> Vec<Removing> {
    // For each removal, the directories among the removals that hold
    // its thing: each is removed after it, as what it required is.
    let held_by: Vec<Vec<AtomKey>> = removing
        .iter()
        .map(|under| {
            let holds = |directory: &&Removing| directory.undo.holds(&under.entry.key).is_some();
            let directories = removing.iter().filter(holds);
            directories
                .map(|directory| directory.entry.key.clone())
                .collect()
        })
        .collect();
    let mut left: Vec<Option<Removing>> = removing.into_iter().map(Some).collect();
    let mut ordered = Vec::with_capacity(left.len());
    while ordered.len() < left.len() {
        let waiting = || {
            let placed = left.iter().enumerate();
            placed.filter_map(|(place, removing)| Some((place, removing.as_ref()?)))
        };
        // What a removal still to make requires is not removed yet.
        let required: HashSet<&AtomKey> = waiting()
            .flat_map(|(place, removing)| removing.entry.requires.iter().chain(&held_by[place]))
            .collect();
        let free = waiting()
            .filter(|(_, removing)| !required.contains(&removing.entry.key))
            .map(|(place, _)| place)
            .next_back();
        let latest = waiting().map(|(place, _)| place).next_back();
        let next = free.or(latest).expect("a removal is left to order");
        ordered.extend(left[next].take());
    }
    ordered
}

/// Tell each undo of a directory how many of `removing` are entries of
/// it ([`Resource::removed_with`]), which bounds what its probe lists: a
/// directory that holds one entry more than the run takes from it will
/// not be empty, however many more it holds.
fn told_what_is_removed_beside(removing: Vec<Removing>) -> Vec<Removing> {
    let keys: Vec<AtomKey> = removing
        .iter()
        .map(|removing| removing.entry.key.clone())
        .collect();
    removing
        .into_iter()
        .map(|Removing { entry, undo }| {
            let is_entry = |key: &&AtomKey| undo.holds(key).is_some_and(|under| under.is_entry);
            let beside = keys.iter().filter(is_entry).count();
            let undo = undo.removed_with(beside);
            Removing { entry, undo }
        })
        .collect()
}

/// The operations of `change`, the change that removes the thing of
/// `key`, in the order they run, an operation epoch at a time.
fn removal_operations(
    key: &AtomKey,
    change: ResourceChange,
) -> Result<VecDeque<Vec<Operation>>, Box<EpochError<PlanNodeId>>> {
    let operations: Vec<PlanTree<Operation>> =
        map_plan_subitems(SubItemScope::Operations(key.clone()), change, |change| {
            change.operations()
        })
        .collect();
    let combined = PlanTree::Branch {
        meta: PlanMeta::default(),
        children: operations,
    };
    let epochs =
        compute_epochs(combined.map(Some).map_meta(PlanMeta::to_causality)).map_err(Box::new)?;
    Ok(epochs.into())
}

/// The differences of a handler, one for each atom of `fired`. A caller
/// gives the atoms whose firing of it no approval covers, and no other:
/// those the change set does not hold it for, and of which no yes to an
/// ask covered the change.
fn not_held(fired: FiredHandler) -> impl Iterator<Item = Unapproved> {
    let FiredHandler { item, atoms, .. } = fired;
    atoms.into_iter().map(move |atom| Unapproved {
        atom,
        difference: Difference::Handlers { item: item.clone() },
    })
}

/// Tag every leaf of a subtree of operations with `runs_for`, and keep
/// each branch's meta, so that what an operation runs for goes with it
/// through `compute_epochs` and the merge.
fn tag_subtree(
    runs_for: &RunsFor,
    subtree: PlanTree<Operation>,
) -> PlanTree<Attributed<Operation>> {
    match subtree {
        Tree::Leaf { meta, node } => Tree::Leaf {
            meta,
            node: (runs_for.clone(), node),
        },
        Tree::Branch { meta, children } => Tree::Branch {
            meta,
            children: children
                .into_iter()
                .map(|c| tag_subtree(runs_for, c))
                .collect(),
        },
    }
}

/// Merge an op-epoch's worth of attributed ops, preserving what each
/// merged op runs for: its atoms and its items.
///
/// `Operation::merge` partitions inputs by family and produces outputs of
/// the same family, and says nothing of which inputs an output stands for.
///
/// A merged op runs for what each op written alike it ran for, so one op
/// that two atoms or two items share runs for both, and an op the merge
/// left as it was runs for its own atoms and items alone. The failure of
/// one op then names the atoms it ran for, and no atom whose own op of the
/// family ended well. An op that no merged op is written alike went into
/// another op of its family, and nothing says which, so every op of that
/// family runs for the atoms and items the folded op ran for.
fn merge_with_attributions(ops: Vec<Attributed<Operation>>) -> Vec<Attributed<Operation>> {
    // Alike as `written_alike` has it, with each op written once: a run of
    // many files merges as many ops, each of which is looked for among the
    // others.
    let written = |op: &Operation| serde_json::to_value(op).ok();
    let alike = |one: &Option<serde_json::Value>, other: &Option<serde_json::Value>| {
        one.is_some() && one == other
    };
    let (runs_for, ops): (Vec<RunsFor>, Vec<Operation>) = ops.into_iter().unzip();
    let before: Vec<(Discriminant<Operation>, Option<serde_json::Value>)> = ops
        .iter()
        .map(|op| (std::mem::discriminant(op), written(op)))
        .collect();

    let merged = Operation::merge(ops);
    let merged_written: Vec<Option<serde_json::Value>> = merged.iter().map(written).collect();

    let mut merged_away: HashMap<Discriminant<Operation>, RunsFor> = HashMap::new();
    for ((family, op), runs_for) in before.iter().zip(&runs_for) {
        if !merged_written.iter().any(|merged| alike(merged, op)) {
            merged_away.entry(*family).or_default().extend(runs_for);
        }
    }
    merged
        .into_iter()
        .zip(merged_written)
        .map(|(op, op_written)| {
            let family = std::mem::discriminant(&op);
            let mut runs_for_op = merged_away.get(&family).cloned().unwrap_or_default();
            for ((_, written), own) in before.iter().zip(&runs_for) {
                if alike(written, &op_written) {
                    runs_for_op.extend(own);
                }
            }
            (runs_for_op, op)
        })
        .collect()
}

/// Walk up `parent_of` from `from`, the node itself first, until we hit a
/// branch whose `meta.handlers` is non-empty. Returns that branch's arena
/// index, or `None` if neither the node nor an ancestor has handlers.
fn nearest_handler_branch<Node>(
    from: usize,
    parent_of: &HashMap<usize, usize>,
    flat: &PlanFlatTree<Node>,
) -> Option<usize>
where
    Node: Clone,
{
    let mut cur = Some(from);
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

/// For each atom, the branches whose handlers a change to it fires: for
/// each plan item that declares the atom, the nearest branch with
/// handlers, from the item's own branch up. An atom of which no item has
/// handlers has no entry.
///
/// An atom that several items declare stands under the first of them
/// alone, so each item is found by its path, and not by where the atom
/// stands.
fn build_handler_branches_of(flat: &PlanFlatTree<Atom>) -> HashMap<usize, BTreeSet<usize>> {
    let parent_of = flat.parent_of();
    let item_index: HashMap<&PlanPath, usize> = flat
        .nodes_indexed()
        .filter_map(|(index, node)| {
            let (PlanFlatTreeNode::Branch { meta, .. } | PlanFlatTreeNode::Leaf { meta, .. }) =
                node;
            meta.item_path().map(|path| (path, index))
        })
        .collect();

    let mut handler_branches_of = HashMap::new();
    for (index, node) in flat.nodes_indexed() {
        let PlanFlatTreeNode::Leaf { node: atom, .. } = node else {
            continue;
        };
        let branches: BTreeSet<usize> = atom
            .paths
            .iter()
            .filter_map(|path| {
                let item = *item_index
                    .get(path)
                    .expect("each path of an atom is that of a plan item in the tree");
                nearest_handler_branch(item, &parent_of, flat)
            })
            .collect();
        if !branches.is_empty() {
            handler_branches_of.insert(index, branches);
        }
    }
    handler_branches_of
}

/// For every handler-bearing plan-item branch that an atom in `epochs`
/// fires, record the max resource-epoch any such atom appears in. Used by
/// the on-change phase to decide when to fire each branch's handlers.
fn build_latest_epoch_by_branch(
    epochs: &[Vec<(usize, Resource)>],
    handler_branches_of: &HashMap<usize, BTreeSet<usize>>,
) -> BTreeMap<usize, usize> {
    let mut latest: BTreeMap<usize, usize> = BTreeMap::new();
    for (epoch_idx, atoms) in epochs.iter().enumerate() {
        for (atom_idx, _) in atoms {
            for &branch_idx in handler_branches_of.get(atom_idx).into_iter().flatten() {
                latest
                    .entry(branch_idx)
                    .and_modify(|e| *e = (*e).max(epoch_idx))
                    .or_insert(epoch_idx);
            }
        }
    }
    latest
}

/// Cap on the number of [`ChangeLabel`]s the producer includes in an
/// [`EpochSummary`]. Beyond this the count survives via
/// `truncated_count`, so the consumer can show "and N more". Sized for a
/// reasonable terminal screen of "what's about to apply".
const MAX_CHANGE_LABELS: usize = 16;

/// Build an [`EpochSummary`] for the confirm prompt, truncating
/// `change_labels` at [`MAX_CHANGE_LABELS`] so a wide-fanout epoch can't
/// produce an unbounded wire payload.
///
/// `handlers` is not cut: a yes approves each, and they are at most the
/// plan's items, as a change set's are.
fn build_epoch_summary(
    ask: EpochAsk,
    atoms_total: usize,
    atoms_changed: usize,
    handlers: Vec<FiredHandler>,
    mut change_labels: Vec<ChangeLabel>,
) -> EpochSummary {
    let truncated_count = change_labels.len().saturating_sub(MAX_CHANGE_LABELS);
    if change_labels.len() > MAX_CHANGE_LABELS {
        change_labels.truncate(MAX_CHANGE_LABELS);
    }
    EpochSummary {
        ask,
        atoms_total,
        atoms_changed,
        handlers,
        change_labels,
        truncated_count,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;

    use lusid_apply_stdio::ChangeKind;
    use lusid_operation::operations::apt::AptOperation;
    use lusid_operation::operations::command::{CommandExecutor, CommandOperation};
    use lusid_operation::operations::file::FilePath;
    use lusid_params::SourceName;
    use lusid_plan::{PlanId, SelectionName, merge_atoms, select};
    use lusid_resource::file::{Content, FileResource, FileState, FileStateError};
    use lusid_resource::{Did, First};

    use super::*;
    use crate::Side;
    use crate::message::redactor_of;
    use crate::side::side_of;

    /// Why an operation failed, as a test's driver says it: a message alone.
    type Failure = &'static str;

    /// An apply with no change set.
    fn asks() -> Writes {
        Writes::Asked
    }

    /// [`Run::start`] and then [`Run::begin`], for a run whose set holds
    /// no entry, which says and asks nothing of its set: the run and the
    /// effects that open it, the first epoch's probes among them. A run
    /// that ended as it started is not begun.
    fn begun<F>(
        planned: Planned,
        cover: Option<Selected>,
        writes: Writes,
        owed: Vec<Carried>,
        redactor: Redactor,
        machine: Machine,
    ) -> (Run, Vec<Effect<F>>) {
        let (mut run, mut effects) =
            Run::start(planned, cover, None, writes, owed, redactor, machine);
        if !matches!(effects.last(), Some(Effect::End(_))) {
            effects.extend(run.begin(Some(Vec::new()), &Others::default()));
        }
        (run, effects)
    }

    /// [`Run::start`], for a run with no secret to redact.
    fn started(
        tree: PlanTree<Atom>,
        epochs: Vec<Vec<(usize, Resource)>>,
        requires: HashMap<usize, BTreeSet<usize>>,
        cover: Option<Selected>,
        writes: Writes,
    ) -> (Run, Vec<Effect<Failure>>) {
        begun(
            Planned {
                tree,
                epochs,
                requires,
                forget: BTreeSet::new(),
            },
            cover,
            writes,
            Vec::new(),
            Redactor::empty(),
            Machine::Live,
        )
    }

    /// An atom that wants the file at `path` to be there. Probed as
    /// absent it changes, by one operation, and probed as present it
    /// stands.
    fn file(path: &str) -> Resource {
        Resource::File(FileResource::Present {
            mode: None,
            owner: Default::default(),
            path: FilePath::new(path),
            sudo: false,
        })
    }

    fn absent() -> ResourceState {
        ResourceState::File(FileState::Absent)
    }

    fn present() -> ResourceState {
        ResourceState::File(FileState::Present)
    }

    fn probed(atom: usize, state: ResourceState) -> Input<Failure> {
        Input::Probed {
            atom,
            found: Ok(state),
        }
    }

    /// A plan item at the path `id`, with `handlers`, whose atoms are a
    /// file at each of `paths`.
    fn item(id: &str, handlers: Vec<Operation>, paths: &[&str]) -> PlanTree<Resource> {
        PlanTree::Branch {
            meta: PlanMeta {
                id: Some(PlanNodeId::PlanItem {
                    path: id.parse().expect("the test's path is one"),
                    plan_id: PlanId::Path(PathBuf::from("test.lusid")),
                }),
                handlers,
                ..PlanMeta::default()
            },
            children: paths.iter().copied().map(resource_leaf).collect(),
        }
    }

    /// The tree a run is given: `tree` with its atoms named, and those of
    /// one key as one atom.
    fn atoms(tree: PlanTree<Resource>) -> PlanTree<Atom> {
        merge_atoms(&tree).expect("the test's atoms agree, and have an order")
    }

    /// What a run is told its atoms require: each pair is an atom, and an
    /// atom it requires directly.
    fn requires(pairs: &[(usize, usize)]) -> HashMap<usize, BTreeSet<usize>> {
        let mut requires: HashMap<usize, BTreeSet<usize>> = HashMap::new();
        for &(atom, required) in pairs {
            requires.entry(atom).or_default().insert(required);
        }
        requires
    }

    /// Three items of one file each. In the arena the root is 0, the items
    /// are 1, 3 and 5, and their atoms are 2 (`/a`), 4 (`/b`) and 6
    /// (`/c`). `/a` and `/b` are in epoch 0 and `/c` in epoch 1, since
    /// `/c` requires `/a`.
    fn two_epochs() -> (Run, Vec<Effect<Failure>>) {
        two_epochs_with(asks())
    }

    /// [`two_epochs`], as an apply or as a preview.
    fn two_epochs_with(writes: Writes) -> (Run, Vec<Effect<Failure>>) {
        two_epochs_redacting(writes, Redactor::empty())
    }

    /// [`two_epochs_with`], as a run whose redactor is `redactor`.
    fn two_epochs_redacting(writes: Writes, redactor: Redactor) -> (Run, Vec<Effect<Failure>>) {
        let tree = plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![], &["/c"]),
        ]);
        let epochs = vec![
            vec![(2, file("/a")), (4, file("/b"))],
            vec![(6, file("/c"))],
        ];
        begun(
            Planned {
                tree: atoms(tree),
                epochs,
                requires: requires(&[(6, 2)]),
                forget: BTreeSet::new(),
            },
            None,
            writes,
            Vec::new(),
            redactor,
            Machine::Live,
        )
    }

    /// One line for each effect: an event by its name on the wire and what
    /// it is about, and each other effect behind an arrow. An effect that
    /// asks for an epoch's probes is one line, which gives each atom's
    /// address and the event its probe starts with. An event names an
    /// atom by its key, as `file:/a`. An effect that records an epoch's
    /// atoms in the set has no line here: [`told_with_records`] gives it
    /// one.
    fn told(effects: &[Effect<Failure>]) -> Vec<String> {
        let unrecorded = |line: &String| !line.starts_with("-> record");
        told_with_records(effects)
            .into_iter()
            .filter(unrecorded)
            .collect()
    }

    /// [`told`], with a line for each effect that records an epoch's
    /// atoms: each atom's key and its first reading, as the set writes it.
    fn told_with_records(effects: &[Effect<Failure>]) -> Vec<String> {
        effects
            .iter()
            .map(|effect| match effect {
                Effect::Emit(event) => sent(event),
                Effect::Record {
                    resource_epoch,
                    entries,
                } => {
                    let entries: Vec<String> = entries
                        .iter()
                        .map(|entry| {
                            let first = serde_json::to_string(&entry.first).expect("a reading");
                            format!("{} {first}", entry.key)
                        })
                        .collect();
                    format!("-> record, of epoch {resource_epoch}: {}", entries.join(", "))
                }
                Effect::Forget { entries } => {
                    let keys: Vec<String> =
                        entries.iter().map(|entry| entry.key.to_string()).collect();
                    format!("-> forget: {}", keys.join(", "))
                }
                Effect::Probe {
                    resource_epoch,
                    probes,
                } => {
                    let probes: Vec<String> = probes
                        .iter()
                        .map(|probe| {
                            let started = probe.started.as_ref().expect("an atom's probe starts");
                            format!("{} ({})", probe.atom, sent(started))
                        })
                        .collect();
                    format!("-> probe, of epoch {resource_epoch}: {}", probes.join(", "))
                }
                Effect::ProbeRemovals { probes } => {
                    let probes: Vec<String> = probes
                        .iter()
                        .map(|probe| {
                            assert!(probe.started.is_none(), "a removal's probe has no event");
                            format!("{} ({})", probe.atom, probe.resource)
                        })
                        .collect();
                    format!("-> probe, of the removals: {}", probes.join(", "))
                }
                Effect::Reread { entries } => {
                    let keys: Vec<String> =
                        entries.iter().map(|entry| entry.key.to_string()).collect();
                    format!("-> read the sets again, holding: {}", keys.join(", "))
                }
                // The removals' ask: each thing it shows, by its key.
                Effect::AskApproval {
                    resource_epoch,
                    summary,
                } if summary.ask == EpochAsk::Removals => {
                    assert_eq!(*resource_epoch, 0, "the removals are ahead of the first epoch");
                    assert!(summary.handlers.is_empty(), "a removal fires no handler");
                    let shown: Vec<String> = summary
                        .change_labels
                        .iter()
                        .map(|label| format!("{} {:?}", label.atom, label.kind))
                        .collect();
                    format!(
                        "EpochReady, of the removals: {} of {} remove: {}\n-> ask, of the removals",
                        summary.atoms_changed,
                        summary.atoms_total,
                        shown.join(", "),
                    )
                }
                // Two lines: the ask as the driver writes it, less its
                // token, and the wait for its answer.
                Effect::AskApproval {
                    resource_epoch,
                    summary,
                } => {
                    // Said only of an ask that shows a handler as owed.
                    let owed = summary.handlers.iter().filter(|h| h.owed.is_some()).count();
                    let owed = match owed {
                        0 => String::new(),
                        owed => format!(", {owed} owed"),
                    };
                    format!(
                        "EpochReady {resource_epoch}: {} of {} atoms change, {} handlers due{owed}\n-> ask, of epoch {resource_epoch}",
                        summary.atoms_changed,
                        summary.atoms_total,
                        summary.handlers.len(),
                    )
                }
                // Two lines: the start event, which is the effect's own
                // and written as the operation starts, and the run.
                Effect::RunOperation {
                    index: (epoch, nth),
                    started,
                    ..
                } => format!("{}\n-> run {epoch}.{nth}", sent(started)),
                Effect::End(Ending::Succeeded { had_changes: true }) => {
                    "-> end: succeeded, with changes".to_string()
                }
                Effect::End(Ending::Succeeded { had_changes: false }) => {
                    "-> end: succeeded, with no change".to_string()
                }
                Effect::End(Ending::Aborted {
                    resource_epoch,
                    at,
                    by,
                }) => format!(
                    "-> end: aborted at epoch {resource_epoch}, {}: {}",
                    at.words(),
                    by.words()
                ),
                Effect::End(Ending::ProbeFailed { atom, .. }) => {
                    format!("-> end: the probe of {atom} failed")
                }
                Effect::End(Ending::ProbesFailed { failed }) => {
                    let failed: Vec<String> = failed
                        .iter()
                        .map(|(atom, error)| format!("{atom}: {error}"))
                        .collect();
                    format!("-> end: a preview's probes failed: {}", failed.join("; "))
                }
                Effect::End(Ending::OperationFailed { atoms, failure }) => {
                    let atoms: Vec<String> = atoms.iter().map(AtomKey::to_string).collect();
                    format!(
                        "-> end: an operation failed for {}: {failure}",
                        atoms.join(", ")
                    )
                }
                Effect::End(Ending::Unordered(error)) => format!("-> end: unordered: {error}"),
                Effect::End(Ending::RefusedOffline { refused }) => {
                    let refused: Vec<String> =
                        refused.iter().map(RefusedOffline::to_string).collect();
                    format!("-> end: refused offline: {}", refused.join("; "))
                }
                Effect::End(Ending::NeedsRoot { needs }) => {
                    let needs: Vec<String> = needs.iter().map(NeedsRoot::to_string).collect();
                    format!("-> end: needs root: {}", needs.join("; "))
                }
                Effect::End(Ending::EveryMadeDropped { dropped }) => {
                    let dropped: Vec<String> = dropped
                        .iter()
                        .map(|dropped| match dropped.sets.is_empty() {
                            true => dropped.key.to_string(),
                            false => format!("{} by {}", dropped.key, dropped.sets.join(" and ")),
                        })
                        .collect();
                    format!("-> end: every made key dropped: {}", dropped.join(", "))
                }
                Effect::End(Ending::AheadOfLock { ahead }) => {
                    let ahead: Vec<String> = ahead.iter().map(Differs::to_string).collect();
                    format!("-> end: ahead of the lock: {}", ahead.join("; "))
                }
                Effect::End(Ending::NotPinned { fetches, sources }) => {
                    let fetches: Vec<String> = fetches.iter().map(Unpinned::to_string).collect();
                    let sources: Vec<String> = sources.iter().map(Source::to_string).collect();
                    format!(
                        "-> end: not pinned: fetches [{}], sources [{}]",
                        fetches.join("; "),
                        sources.join("; ")
                    )
                }
                Effect::End(Ending::RemovalsNotAsApproved { differences }) => {
                    format!(
                        "-> end: removals not as approved: {}",
                        Unapproved::named(differences)
                    )
                }
                Effect::End(Ending::TakesKept { taken }) => {
                    let taken: Vec<String> = taken
                        .iter()
                        .map(|TakenKept { removed, taken, by }| match by {
                            KeptBy::Plan { paths: at } => {
                                format!("{removed} takes {taken}, named at {}", paths(at))
                            }
                            KeptBy::Sets { sets } => {
                                format!("{removed} takes {taken}, held by {}", sets.join(" and "))
                            }
                        })
                        .collect();
                    format!("-> end: a removal takes a kept thing: {}", taken.join("; "))
                }
                Effect::End(Ending::RemovalProbeFailed { key, .. }) => {
                    format!("-> end: the probe of the removal of {key} failed")
                }
                Effect::End(Ending::RemovalFailed { key, failure }) => {
                    format!("-> end: the removal of {key} failed: {failure}")
                }
                Effect::End(Ending::NeedsApproval {
                    ask: EpochAsk::Removals,
                    differences,
                    ..
                }) => {
                    assert!(differences.is_empty());
                    "-> end: needs approval of the removals".to_string()
                }
                Effect::End(Ending::OffTheList { check, off }) => {
                    let check = match check {
                        ListCheck::Whole {} => "the whole change set".to_owned(),
                        ListCheck::Removals {} => "the removals".to_owned(),
                        ListCheck::Epoch { resource_epoch } => format!("epoch {resource_epoch}"),
                    };
                    let off: Vec<String> = off.iter().map(OffTheList::to_string).collect();
                    format!("-> end: off the list, by {check}: {}", off.join("; "))
                }
                Effect::End(Ending::NotAsApproved {
                    resource_epoch,
                    differences,
                }) => format!(
                    "-> end: not as approved at epoch {resource_epoch}: {}",
                    Unapproved::named(differences)
                ),
                Effect::End(Ending::NeedsApproval {
                    resource_epoch,
                    ask: EpochAsk::Unknown,
                    differences,
                }) => format!(
                    "-> end: needs approval at epoch {resource_epoch}: {}",
                    Unapproved::named(differences)
                ),
                Effect::End(Ending::NeedsApproval {
                    resource_epoch,
                    ask: EpochAsk::Epoch,
                    differences,
                }) => format!(
                    "-> end: needs approval of epoch {resource_epoch}, with {} differences",
                    differences.len()
                ),
                Effect::End(Ending::NeedsApproval {
                    ask: EpochAsk::Sudo,
                    ..
                }) => unreachable!("the core asks for no password: the driver does, before it"),
            })
            .flat_map(|told| told.lines().map(str::to_owned).collect::<Vec<_>>())
            .collect()
    }

    /// Feed the run one input, and say what it leads to.
    fn step(run: &mut Run, input: Input<Failure>) -> Vec<String> {
        told(&run.step(input))
    }

    /// Each of `items` by its path.
    fn paths(items: &[PlanPath]) -> String {
        let items: Vec<String> = items.iter().map(PlanPath::to_string).collect();
        items.join(", ")
    }

    fn sent(event: &AppUpdate) -> String {
        match event {
            AppUpdate::RunCovers { covered } => {
                let atoms = covered.iter().map(|entry| {
                    let pulled_in = if entry.pulled_in { " (pulled in)" } else { "" };
                    format!("{}{pulled_in}", entry.atom)
                });
                format!("RunCovers: {}", atoms.collect::<Vec<_>>().join(", "))
            }
            AppUpdate::RunLeaves { side, atoms } => {
                let left: Vec<String> = atoms.iter().map(AtomKey::to_string).collect();
                format!("RunLeaves, of the side {side}: {}", left.join(", "))
            }
            AppUpdate::ResourceStatesNodeStart { atom } => {
                format!("ResourceStatesNodeStart {atom}")
            }
            AppUpdate::ResourceStatesNodeComplete { atom, state } => {
                format!("ResourceStatesNodeComplete {atom}: {state}")
            }
            AppUpdate::ResourceChangesNode { atom, change } => match change {
                Some(_) => format!("ResourceChangesNode {atom}: a change"),
                None => format!("ResourceChangesNode {atom}: no change"),
            },
            AppUpdate::ResourceLeftOffline { atom, left } => {
                format!("ResourceLeftOffline {atom}: {left}")
            }
            AppUpdate::OperationsLeftOffline {
                resource_epoch,
                operations,
            } => {
                let operations: Vec<String> = operations.iter().map(ToString::to_string).collect();
                format!(
                    "OperationsLeftOffline, of epoch {resource_epoch}: {}",
                    operations.join(", ")
                )
            }
            AppUpdate::OperationsNode { atom, .. } => format!("OperationsNode {atom}"),
            AppUpdate::HandlersOwed { items } => format!("HandlersOwed {}", paths(items)),
            AppUpdate::HandlersSettled { items } => format!("HandlersSettled {}", paths(items)),
            AppUpdate::HandlersDropped { items } => {
                let items: Vec<String> = items
                    .iter()
                    .map(|dropped| format!("{} ({:?})", dropped.item, dropped.why))
                    .collect();
                format!("HandlersDropped {}", items.join(", "))
            }
            AppUpdate::UnknownsAppliedOffline {
                resource_epoch,
                summary,
            } => format!(
                "UnknownsAppliedOffline {resource_epoch}: {} of {} atoms change, {} handlers fire",
                summary.atoms_changed,
                summary.atoms_total,
                summary.handlers.len(),
            ),
            AppUpdate::OperationsApplyEpochAdded {
                epoch_index,
                resource_epoch,
                phase,
                operations,
            } => format!(
                "OperationsApplyEpochAdded {epoch_index}: epoch {resource_epoch}, {phase:?}, {} operations",
                operations.len(),
            ),
            AppUpdate::OperationApplyStart {
                index: (epoch, nth),
            } => format!("OperationApplyStart {epoch}.{nth}"),
            AppUpdate::OperationApplyComplete {
                index: (epoch, nth),
                error,
            } => match error {
                None => format!("OperationApplyComplete {epoch}.{nth}"),
                Some(error) => format!("OperationApplyComplete {epoch}.{nth}: {error}"),
            },
            AppUpdate::ResourceApplyFailed { atom, error } => {
                format!("ResourceApplyFailed {atom}: {error}")
            }
            AppUpdate::ChangeSet(change_set) => {
                let said = change_set.answers().iter().map(|answer| {
                    let found = if answer.is_change() {
                        "changes"
                    } else if answer.is_unknown() {
                        "is unknown"
                    } else if answer.is_failed() {
                        "has a failed probe"
                    } else {
                        "stands"
                    };
                    let follows = if answer.follows_a_change {
                        ", after an earlier change"
                    } else {
                        ""
                    };
                    format!("{} {found}{follows}", answer.atom)
                });
                let fired = change_set.handlers().iter().map(|fired| {
                    let atoms: Vec<String> = fired.atoms.iter().map(AtomKey::to_string).collect();
                    // Said only of handlers the change set holds as owed.
                    let owed = if fired.owed.is_some() {
                        ", as owed"
                    } else {
                        ""
                    };
                    format!(
                        "{} fires {} operations for {}{owed}",
                        fired.item,
                        fired.operations.len(),
                        atoms.join(", ")
                    )
                });
                let removed = change_set.removals().iter();
                let removed = removed.map(|removed| format!("{} is removed", removed.key));
                let said: Vec<String> = said.chain(fired).chain(removed).collect();
                format!("ChangeSet: {}", said.join("; "))
            }
            AppUpdate::SetHoldsUnnamed(unnamed) => {
                let listed = |keys: &[UnnamedKey]| {
                    let keys = keys
                        .iter()
                        .map(|unnamed| format!("{} ({})", unnamed.key, paths(&unnamed.paths)));
                    keys.collect::<Vec<_>>().join(", ")
                };
                // Said only where a key is another set's, with each
                // set's name after its key.
                let held_by_others: Vec<String> = unnamed
                    .held_by_others
                    .iter()
                    .map(|held| {
                        let sets = held.sets.join(" and ");
                        format!("{} ({}) by {sets}", held.key, paths(&held.paths))
                    })
                    .collect();
                let held_by_others = match held_by_others.is_empty() {
                    true => String::new(),
                    false => format!(", held by others [{}]", held_by_others.join(", ")),
                };
                // Said only where a thing is left.
                let left = match unnamed.left.is_empty() {
                    true => String::new(),
                    false => format!(", left [{}]", listed(&unnamed.left)),
                };
                // Said only where the plan names a key to forget.
                let named_to_forget = match unnamed.named_to_forget.is_empty() {
                    true => String::new(),
                    false => format!(", named to forget [{}]", listed(&unnamed.named_to_forget)),
                };
                // Said only where the run is to remove a thing.
                let removing = match unnamed.removing.is_empty() {
                    true => String::new(),
                    false => format!(", removing [{}]", listed(&unnamed.removing)),
                };
                match unnamed.no_set {
                    true => "SetHoldsUnnamed: no set".to_string(),
                    false => format!(
                        "SetHoldsUnnamed: forgotten [{}], waiting \
                         [{}]{left}{named_to_forget}{held_by_others}{removing}",
                        listed(&unnamed.forgotten),
                        listed(&unnamed.waiting)
                    ),
                }
            }
            AppUpdate::Removal(removal) => {
                let came = match &removal.came {
                    RemovalCame::Removed {} => "removed".to_string(),
                    RemovalCame::NothingThere {} => "nothing there".to_string(),
                    RemovalCame::HeldByOthers { sets } => format!("held by {}", sets.join(" and ")),
                    RemovalCame::Left { why, dropped } => {
                        format!("left, {why:?}, dropped: {dropped}")
                    }
                    RemovalCame::InUse {} => "in use, kept".to_string(),
                };
                format!(
                    "Removal {} ({}): {came}",
                    removal.key,
                    paths(&removal.paths)
                )
            }
            other => panic!("the core sends no {other:?}"),
        }
    }

    /// An entry of a set: the thing at `key`, declared at `path`, with
    /// what lusid did first to it.
    fn held(key: &str, path: &str, first: First) -> Entry {
        Entry {
            key: key.parse().expect("the test's key is one"),
            paths: vec![path.parse().expect("the test's path is one")],
            requires: Vec::new(),
            sudo: false,
            first,
            wrote: None,
            key_file: None,
            added: Vec::new(),
        }
    }

    /// [`two_epochs_with`], started and not begun: the run waits on its
    /// set. `names` are its selection, and none for the whole plan.
    fn two_epochs_started(writes: Writes, names: &[&str]) -> Run {
        two_epochs_forgetting(writes, names, &[])
    }

    /// [`two_epochs_started`], of a plan that names each of `forget` as
    /// a key to forget.
    fn two_epochs_forgetting(writes: Writes, names: &[&str], forget: &[&str]) -> Run {
        two_epochs_forgetting_on(Machine::Live, writes, names, forget)
    }

    /// [`two_epochs_forgetting`], on `machine`.
    fn two_epochs_forgetting_on(
        machine: Machine,
        writes: Writes,
        names: &[&str],
        forget: &[&str],
    ) -> Run {
        let forget = forget
            .iter()
            .map(|key| key.parse().expect("the test's key is one"))
            .collect();
        let tree = atoms(plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![], &["/c"]),
        ]));
        let epochs = vec![
            vec![(2, file("/a")), (4, file("/b"))],
            vec![(6, file("/c"))],
        ];
        let requires = requires(&[(6, 2)]);
        let names: Vec<SelectionName> = names
            .iter()
            .map(|name| name.parse().expect("the test's name is one"))
            .collect();
        let cover = (!names.is_empty())
            .then(|| select(&tree, &requires, &names).expect("each name names an atom"));
        let (run, opening) = Run::start::<Failure>(
            Planned {
                tree,
                epochs,
                requires,
                forget,
            },
            cover,
            None,
            writes,
            Vec::new(),
            Redactor::empty(),
            machine,
        );
        assert!(
            opening
                .iter()
                .all(|effect| matches!(effect, Effect::Emit(AppUpdate::RunCovers { .. }))),
            "a run asks for no probe before it is handed its set",
        );
        run
    }

    /// A set of one made file the plan still names, a found file it
    /// dropped, and six things it dropped and names to forget: a made
    /// file, which a removal would delete, a made package, which would
    /// wait, a made user, which would be left, a file lusid found, one
    /// it changed, and a made file another set holds too.
    fn kept_and_named_to_forget() -> Vec<Entry> {
        vec![
            held("file:/a", "a", MADE),
            held("file:/other-gone", "web/other-gone", FOUND),
            held("file:/made-gone", "web/made-gone", MADE),
            held("apt:curl", "web/tools", MADE),
            held("user:deploy", "web/deploy", MADE),
            held("file:/found-gone", "web/found-gone", FOUND),
            held("file:/changed-gone", "web/changed-gone", CHANGED),
            held("file:/shared", "web/shared", MADE),
        ]
    }

    /// The keys the plan of [`kept_and_named_to_forget`] names to
    /// forget: the six, and one the set does not hold.
    const TO_FORGET: [&str; 7] = [
        "file:/made-gone",
        "apt:curl",
        "user:deploy",
        "file:/found-gone",
        "file:/changed-gone",
        "file:/shared",
        "file:/never-held",
    ];

    const NAMED_TO_FORGET_SAID: &str = "SetHoldsUnnamed: forgotten [file:/other-gone (web/other-gone)], waiting [], named to \
         forget [file:/made-gone (web/made-gone), apt:curl (web/tools), user:deploy \
         (web/deploy), file:/found-gone (web/found-gone), file:/changed-gone \
         (web/changed-gone)], held by others [file:/shared (web/shared) by infra]";

    /// A key the plan names to forget, which the set holds and no atom
    /// names, is dropped from the set whatever lusid did first to it:
    /// a made file is not removed, a made package does not wait, a made
    /// user is not said as left. One another set holds too is said
    /// with that set's name, as any such key is. The run asks for no probe and no operation of any,
    /// and for no second read of the sets, says each in a list of its
    /// own, apart from the file it forgets because lusid found it, and
    /// an apply asks for each entry to be dropped, whole, by its one
    /// forget. A key named to forget that the set does not hold is said
    /// nowhere. A preview says the same and asks for no entry to be
    /// dropped.
    #[test]
    fn a_key_a_plan_names_to_forget_is_dropped_from_the_set_with_no_probe_and_no_operation_whatever_lusid_did_first_to_it_and_the_run_says_so()
     {
        let set = kept_and_named_to_forget();
        let others = Others::of([other_set("infra", &["file:/shared"])]);
        let mut run = two_epochs_forgetting(asks(), &[], &TO_FORGET);

        let begun: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &others);

        assert_eq!(
            told(&begun),
            [
                "-> forget: file:/other-gone, file:/made-gone, apt:curl, user:deploy, \
                 file:/found-gone, file:/changed-gone, file:/shared",
                NAMED_TO_FORGET_SAID,
                FIRST_PROBES,
            ],
        );
        let Some(Effect::Forget { entries }) = begun.first() else {
            panic!("the first effect forgets");
        };
        assert_eq!(*entries, set[1..]);
        let effects = stepped_to_its_end((run, begun), |atom| probed(atom, present()));
        assert_eq!(operated_for(&effects), Vec::<Vec<String>>::new());
        let forgets = |effect: &Effect<Failure>| matches!(effect, Effect::Forget { .. });
        assert_eq!(effects.iter().filter(|effect| forgets(effect)).count(), 1);
        let said = told(&effects);
        let of_a_key_to_forget = |line: &&String| TO_FORGET.iter().any(|key| line.contains(key));
        assert_eq!(
            said.iter().filter(of_a_key_to_forget).collect::<Vec<_>>(),
            [&said[0], &said[1]],
            "nothing but the forget and the report names a key to forget: no probe, no ask \
             and no removal"
        );
        let reads_again = |effect: &Effect<Failure>| matches!(effect, Effect::Reread { .. });
        assert!(!effects.iter().any(reads_again), "nothing is removed");

        let mut preview = two_epochs_forgetting(Writes::Off, &[], &TO_FORGET);
        let begun: Vec<Effect<Failure>> = preview.begin(Some(set), &others);
        assert_eq!(told(&begun), [NAMED_TO_FORGET_SAID, FIRST_PROBES]);
    }

    /// A run whose plan names none of the keys its set records as made,
    /// and names each of them to forget, is not refused, a preview and
    /// an apply alike: a made file, a made user and a made file another
    /// set holds are each dropped and left. A key named to forget is no
    /// key the plan keeps either: where the plan names two of the three
    /// to forget, the third is every made key it dropped, and the run
    /// is refused by a message that names that one alone.
    #[test]
    fn a_run_whose_plan_names_none_of_the_keys_its_set_records_as_made_and_names_each_of_them_to_forget_is_not_refused()
     {
        let set = [
            held("file:/b", "b", FOUND),
            held("file:/gone", "web/gone", MADE),
            held("user:deploy", "web/deploy", MADE),
            held("file:/shared", "web/shared", MADE),
        ];
        let others = Others::of([other_set("infra", &["file:/shared"])]);
        let begun_forgetting = |forget: &[&str]| {
            let [apply, preview] = [asks(), Writes::Off].map(|writes| {
                let mut run = two_epochs_forgetting(writes, &[], forget);
                let begun: Vec<Effect<Failure>> = run.begin(Some(set.to_vec()), &others);
                told(&begun)
            });
            (apply, preview)
        };

        let said = "SetHoldsUnnamed: forgotten [], waiting [], named to forget [file:/gone \
                    (web/gone), user:deploy (web/deploy)], held by others [file:/shared \
                    (web/shared) by infra]";
        let (apply, preview) = begun_forgetting(&["file:/gone", "user:deploy", "file:/shared"]);
        assert_eq!(
            apply,
            [
                "-> forget: file:/gone, user:deploy, file:/shared",
                said,
                FIRST_PROBES
            ],
        );
        assert_eq!(preview, [said, FIRST_PROBES]);

        let refused = ["-> end: every made key dropped: file:/gone"];
        let (apply, preview) = begun_forgetting(&["user:deploy", "file:/shared"]);
        assert_eq!(apply, refused);
        assert_eq!(preview, refused);
    }

    /// A run of a part reads only the entries under its selection, so a
    /// key the plan names to forget that the set recorded outside the
    /// selection stays in the set, with nothing said: the run of the
    /// whole plan, or of the part that held it, drops it.
    #[test]
    fn a_run_of_a_part_drops_no_key_named_to_forget_that_the_set_recorded_outside_its_selection() {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/a-gone", "a/gone", MADE),
            held("file:/c-gone", "c/gone", MADE),
        ];
        let forget = ["file:/a-gone", "file:/c-gone"];
        let mut part = two_epochs_forgetting(asks(), &["a"], &forget);

        let begun: Vec<Effect<Failure>> = part.begin(Some(set.clone()), &Others::default());

        assert_eq!(
            told(&begun),
            [
                "-> forget: file:/a-gone",
                "SetHoldsUnnamed: forgotten [], waiting [], named to forget [file:/a-gone (a/gone)]",
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a)",
            ],
        );

        let mut whole = two_epochs_forgetting(asks(), &[], &forget);
        let begun: Vec<Effect<Failure>> = whole.begin(Some(set), &Others::default());
        assert_eq!(
            told(&begun)[..2],
            [
                "-> forget: file:/a-gone, file:/c-gone",
                "SetHoldsUnnamed: forgotten [], waiting [], named to forget [file:/a-gone \
                 (a/gone), file:/c-gone (c/gone)]",
            ],
        );
    }

    const MADE: First = First::Thing(Did::Made);
    const CHANGED: First = First::Thing(Did::Changed);
    const FOUND: First = First::Thing(Did::Found);

    /// A key the set holds and no part of the tree names is a candidate:
    /// one lusid found or changed is forgotten, by one effect of an
    /// apply that names its entries whole, ahead of the event and of the
    /// first probe. A key the plan still names is none, though the run's
    /// selection leaves its atom out. Nothing of it asks for an
    /// operation, to the end of a run that finds nothing to change.
    #[test]
    fn a_key_in_the_set_and_in_no_part_of_the_tree_is_a_candidate_and_one_the_plan_names_is_none_though_a_selection_leaves_it_out_and_no_operation_is_asked_for()
     {
        let set = vec![
            held("file:/a", "a", FOUND),
            held("file:/gone", "a/gone", FOUND),
            // The plan names `/c` still, and the selection of `a` leaves
            // its atom out. The set recorded it under `a`, where the
            // plan once declared it, so the selection is over its entry:
            // only the whole tree says that it is no candidate.
            held("file:/c", "a/c", MADE),
            held("file:/rewritten", "a/rewritten", CHANGED),
        ];
        let mut run = two_epochs_started(asks(), &["a"]);

        let begun: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());

        assert_eq!(
            told(&begun),
            [
                "-> forget: file:/gone, file:/rewritten",
                "SetHoldsUnnamed: forgotten [file:/gone (a/gone), file:/rewritten (a/rewritten)], \
                 waiting []",
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a)",
            ],
        );
        let Some(Effect::Forget { entries }) = begun.first() else {
            panic!("the first effect forgets");
        };
        assert_eq!(*entries, [set[1].clone(), set[3].clone()]);
        let effects = stepped_to_its_end((run, begun), |atom| probed(atom, present()));
        assert_eq!(operated_for(&effects), Vec::<Vec<String>>::new());

        // The same set under a run of the whole plan: `/c` is named, and
        // is still no candidate.
        let mut whole = two_epochs_started(asks(), &[]);
        let begun: Vec<Effect<Failure>> = whole.begin(Some(set), &Others::default());
        assert_eq!(
            told(&begun)[..2],
            [
                "-> forget: file:/gone, file:/rewritten",
                "SetHoldsUnnamed: forgotten [file:/gone (a/gone), file:/rewritten (a/rewritten)], \
                 waiting []",
            ],
        );
    }

    /// A dropped thing lusid made, of a type with no undo, waits on its
    /// type's undo: the run says so, asks for no entry to be forgotten
    /// and for no operation, and goes on. A thing of a type lusid does
    /// not know waits, and so does a file's mode, which is never made and
    /// has no undo. A unit lusid found and changed is forgotten.
    #[test]
    fn a_dropped_thing_lusid_made_of_a_type_that_is_no_file_stays_in_the_set_and_is_reported_as_waiting_with_no_operation()
     {
        let stood = First::Unit {
            enabling: Did::Changed,
            starting: Some(Did::Found),
        };
        let set = vec![
            // The plan names one thing lusid made still, so the run is
            // not refused.
            held("file:/a", "a", MADE),
            held("no-such-type:curl", "tools/curl", MADE),
            held("systemd:old.service", "web/old", stood),
            held("file.mode:/made", "web/made", MADE),
        ];
        let mut run = two_epochs_started(asks(), &[]);

        let begun: Vec<Effect<Failure>> = run.begin(Some(set), &Others::default());

        assert_eq!(
            told(&begun),
            [
                "-> forget: systemd:old.service",
                "SetHoldsUnnamed: forgotten [systemd:old.service (web/old)], waiting \
                 [no-such-type:curl (tools/curl), file.mode:/made (web/made)]",
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                 4 (ResourceStatesNodeStart file:/b)",
            ],
        );
        let effects = stepped_to_its_end((run, begun), |atom| probed(atom, present()));
        assert_eq!(operated_for(&effects), Vec::<Vec<String>>::new());
        let forgets = |effect: &Effect<Failure>| matches!(effect, Effect::Forget { .. });
        assert_eq!(effects.iter().filter(|effect| forgets(effect)).count(), 1);
    }

    /// A dropped user, group, git checkout and command that lusid made
    /// are each left: the run asks for no probe and no operation of any,
    /// says each apart from what is forgotten and what waits, and an
    /// apply asks for each entry to be dropped, whole, by its one
    /// forget, so none is left in the set. Nobody is asked, and no
    /// removal is made or said.
    #[test]
    fn a_dropped_user_group_git_checkout_and_command_lusid_made_each_give_no_probe_and_no_operation_a_report_and_no_entry_left_in_the_set_after_an_apply()
     {
        let set = left_and_kept();
        let mut run = two_epochs_started(asks(), &[]);

        let begun: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());

        assert_eq!(
            told(&begun),
            [
                "-> forget: file:/found-gone, user:deploy, group:www, git:/srv/site, \
                 command:web/tool",
                LEFT_SAID,
                FIRST_PROBES,
            ],
        );
        let Some(Effect::Forget { entries }) = begun.first() else {
            panic!("the first effect forgets");
        };
        assert_eq!(*entries, set[1..=5], "each entry is named whole");
        let effects = stepped_to_its_end((run, begun), |atom| probed(atom, present()));
        assert_eq!(operated_for(&effects), Vec::<Vec<String>>::new());
        let said = told(&effects);
        let of_a_thing_left = |line: &&String| {
            ["user:", "group:", "git:", "command:"]
                .iter()
                .any(|key| line.contains(key))
        };
        assert_eq!(
            said.iter().filter(of_a_thing_left).collect::<Vec<_>>(),
            [&said[0], &said[1]],
            "nothing but the forget and the report names a thing that is left: no probe, \
             no ask, no removal",
        );
        let reads_again = |effect: &Effect<Failure>| matches!(effect, Effect::Reread { .. });
        assert!(!effects.iter().any(reads_again), "nothing is removed");
    }

    /// A preview says the same of each thing that is left, and asks for
    /// no entry to be dropped: it writes nothing. Its change set holds
    /// no removal of one.
    #[test]
    fn a_preview_says_each_dropped_user_group_git_checkout_and_command_lusid_made_as_left_and_asks_for_no_entry_to_be_dropped()
     {
        let mut preview = two_epochs_started(Writes::Off, &[]);

        let begun: Vec<Effect<Failure>> = preview.begin(Some(left_and_kept()), &Others::default());

        assert_eq!(told(&begun), [LEFT_SAID, FIRST_PROBES]);
        let effects = stepped_to_its_end((preview, begun), |atom| probed(atom, present()));
        let forgets = |effect: &Effect<Failure>| matches!(effect, Effect::Forget { .. });
        assert!(!effects.iter().any(forgets), "a preview drops nothing");
        let change_set = effects.iter().find_map(|effect| match effect {
            Effect::Emit(AppUpdate::ChangeSet(change_set)) => Some(change_set),
            _ => None,
        });
        let change_set = change_set.expect("a preview ends with its change set");
        assert!(change_set.removals().is_empty(), "no change set holds one");
    }

    /// An apply held to a change set leaves and forgets the same keys,
    /// though its change set holds none of them: no approval covers a
    /// thing that is left, as none covers a forgotten key.
    #[test]
    fn an_apply_held_to_a_change_set_leaves_and_forgets_a_dropped_user_though_its_change_set_holds_no_such_key()
     {
        let mut preview = two_epochs_started(Writes::Off, &[]);
        let begun: Vec<Effect<Failure>> = preview.begin(Some(left_and_kept()), &Others::default());
        let previewed = stepped_to_its_end((preview, begun), |atom| probed(atom, present()));
        let change_set = previewed.iter().find_map(|effect| match effect {
            Effect::Emit(AppUpdate::ChangeSet(change_set)) => Some(change_set),
            _ => None,
        });
        let change_set = change_set.expect("a preview ends with its change set");
        let mut run = two_epochs_started_held_to(change_set);

        let begun: Vec<Effect<Failure>> = run.begin(Some(left_and_kept()), &Others::default());

        assert_eq!(
            told(&begun)[..2],
            [
                "-> forget: file:/found-gone, user:deploy, group:www, git:/srv/site, \
                 command:web/tool",
                LEFT_SAID,
            ],
        );
    }

    /// A set of one made thing the plan still names, one found file it
    /// dropped, and a made user, group, git checkout and command it
    /// dropped: each of the four is of a type lusid never removes.
    fn left_and_kept() -> Vec<Entry> {
        vec![
            // The plan names one thing lusid made still, so the run is
            // not refused.
            held("file:/a", "a", MADE),
            held("file:/found-gone", "web/found-gone", FOUND),
            held("user:deploy", "web/deploy", MADE),
            held("group:www", "web/www", MADE),
            held("git:/srv/site", "web/site", MADE),
            held("command:web/tool", "web/tool", MADE),
        ]
    }

    const LEFT_SAID: &str = "SetHoldsUnnamed: forgotten [file:/found-gone (web/found-gone)], \
                             waiting [], left [user:deploy (web/deploy), group:www (web/www), \
                             git:/srv/site (web/site), command:web/tool (web/tool)]";

    const FIRST_PROBES: &str = "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                                4 (ResourceStatesNodeStart file:/b)";

    /// A dropped thing lusid made of a type whose undo is not built
    /// still stays in the set and is reported as waiting, beside a
    /// thing that is left: every type lusid knows has an undo, so a key
    /// of a type it does not know stands in, and no forget names one.
    #[test]
    fn a_dropped_thing_lusid_made_of_a_type_whose_undo_is_not_built_still_stays_in_the_set_and_is_reported_as_waiting_beside_a_thing_that_is_left()
     {
        let waits = ["no-such-type:curl", "no-such-type:paru"];
        let mut set = vec![
            held("file:/a", "a", MADE),
            held("user:deploy", "web/deploy", MADE),
        ];
        set.extend(waits.iter().map(|key| held(key, "web/waits", MADE)));
        let mut run = two_epochs_started(asks(), &[]);

        let begun: Vec<Effect<Failure>> = run.begin(Some(set), &Others::default());

        let waiting: Vec<String> = waits
            .iter()
            .map(|key| format!("{key} (web/waits)"))
            .collect();
        assert_eq!(
            told(&begun),
            [
                "-> forget: user:deploy".to_owned(),
                format!(
                    "SetHoldsUnnamed: forgotten [], waiting [{}], left [user:deploy (web/deploy)]",
                    waiting.join(", ")
                ),
                FIRST_PROBES.to_owned(),
            ],
        );
        let effects = stepped_to_its_end((run, begun), |atom| probed(atom, present()));
        assert_eq!(operated_for(&effects), Vec::<Vec<String>>::new());
    }

    /// On a machine that is not booted, a dropped thing lusid made whose
    /// undo cannot be made there waits, as one whose undo is not built
    /// does: a unit of a user's own instance, a flatpak, a container, and
    /// a pacman and an aur package.
    /// A unit of the system's instance is undone there, and on a live
    /// machine each of them is.
    #[test]
    fn offline_a_dropped_thing_whose_undo_cannot_be_made_there_waits_and_a_system_unit_is_removed()
    {
        let unit = First::Unit {
            enabling: Did::Made,
            starting: Some(Did::Made),
        };
        let cannot = [
            "flatpak:org.gnome.Maps",
            "podman:web",
            "pacman:curl",
            "aur:paru",
        ];
        let mut set = vec![
            held("file:/a", "a", MADE),
            held("systemd:web.service", "web/unit", unit),
            held("systemd@user:sync.service", "web/sync", unit),
        ];
        set.extend(cannot.iter().map(|key| held(key, "web/apps", MADE)));
        let unnamed = |begun: &[Effect<Failure>]| -> Unnamed {
            begun
                .iter()
                .find_map(|effect| match effect {
                    Effect::Emit(AppUpdate::SetHoldsUnnamed(unnamed)) => Some(unnamed.clone()),
                    _ => None,
                })
                .expect("the run says what its set holds that the plan stopped naming")
        };
        let keys = |keys: &[UnnamedKey]| -> Vec<String> {
            keys.iter().map(|key| key.key.to_string()).collect()
        };

        let mut offline = two_epochs_forgetting_on(Machine::Offline, asks(), &[], &[]);
        let begun: Vec<Effect<Failure>> = offline.begin(Some(set.clone()), &Others::default());
        let said = unnamed(&begun);
        assert_eq!(
            keys(&said.waiting),
            [
                "systemd@user:sync.service",
                "flatpak:org.gnome.Maps",
                "podman:web",
                "pacman:curl",
                "aur:paru",
            ]
        );
        assert_eq!(keys(&said.removing), ["systemd:web.service"]);
        assert!(
            !begun
                .iter()
                .any(|effect| matches!(effect, Effect::Forget { .. })),
            "nothing that waits is forgotten"
        );

        let mut live = two_epochs_started(asks(), &[]);
        let begun: Vec<Effect<Failure>> = live.begin(Some(set), &Others::default());
        let said = unnamed(&begun);
        assert!(said.waiting.is_empty(), "{:?}", said.waiting);
        assert_eq!(said.removing.len(), 6);
    }

    /// The refusal of a run that would remove every key lusid made
    /// counts a thing that is left: a plan that stops naming a made
    /// user and a made command, and names nothing else lusid made, is
    /// refused, a preview and an apply alike. Nothing is forgotten and
    /// nothing is said as left.
    #[test]
    fn a_run_that_drops_every_made_key_is_refused_though_each_is_of_a_type_whose_thing_is_left() {
        let set = [
            held("file:/b", "b", FOUND),
            held("user:deploy", "web/deploy", MADE),
            held("command:web/tool", "web/tool", MADE),
        ];
        assert_eq!(
            begun_on(&set, &Others::default(), &[]),
            ["-> end: every made key dropped: user:deploy, command:web/tool"],
        );
    }

    /// [`held`], with the keys its atom required and whether its item
    /// reached it under `sudo`.
    fn held_requiring(key: &str, requires: &[&str], sudo: bool) -> Entry {
        Entry {
            requires: requires
                .iter()
                .map(|key| key.parse().expect("the test's key is one"))
                .collect(),
            sudo,
            ..held(key, "gone", MADE)
        }
    }

    /// What the machine's other sets hold, once the run is the sets'
    /// writer.
    fn reread(run: &mut Run, others: Others) -> Vec<Effect<Failure>> {
        run.step(Input::Reread { others })
    }

    /// Removals run before additions, in every case: an apply that asks
    /// makes them before the first epoch's probes, behind one ask that
    /// shows each, and once it has read the sets again as their writer.
    /// A thing is removed before what it required, and place in the set
    /// orders only what no such edge orders, the later entry first. Each
    /// entry is dropped as its thing is removed. A removal fires no
    /// handler: the item that declared the dropped file has an
    /// `on_change` still, and nothing comes to be owed.
    #[test]
    fn removals_run_before_additions_in_the_order_their_requires_give_and_a_removal_fires_no_handler()
     {
        let tree = plain_branch(vec![item("conf", vec![handler_op()], &["/a"])]);
        let epochs = vec![vec![(2, file("/a"))]];
        let planned = Planned {
            tree: atoms(tree),
            epochs,
            requires: HashMap::new(),
            forget: BTreeSet::new(),
        };
        let (mut run, opening) = Run::start::<Failure>(
            planned,
            None,
            None,
            asks(),
            Vec::new(),
            Redactor::empty(),
            Machine::Live,
        );
        assert!(opening.is_empty());
        // `/y` required `/x` and is before it in the set: by place alone
        // `/x` would go first. Each was declared by `conf`.
        let set = vec![
            held("file:/a", "conf", MADE),
            Entry {
                paths: vec!["conf".parse().unwrap()],
                ..held_requiring("file:/y", &["file:/x"], false)
            },
            Entry {
                paths: vec!["conf".parse().unwrap()],
                ..held_requiring("file:/x", &[], false)
            },
            Entry {
                paths: vec!["conf".parse().unwrap()],
                ..held_requiring("file:/z", &[], false)
            },
        ];

        let begun = run.begin(Some(set.clone()), &Others::default());
        assert_eq!(
            told(&begun),
            [
                "SetHoldsUnnamed: forgotten [], waiting [], removing [file:/z (conf), \
                 file:/y (conf), file:/x (conf)]",
                "-> read the sets again, holding: file:/z, file:/y, file:/x",
            ],
        );
        assert!(!run.has_privileged_step(), "no removal is under sudo");

        let effects = stepped((run, begun), |atom| probed(atom, absent()), There::Yes);
        assert_eq!(
            told(&effects),
            [
                "SetHoldsUnnamed: forgotten [], waiting [], removing [file:/z (conf), \
                 file:/y (conf), file:/x (conf)]",
                "-> read the sets again, holding: file:/z, file:/y, file:/x",
                "-> probe, of the removals: 0 (FileUnmade(/z)), 1 (FileUnmade(/y)), \
                 2 (FileUnmade(/x))",
                "EpochReady, of the removals: 3 of 3 remove: file:/z Removed, file:/y Removed, \
                 file:/x Removed",
                "-> ask, of the removals",
                "OperationsApplyEpochAdded 0: epoch 0, Removal, 1 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
                "OperationApplyComplete 0.0",
                "-> forget: file:/z",
                "Removal file:/z (conf): removed",
                "OperationsApplyEpochAdded 1: epoch 0, Removal, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
                "OperationApplyComplete 1.0",
                "-> forget: file:/y",
                "Removal file:/y (conf): removed",
                "OperationsApplyEpochAdded 2: epoch 0, Removal, 1 operations",
                "OperationApplyStart 2.0",
                "-> run 2.0",
                "OperationApplyComplete 2.0",
                "-> forget: file:/x",
                "Removal file:/x (conf): removed",
                // The first addition: the plan's own epoch, after every
                // removal. Its change owes the item's handler, as ever.
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a)",
                "ResourceStatesNodeComplete file:/a: Absent",
                "ResourceChangesNode file:/a: a change",
                "OperationsNode file:/a",
                "EpochReady 0: 1 of 1 atoms change, 1 handlers due",
                "-> ask, of epoch 0",
                "HandlersOwed conf",
                "OperationsApplyEpochAdded 3: epoch 0, Change, 1 operations",
                "OperationApplyStart 3.0",
                "-> run 3.0",
                "OperationApplyComplete 3.0",
                "OperationsApplyEpochAdded 4: epoch 0, OnChange, 1 operations",
                "OperationApplyStart 4.0",
                "-> run 4.0",
                "OperationApplyComplete 4.0",
                "HandlersSettled conf",
                "-> end: succeeded, with changes",
            ],
        );
        // Each removal's operation runs for the removed key alone.
        assert_eq!(
            operated_for(&effects)[..3],
            [["file:/z"], ["file:/y"], ["file:/x"]]
        );
        // Each entry is named whole as it is dropped.
        let forgotten: Vec<&Entry> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Forget { entries } => Some(entries),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(forgotten, [&set[3], &set[1], &set[2]]);
    }

    /// With the plan's own atom as wanted, a run whose one change is a
    /// removal fires no handler and ends as one that had changes.
    #[test]
    fn a_run_whose_one_change_is_a_removal_owes_no_handler_and_ends_with_changes() {
        let tree = plain_branch(vec![item("conf", vec![handler_op()], &["/a"])]);
        let planned = Planned {
            tree: atoms(tree),
            epochs: vec![vec![(2, file("/a"))]],
            requires: HashMap::new(),
            forget: BTreeSet::new(),
        };
        let (mut run, _) = Run::start::<Failure>(
            planned,
            None,
            None,
            asks(),
            Vec::new(),
            Redactor::empty(),
            Machine::Live,
        );
        let gone = Entry {
            paths: vec!["conf".parse().unwrap()],
            ..held_requiring("file:/x", &[], false)
        };
        let begun = run.begin(
            Some(vec![held("file:/a", "conf", MADE), gone]),
            &Others::default(),
        );
        let effects = stepped((run, begun), |atom| probed(atom, present()), There::Yes);
        let told = told(&effects);
        assert!(
            !told.iter().any(|line| line.starts_with("Handlers")),
            "{told:?}"
        );
        assert_eq!(operated_for(&effects), [["file:/x"]]);
        assert_eq!(told.last().unwrap(), "-> end: succeeded, with changes");
    }

    /// A removal that finds nothing at its thing has nothing to do: the
    /// run says so and drops the entry, with nobody asked and no
    /// operation, and goes on to the plan's first epoch.
    #[test]
    fn a_removal_that_finds_nothing_there_says_so_and_drops_its_entry_with_nothing_asked() {
        let set = vec![held("file:/a", "a", MADE), held("file:/gone", "old", MADE)];
        let mut run = two_epochs_started(asks(), &[]);
        let begun: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());
        assert_eq!(
            told(&reread(&mut run, Others::default())),
            ["-> probe, of the removals: 0 (FileUnmade(/gone))"]
        );

        let found = run.step(probed(0, absent()));

        assert_eq!(
            told(&found),
            [
                "-> forget: file:/gone",
                "Removal file:/gone (old): nothing there",
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                 4 (ResourceStatesNodeStart file:/b)",
            ],
        );
        let Some(Effect::Forget { entries }) = found.first() else {
            panic!("the first effect forgets");
        };
        assert_eq!(*entries, [set[1].clone()]);
        assert_eq!(
            told(&begun).len(),
            2,
            "what the set holds, and the second read"
        );
    }

    /// What the probe of a file's undo gives where the entry holds
    /// nothing of what lusid wrote, as each entry of these tests does.
    fn nothing_recorded() -> ResourceState {
        ResourceState::File(FileState::NothingRecorded)
    }

    /// A removal that finds its file there and not as lusid wrote it
    /// deletes nothing: the file is left with no operation and nobody
    /// asked, its entry is dropped, and the run says so by the key, an
    /// apply that asks and one held to a change set alike. The entries
    /// here hold nothing of what lusid wrote, as one of a set of the
    /// version before does, so the reason is that nothing is recorded.
    #[test]
    fn a_removal_whose_file_is_not_as_lusid_wrote_it_gives_no_operation_drops_its_entry_and_says_that_the_file_is_left()
     {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/edited", "old", MADE),
            held("file:/gone", "old", MADE),
        ];
        let left = [
            "-> forget: file:/gone, file:/edited",
            "Removal file:/gone (old): nothing there",
            "Removal file:/edited (old): left, NothingRecorded, dropped: true",
            "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
             4 (ResourceStatesNodeStart file:/b)",
        ];
        // A preview that found neither thing as lusid wrote it.
        let nothing_approved = change_set_of(&previewed_with(&set, &[], |_| false));
        assert!(nothing_approved.removals().is_empty());
        for mut run in [
            two_epochs_started(asks(), &[]),
            two_epochs_started_held_to(&nothing_approved),
        ] {
            let _: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());
            assert_eq!(
                told(&reread(&mut run, Others::default())),
                ["-> probe, of the removals: 0 (FileUnmade(/gone)), 1 (FileUnmade(/edited))"]
            );
            assert!(run.step(probed(0, absent())).is_empty());
            assert_eq!(step(&mut run, probed(1, nothing_recorded())), left);
        }

        // An apply held to a change set that approved the removal stops:
        // the file was as lusid wrote it at the preview, and is not now.
        let there = |probe: &str| probe == "FileUnmade(/edited)";
        let approved = change_set_of(&previewed_with(&set, &[], there));
        assert_eq!(approved.removals().len(), 1);
        let mut run = two_epochs_started_held_to(&approved);
        let _: Vec<Effect<Failure>> = run.begin(Some(set), &Others::default());
        let _ = reread(&mut run, Others::default());
        assert!(run.step(probed(0, absent())).is_empty());
        assert_eq!(
            step(&mut run, probed(1, nothing_recorded())),
            [
                "-> end: removals not as approved: file:/edited would not be removed, where its \
              removal was approved"
            ]
        );
    }

    /// A preview's change set holds no `removed` change for a file that
    /// is not as lusid wrote it, as it holds none for one that is gone.
    /// The preview says that an apply would leave the file, drops no
    /// entry, and ends as one with no change.
    #[test]
    fn a_preview_s_change_set_holds_no_removed_change_for_a_file_that_is_not_as_lusid_wrote_it_and_the_preview_says_that_it_would_be_left()
     {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/edited", "old", MADE),
        ];
        let mut preview = two_epochs_started(Writes::Off, &[]);
        let begun: Vec<Effect<Failure>> = preview.begin(Some(set), &Others::default());
        assert_eq!(
            told(&begun),
            [
                "SetHoldsUnnamed: forgotten [], waiting [], removing [file:/edited (old)]",
                "-> probe, of the removals: 0 (FileUnmade(/edited))",
            ],
        );
        let found = preview.step(probed(0, nothing_recorded()));
        assert_eq!(
            told(&found),
            [
                "Removal file:/edited (old): left, NothingRecorded, dropped: false",
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                 4 (ResourceStatesNodeStart file:/b)",
            ],
        );
        let effects = stepped_to_its_end((preview, found), |atom| probed(atom, present()));
        assert!(change_set_of(&effects).removals().is_empty());
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some("-> end: succeeded, with no change")
        );
    }

    /// A flatpak remote that something installed still comes from is
    /// neither removed nor forgotten: its removal would fail, so the run
    /// keeps its entry, with no operation and nobody asked, and says so
    /// by the key. An apply and a preview alike.
    #[test]
    fn a_removal_of_a_flatpak_remote_something_still_comes_from_keeps_its_entry_and_says_so() {
        use lusid_resource::flatpak_remote::FlatpakRemoteState;
        let set = vec![
            held("file:/a", "a", MADE),
            held("flatpak-remote:custom", "old", MADE),
        ];
        let in_use = || {
            ResourceState::FlatpakRemote(FlatpakRemoteState::InUse {
                url: "https://example.org/repo/".into(),
                refs: 1,
            })
        };
        let kept = [
            "Removal flatpak-remote:custom (old): in use, kept",
            "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
             4 (ResourceStatesNodeStart file:/b)",
        ];
        let mut run = two_epochs_started(asks(), &[]);
        let _: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());
        assert_eq!(
            told(&reread(&mut run, Others::default())),
            ["-> probe, of the removals: 0 (FlatpakRemote::Unmade(name = custom, user = false))"]
        );
        assert_eq!(step(&mut run, probed(0, in_use())), kept);

        let mut preview = two_epochs_started(Writes::Off, &[]);
        let _: Vec<Effect<Failure>> = preview.begin(Some(set), &Others::default());
        let found = preview.step(probed(0, in_use()));
        assert_eq!(told(&found), kept);
        let effects = stepped_to_its_end((preview, found), |atom| probed(atom, present()));
        assert!(change_set_of(&effects).removals().is_empty());
    }

    /// The removals' ask names every removal, however many: an epoch's
    /// ask is cut past sixteen changes, and this one is not, since no
    /// removal is made that the ask did not name.
    #[test]
    fn the_removals_ask_names_every_removal_however_many() {
        let gone = (0..40).map(|nth| held(&format!("file:/gone/{nth:02}"), "old", MADE));
        let set: Vec<Entry> = std::iter::once(held("file:/a", "a", MADE))
            .chain(gone)
            .collect();
        let mut run = two_epochs_started(asks(), &[]);
        let _: Vec<Effect<Failure>> = run.begin(Some(set), &Others::default());
        reread(&mut run, Others::default());
        let mut asked = Vec::new();
        for place in 0..40 {
            asked = run.step(probed(place, present()));
        }
        let [Effect::AskApproval { summary, .. }] = asked.as_slice() else {
            panic!("the last probe leads to the ask");
        };
        assert_eq!(summary.change_labels.len(), 40);
        assert_eq!(summary.truncated_count, 0);
        assert_eq!((summary.atoms_total, summary.atoms_changed), (40, 40));
    }

    /// An apply with no change set removes nothing that no ask showed:
    /// the ask shows each removal, and where nobody is there the run
    /// ends as needing approval, with no operation asked for and no
    /// entry dropped. A cancel at the ask ends it the same way, as
    /// aborted.
    #[test]
    fn the_removals_ask_with_nobody_there_ends_the_run_as_needing_approval_with_nothing_removed() {
        let set = vec![held("file:/a", "a", MADE), held("file:/gone", "old", MADE)];
        for unanswered in [true, false] {
            let mut run = two_epochs_started(asks(), &[]);
            let _: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());
            reread(&mut run, Others::default());
            assert_eq!(
                step(&mut run, probed(0, present())),
                [
                    "EpochReady, of the removals: 1 of 1 remove: file:/gone Removed",
                    "-> ask, of the removals",
                ],
            );
            let (input, ending) = match unanswered {
                true => (Input::Unanswered, "-> end: needs approval of the removals"),
                false => (
                    Input::Canceled { by: AbortedBy::No },
                    "-> end: aborted at epoch 0, before its probes, in the removals of what the \
                     description stopped naming: a front end said no",
                ),
            };
            assert_eq!(step(&mut run, input), [ending]);
        }
    }

    /// A key another set of the machine came to hold after the run's
    /// first read of the sets, and before its lock, is not removed: the
    /// second read, made as the sets' writer, shows it, and the run
    /// drops the entry, says whose the thing is, and asks for no probe
    /// and no operation of it. A removal no other set holds goes on.
    #[test]
    fn a_key_another_set_came_to_hold_between_the_first_read_and_the_lock_is_dropped_and_not_removed()
     {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/shared", "old", MADE),
            held("file:/ours", "old", MADE),
        ];
        let mut run = two_epochs_started(asks(), &[]);
        // The first read: no other set holds either key.
        let begun: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());
        assert_eq!(
            told(&begun)[1],
            "-> read the sets again, holding: file:/ours, file:/shared"
        );

        let now = Others::of([other_set("infra", &["file:/shared"])]);
        let effects = reread(&mut run, now);

        assert_eq!(
            told(&effects),
            [
                "-> forget: file:/shared",
                "Removal file:/shared (old): held by infra",
                "-> probe, of the removals: 0 (FileUnmade(/ours))",
            ],
        );
        let rest = stepped((run, effects), |atom| probed(atom, present()), There::Yes);
        assert_eq!(operated_for(&rest), [["file:/ours"]]);

        // Where every removal is another set's by then, none is probed.
        let mut run = two_epochs_started(asks(), &[]);
        let _: Vec<Effect<Failure>> = run.begin(Some(set), &Others::default());
        let all = Others::of([other_set("infra", &["file:/shared", "file:/ours"])]);
        assert_eq!(
            told(&reread(&mut run, all))[2..],
            [
                "Removal file:/shared (old): held by infra",
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                 4 (ResourceStatesNodeStart file:/b)",
            ],
        );
    }

    /// [`two_epochs_started`], held to `change_set`, which is of its plan:
    /// the run waits on its set.
    fn two_epochs_started_held_to(change_set: &ChangeSet) -> Run {
        let tree = atoms(plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![], &["/c"]),
        ]));
        let approved =
            Approved::of(change_set, &tree, None, None).expect("the change set is of this plan");
        two_epochs_started(Writes::Approved { approved }, &[])
    }

    /// A preview of [`two_epochs_started`] on a machine whose set is
    /// `set`, begun and stepped to its end: `there` says whether the
    /// thing of a removal's probe, by its text, is there. Each atom of
    /// the plan is found as wanted. Returns each effect it asked for.
    fn previewed_with(
        set: &[Entry],
        names: &[&str],
        there: impl Fn(&str) -> bool,
    ) -> Vec<Effect<Failure>> {
        let mut preview = two_epochs_started(Writes::Off, names);
        let mut effects: Vec<Effect<Failure>> =
            preview.begin(Some(set.to_vec()), &Others::default());
        for found in removals_found(&effects, &there) {
            effects.extend(preview.step(found));
        }
        // Those probes are answered: the rest steps as any preview does.
        effects.retain(|effect| !matches!(effect, Effect::ProbeRemovals { .. }));
        stepped_to_its_end((preview, effects), |atom| probed(atom, present()))
    }

    /// The answer to each probe of the removals in `effects`: `there`
    /// says whether the thing of a probe, by its text, is there.
    fn removals_found(
        effects: &[Effect<Failure>],
        there: &impl Fn(&str) -> bool,
    ) -> Vec<Input<Failure>> {
        let probes = effects.iter().filter_map(|effect| match effect {
            Effect::ProbeRemovals { probes } => Some(probes),
            _ => None,
        });
        probes
            .flatten()
            .map(|probe| {
                let state = match there(&probe.resource.to_string()) {
                    true => present(),
                    false => absent(),
                };
                probed(probe.atom, state)
            })
            .collect()
    }

    /// A made candidate whose type's undo removes it is a `removed` change of
    /// a preview's change set, where its thing is there: the preview
    /// probes each removal, with no second read of the sets, and forgets
    /// and removes nothing. One whose thing is gone already is no entry.
    /// Each answer of such a change set follows a change, since an apply
    /// makes the removals before it probes the plan's first atom.
    ///
    /// An apply held to that change set makes the removals it holds with
    /// nothing asked, before the first epoch's probes, and drops the
    /// entry of each, and of one that finds nothing there.
    #[test]
    fn a_preview_s_change_set_holds_each_removal_whose_thing_is_there_and_an_apply_held_to_it_makes_them_with_nothing_asked()
     {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/found", "old", FOUND),
            held("file:/gone", "old", MADE),
            held("file:/missing", "old", MADE),
        ];
        let mut preview = two_epochs_started(Writes::Off, &[]);
        let begun: Vec<Effect<Failure>> = preview.begin(Some(set.clone()), &Others::default());
        assert_eq!(
            told(&begun),
            [
                "SetHoldsUnnamed: forgotten [file:/found (old)], waiting [], removing \
                 [file:/missing (old), file:/gone (old)]",
                "-> probe, of the removals: 0 (FileUnmade(/missing)), 1 (FileUnmade(/gone))",
            ],
        );
        assert!(preview.step(probed(0, absent())).is_empty());
        assert_eq!(
            step(&mut preview, probed(1, present())),
            [
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
              4 (ResourceStatesNodeStart file:/b)"
            ],
            "a preview drops no entry, asks nothing and removes nothing",
        );

        let there = |probe: &str| probe == "FileUnmade(/gone)";
        let effects = previewed_with(&set, &[], there);
        assert_eq!(operated_for(&effects), Vec::<Vec<String>>::new());
        let change_set = change_set_of(&effects);
        let removed = change_set.removals();
        assert_eq!(removed.len(), 1, "one whose thing is gone is no removal");
        assert_eq!(removed[0].key.to_string(), "file:/gone");
        assert_eq!(removed[0].kind, lusid_resource::ChangeKind::Removed);
        assert_eq!(paths(&removed[0].paths), "old");
        assert!(change_set.answers().iter().all(|a| a.follows_a_change));
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some("-> end: succeeded, with no change")
        );

        let mut apply = two_epochs_started_held_to(&change_set);
        let mut effects: Vec<Effect<Failure>> = apply.begin(Some(set), &Others::default());
        assert_eq!(
            told(&effects),
            [
                "-> forget: file:/found",
                "SetHoldsUnnamed: forgotten [file:/found (old)], waiting [], removing \
                 [file:/missing (old), file:/gone (old)]",
                "-> read the sets again, holding: file:/missing, file:/gone",
            ],
        );
        let probes = reread(&mut apply, Others::default());
        let found = removals_found(&probes, &there);
        effects.extend(probes);
        let mut removed = Vec::new();
        for found in found {
            removed.extend(apply.step(found));
        }
        assert_eq!(
            told(&removed),
            [
                "-> forget: file:/missing",
                "Removal file:/missing (old): nothing there",
                "OperationsApplyEpochAdded 0: epoch 0, Removal, 1 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
            ],
            "the change set approved the removal, so nothing is asked",
        );
        effects.extend(removed);
        // The second read and the removals' probes are answered.
        let answered = |effect: &Effect<Failure>| {
            matches!(effect, Effect::Reread { .. } | Effect::ProbeRemovals { .. })
        };
        effects.retain(|effect| !answered(effect));
        let effects = stepped_to_its_end((apply, effects), |atom| probed(atom, present()));
        assert_eq!(operated_for(&effects), [["file:/gone"]]);
        let said = told(&effects);
        assert!(
            said.contains(&"Removal file:/gone (old): removed".to_owned()),
            "{said:?}"
        );
        assert_eq!(
            said.last().map(String::as_str),
            Some("-> end: succeeded, with changes")
        );
    }

    /// An apply held to a change set stops before any removal and any
    /// operation where its removals are not as approved: the set gives
    /// one the change set does not hold or holds another way, or the
    /// change set holds one the run would not make, since the set gives
    /// it no longer, nothing is there, or another set came to hold it.
    /// No entry of a removal is dropped by a run that stops so.
    #[test]
    fn an_apply_held_to_a_change_set_stops_before_any_operation_where_the_set_gives_a_removal_the_change_set_does_not_hold()
     {
        let kept = || vec![held("file:/a", "a", MADE)];
        let with_gone = |sudo: bool| {
            let mut set = kept();
            set.push(held_requiring("file:/gone", &[], sudo));
            set
        };
        let preview_of = |set: &[Entry]| change_set_of(&previewed_with(set, &[], |_| true));
        let holds_none = preview_of(&kept());
        let holds_gone = preview_of(&with_gone(false));
        assert!(holds_none.removals().is_empty());
        assert_eq!(holds_gone.removals().len(), 1);

        // Step an apply held to `change_set` on a machine whose set is
        // `set`, whose other sets come to hold `others` under the lock,
        // and where the thing of each removal is there or not.
        let stopped = |change_set: &ChangeSet, set: Vec<Entry>, others: Others, there: bool| {
            let mut apply = two_epochs_started_held_to(change_set);
            let mut effects: Vec<Effect<Failure>> = apply.begin(Some(set), &Others::default());
            if matches!(effects.last(), Some(Effect::Reread { .. })) {
                effects.extend(reread(&mut apply, others));
            }
            for found in removals_found(&effects, &|_| there) {
                effects.extend(apply.step(found));
            }
            let no_operation = |effect: &Effect<Failure>| {
                !matches!(effect, Effect::RunOperation { .. } | Effect::Forget { .. })
            };
            assert!(effects.iter().all(no_operation), "{:?}", told(&effects));
            told(&effects).pop().expect("the run said how it ended")
        };

        assert_eq!(
            stopped(&holds_none, with_gone(false), Others::default(), true),
            "-> end: removals not as approved: file:/gone would be removed, where no removal \
             was approved",
        );
        // The set gives it no longer: the run ends as it begins.
        let mut apply = two_epochs_started_held_to(&holds_gone);
        let begun: Vec<Effect<Failure>> = apply.begin(Some(kept()), &Others::default());
        let not_removed = "-> end: removals not as approved: file:/gone would not be removed, \
                           where its removal was approved";
        assert_eq!(told(&begun), [not_removed]);
        let mut apply = two_epochs_started_held_to(&holds_gone);
        let begun: Vec<Effect<Failure>> = apply.begin(None, &Others::default());
        assert_eq!(
            told(&begun),
            [not_removed],
            "a machine with no set gives none"
        );
        // Nothing is there to remove.
        assert_eq!(
            stopped(&holds_gone, with_gone(false), Others::default(), false),
            not_removed,
        );
        // Another set came to hold it before the run took the lock.
        let theirs = Others::of([other_set("infra", &["file:/gone"])]);
        assert_eq!(
            stopped(&holds_gone, with_gone(false), theirs, true),
            not_removed,
        );
        // The entry came to say the thing is reached under `sudo`.
        assert_eq!(
            stopped(&holds_gone, with_gone(true), Others::default(), true),
            "-> end: removals not as approved: file:/gone would be removed another way than \
             was approved",
        );
    }

    /// A change set of a selection holds only the removals of keys the
    /// set recorded under the selection.
    #[test]
    fn a_change_set_of_a_selection_holds_no_removal_of_a_key_recorded_outside_it() {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/under", "a/old", MADE),
            held("file:/outside", "b/old", MADE),
        ];
        let part = change_set_of(&previewed_with(&set, &["a"], |_| true));
        assert!(!part.selection().is_empty());
        let removed = |change_set: &ChangeSet| -> Vec<String> {
            let removals = change_set.removals().iter();
            removals.map(|removed| removed.key.to_string()).collect()
        };
        assert_eq!(removed(&part), ["file:/under"]);

        let whole = change_set_of(&previewed_with(&set, &[], |_| true));
        assert_eq!(removed(&whole), ["file:/outside", "file:/under"]);
    }

    /// A run of a part removes no key recorded outside its selection:
    /// only an entry recorded at a path under the selection is read.
    #[test]
    fn a_run_of_a_part_removes_no_key_recorded_outside_the_selection() {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/under", "a/old", MADE),
            held("file:/outside", "b/old", MADE),
        ];
        let mut run = two_epochs_started(asks(), &["a"]);
        let begun: Vec<Effect<Failure>> = run.begin(Some(set), &Others::default());
        assert_eq!(
            told(&begun),
            [
                "SetHoldsUnnamed: forgotten [], waiting [], removing [file:/under (a/old)]",
                "-> read the sets again, holding: file:/under",
            ],
        );
        let effects = stepped((run, begun), |atom| probed(atom, present()), There::Yes);
        assert_eq!(operated_for(&effects), [["file:/under"]]);
    }

    /// A dropped file whose item reached it under `sudo` is removed
    /// under `sudo`, by the entry's word: its probe and its operation
    /// each start it. So an apply whose plan starts no `sudo` has a
    /// privileged step once it is handed such a set, and the run names
    /// the removal as its one reason. A preview probes the removal under
    /// `sudo` too, so it has one, and a run on a machine that is not
    /// booted has none, where nothing is wrapped in `sudo`.
    #[test]
    fn a_dropped_file_under_sudo_is_removed_under_sudo_and_is_a_privileged_step_of_an_apply_and_of_a_preview_that_probes_it()
     {
        let set = || {
            vec![
                held("file:/a", "a", MADE),
                held_requiring("file:/etc/gone", &[], true),
                held_requiring("file:/plain", &[], false),
            ]
        };
        let mut run = two_epochs_started(asks(), &[]);
        assert!(!run.has_privileged_step(), "the plan starts no sudo");
        let begun: Vec<Effect<Failure>> = run.begin(Some(set()), &Others::default());
        assert!(run.has_privileged_step());
        assert_eq!(
            run.privileged_by_removals_alone(),
            ["file:/etc/gone".parse::<AtomKey>().unwrap()]
        );
        let effects = stepped((run, begun), |atom| probed(atom, present()), There::Yes);
        let under_sudo: Vec<(String, bool)> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::ProbeRemovals { probes } => Some(probes),
                _ => None,
            })
            .flatten()
            .map(|probe| {
                let under_sudo = probe.resource.under_sudo();
                assert_eq!(under_sudo.probe, under_sudo.change);
                (probe.resource.to_string(), under_sudo.probe)
            })
            .collect();
        assert_eq!(
            under_sudo,
            [
                ("FileUnmade(/plain)".to_owned(), false),
                ("FileUnmade(/etc/gone)".to_owned(), true),
            ]
        );
        let operations: Vec<bool> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::RunOperation { operation, .. } => Some(operation.under_sudo()),
                _ => None,
            })
            .collect();
        assert_eq!(operations, [false, true]);

        let mut preview = two_epochs_started(Writes::Off, &[]);
        let _: Vec<Effect<Failure>> = preview.begin(Some(set()), &Others::default());
        assert!(preview.has_privileged_step(), "its probe is under sudo");
        assert_eq!(preview.privileged_by_removals_alone().len(), 1);
    }

    /// A run that stops in the middle of its removals leaves the entries
    /// of what it did not remove: an operation that fails ends the run
    /// by the removal's key, with the removal before it done and its
    /// entry dropped, and no entry dropped after. A probe of a removal
    /// that fails ends it before any ask.
    #[test]
    fn a_removal_that_fails_ends_the_run_by_its_key_and_leaves_the_entries_of_what_was_not_removed()
    {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/first", "old", MADE),
            held("file:/second", "old", MADE),
        ];
        let mut run = two_epochs_started(asks(), &[]);
        let _: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());
        reread(&mut run, Others::default());
        // Place alone orders the two: the later entry first.
        run.step(probed(0, present()));
        run.step(probed(1, present()));
        let mut told_all = step(&mut run, Input::Approved);
        told_all.extend(step(&mut run, Input::OperationDone(Ok(()))));
        told_all.extend(step(&mut run, Input::OperationDone(Err("no such luck"))));
        assert_eq!(
            told_all,
            [
                "OperationsApplyEpochAdded 0: epoch 0, Removal, 1 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
                "OperationApplyComplete 0.0",
                "-> forget: file:/second",
                "Removal file:/second (old): removed",
                "OperationsApplyEpochAdded 1: epoch 0, Removal, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
                "OperationApplyComplete 1.0: no such luck",
                "-> end: the removal of file:/first failed: no such luck",
            ],
        );

        let mut run = two_epochs_started(asks(), &[]);
        let _: Vec<Effect<Failure>> = run.begin(Some(set), &Others::default());
        reread(&mut run, Others::default());
        let failed = Input::Probed {
            atom: 1,
            found: Err(ResourceStateError::File(
                lusid_resource::file::FileStateError::MissingSecret {
                    name: "none".into(),
                },
            )),
        };
        assert_eq!(
            step(&mut run, failed),
            ["-> end: the probe of the removal of file:/first failed"]
        );
    }

    fn holds(entries: &[&str]) -> ResourceState {
        use lusid_resource::directory::DirectoryState;
        let entries: Vec<String> = entries.iter().map(|entry| (*entry).to_owned()).collect();
        ResourceState::Directory(match entries.is_empty() {
            true => DirectoryState::Empty,
            false => DirectoryState::Holds(entries),
        })
    }

    /// A run that asks, whose set is `set`, at the probes of its
    /// removals: what it asked to have probed, in the order the removals
    /// are made in.
    fn at_its_removals_probes(writes: Writes, set: &[Entry]) -> (Run, Vec<String>) {
        let mut run = two_epochs_started(writes, &[]);
        let preview = matches!(run.writes, Writes::Off);
        let mut effects: Vec<Effect<Failure>> = run.begin(Some(set.to_vec()), &Others::default());
        if !preview {
            effects = run.step(Input::Reread {
                others: Others::default(),
            });
        }
        let probes = effects.iter().find_map(|effect| match effect {
            Effect::ProbeRemovals { probes } => Some(probes),
            _ => None,
        });
        let probes = probes.expect("the run probes its removals").iter();
        let probes = probes.map(|probe| probe.resource.to_string()).collect();
        (run, probes)
    }

    /// A directory lusid made that the description stops naming is
    /// removed only where it is empty. One whose probe finds that it
    /// holds something gives no operation: it is left as it is, its
    /// entry is dropped with the key of one that is gone, and the run
    /// says so by the key, with why. An empty one is asked about and
    /// removed as a file is. A preview drops nothing: it says what an
    /// apply would leave, and its change set holds the empty one alone.
    #[test]
    fn a_dropped_directory_whose_probe_finds_it_not_empty_is_left_dropped_from_the_set_and_said_and_an_empty_one_is_removed()
     {
        let set = vec![
            held("file:/a", "a", MADE),
            held("directory:/held", "old", MADE),
            held("directory:/link", "old", MADE),
            held("directory:/empty", "old", MADE),
        ];
        let probes = [
            "DirectoryUnmade(/empty)",
            "DirectoryUnmade(/link)",
            "DirectoryUnmade(/held)",
        ];
        let not_a_directory =
            || ResourceState::Directory(lusid_resource::directory::DirectoryState::NotADirectory);

        let (mut run, asked) = at_its_removals_probes(asks(), &set);
        assert_eq!(asked, probes);
        assert!(run.step(probed(0, holds(&[]))).is_empty());
        assert!(run.step(probed(1, not_a_directory())).is_empty());
        let found = run.step(probed(2, holds(&["theirs"])));
        let Some(Effect::Forget { entries }) = found.first() else {
            panic!("the keys of what is left are dropped first");
        };
        let dropped: Vec<String> = entries.iter().map(|entry| entry.key.to_string()).collect();
        assert_eq!(dropped, ["directory:/link", "directory:/held"]);
        assert_eq!(
            told(&found)[1..],
            [
                "Removal directory:/link (old): left, NotADirectory, dropped: true",
                "Removal directory:/held (old): left, NotEmpty, dropped: true",
                "EpochReady, of the removals: 1 of 3 remove: directory:/empty Removed",
                "-> ask, of the removals",
            ],
        );
        let removing: Vec<Effect<Failure>> = run.step(Input::Approved);
        let operations: Vec<String> = removing
            .iter()
            .filter_map(|effect| match effect {
                Effect::RunOperation { operation, .. } => Some(operation.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(operations, ["Directory::RemoveEmpty(path = /empty)"]);

        let (mut preview, _) = at_its_removals_probes(Writes::Off, &set);
        assert!(preview.step(probed(0, holds(&[]))).is_empty());
        assert!(preview.step(probed(1, not_a_directory())).is_empty());
        let found = preview.step(probed(2, holds(&["theirs"])));
        assert_eq!(
            told(&found)[..2],
            [
                "Removal directory:/link (old): left, NotADirectory, dropped: false",
                "Removal directory:/held (old): left, NotEmpty, dropped: false",
            ],
        );
        let effects = stepped_to_its_end((preview, found), |atom| probed(atom, present()));
        let held: Vec<String> = change_set_of(&effects)
            .removals()
            .iter()
            .map(|removal| format!("{} {}", removal.key, removal.change))
            .collect();
        assert_eq!(
            held,
            ["directory:/empty Directory::RemoveEmpty(path = /empty)"]
        );
    }

    /// A directory dropped together with what lusid made in it is
    /// removed with it. Every removal is probed before any is made, so
    /// the directory's probe finds those things in it: it is removed
    /// after them, whatever its place in the set and with no `requires`
    /// to say so, and is read as holding what its probe found less what
    /// the run takes from it. Its probe is told how many entries the
    /// run takes, which bounds what it lists. An entry the run does not
    /// take keeps the directory, and every directory above it: one a
    /// person put there, and a file that is left as not what lusid
    /// wrote.
    #[test]
    fn a_directory_dropped_with_what_lusid_made_in_it_is_removed_after_those_things_and_left_where_it_holds_anything_more()
     {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/d/f", "old", MADE),
            held("file:/d/sub/g", "old", MADE),
            held("directory:/d/sub", "old", MADE),
            held("directory:/d", "old", MADE),
        ];
        // By place alone, the later entry first, each directory would go
        // before what it holds.
        let probes = [
            "FileUnmade(/d/sub/g)",
            "DirectoryUnmade(/d/sub)",
            "FileUnmade(/d/f)",
            "DirectoryUnmade(/d)",
        ];
        let removed = |keys: &[&str]| {
            let labels: Vec<String> = keys.iter().map(|key| format!("{key} Removed")).collect();
            let (changed, of) = (keys.len(), probes.len());
            let labels = labels.join(", ");
            format!("EpochReady, of the removals: {changed} of {of} remove: {labels}")
        };
        let found = |writes: Writes, g: ResourceState, d: &[&str]| {
            let (mut run, asked) = at_its_removals_probes(writes, &set);
            assert_eq!(asked, probes);
            assert!(run.step(probed(0, g)).is_empty());
            assert!(run.step(probed(1, holds(&["g"]))).is_empty());
            assert!(run.step(probed(2, present())).is_empty());
            let found = run.step(probed(3, holds(d)));
            (run, found)
        };

        // The probe of `/d` lists no more than one entry past the two
        // the run takes from it, and that of `/d/sub` one past its one.
        let mut run = two_epochs_started(asks(), &[]);
        let _: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());
        let Stage::Rereading { removing } = &run.stage else {
            panic!("the run waits on the second read");
        };
        let beside: Vec<Resource> = removing
            .iter()
            .map(|removing| removing.undo.clone())
            .collect();
        let told_of = |path: &str, beside: usize| {
            Resource::undo(&Made {
                key: &format!("directory:{path}").parse().expect("a key"),
                sudo: false,
                first: MADE,
                wrote: None,
                key_file: None,
                added: &[],
            })
            .map(|undo| undo.removed_with(beside))
        };
        assert_eq!(Undo::Remove(beside[1].clone()), told_of("/d/sub", 1));
        assert_eq!(Undo::Remove(beside[3].clone()), told_of("/d", 2));

        // All four are removed: each directory holds only what the run
        // takes.
        let (_, all) = found(asks(), present(), &["f", "sub"]);
        assert_eq!(
            told(&all),
            [
                removed(&[
                    "file:/d/sub/g",
                    "directory:/d/sub",
                    "file:/d/f",
                    "directory:/d"
                ]),
                "-> ask, of the removals".to_owned(),
            ],
        );

        // A person's file in `/d` keeps `/d`, and nothing under it.
        let (_, theirs) = found(asks(), present(), &["f", "sub", "theirs"]);
        assert_eq!(
            told(&theirs)[1..],
            [
                "Removal directory:/d (old): left, NotEmpty, dropped: true".to_owned(),
                removed(&["file:/d/sub/g", "directory:/d/sub", "file:/d/f"]),
                "-> ask, of the removals".to_owned(),
            ],
        );

        // A file that is left keeps the directory it is in, and that
        // keeps the one above.
        let (_, edited) = found(asks(), nothing_recorded(), &["f", "sub"]);
        assert_eq!(
            told(&edited)[1..],
            [
                "Removal file:/d/sub/g (old): left, NothingRecorded, dropped: true".to_owned(),
                "Removal directory:/d/sub (old): left, NotEmpty, dropped: true".to_owned(),
                "Removal directory:/d (old): left, NotEmpty, dropped: true".to_owned(),
                removed(&["file:/d/f"]),
                "-> ask, of the removals".to_owned(),
            ],
        );

        // A preview's change set holds the directory beside what lusid
        // made in it, as an apply would remove them, and an apply held
        // to it makes the four with nothing asked. Where the directory
        // has gained a file since, the apply's own reading has no
        // removal of it, which is not as approved.
        let (preview, found_all) = found(Writes::Off, present(), &["f", "sub"]);
        let effects = stepped_to_its_end((preview, found_all), |atom| probed(atom, present()));
        let approved = change_set_of(&effects);
        let keys: Vec<String> = approved
            .removals()
            .iter()
            .map(|removal| removal.key.to_string())
            .collect();
        assert_eq!(
            keys,
            [
                "directory:/d",
                "directory:/d/sub",
                "file:/d/f",
                "file:/d/sub/g"
            ]
        );
        let held_to = |d: &[&str]| {
            let mut run = two_epochs_started_held_to(&approved);
            let _: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());
            let _ = reread(&mut run, Others::default());
            assert!(run.step(probed(0, present())).is_empty());
            assert!(run.step(probed(1, holds(&["g"]))).is_empty());
            assert!(run.step(probed(2, present())).is_empty());
            step(&mut run, probed(3, holds(d)))
        };
        let made = held_to(&["f", "sub"]);
        assert!(made[0].starts_with("OperationsApplyEpochAdded"), "{made:?}");
        assert!(!made.iter().any(|said| said.contains("ask")), "{made:?}");
        assert_eq!(
            held_to(&["f", "sub", "theirs"]),
            [
                "-> end: removals not as approved: directory:/d would not be removed, where its \
              removal was approved"
            ],
        );
    }

    /// The order of removals: a thing before what it required, through
    /// any number of edges, and by place, the later first, where no edge
    /// orders two. An edge to a key that is no removal orders nothing,
    /// and a cycle, which only a set written by hand holds, is taken by
    /// place.
    #[test]
    fn removals_are_ordered_by_what_each_required_and_by_place_only_between_those_no_edge_orders() {
        let ordered = |entries: &[(&str, &[&str])]| -> Vec<String> {
            let removing = entries.iter().map(|(key, requires)| {
                let entry = held_requiring(key, requires, false);
                let undo = file("/unread");
                Removing { entry, undo }
            });
            removal_order(removing.collect())
                .into_iter()
                .map(|removing| removing.entry.key.name().to_owned())
                .collect()
        };
        // No edge: the reverse of the set's order.
        assert_eq!(ordered(&[("file:/1", &[]), ("file:/2", &[])]), ["/2", "/1"]);
        // A chain written against the set's order: `/1` required `/2`,
        // which required `/3`.
        assert_eq!(
            ordered(&[
                ("file:/1", &["file:/2"]),
                ("file:/2", &["file:/3"]),
                ("file:/3", &[]),
                ("file:/4", &[]),
            ]),
            ["/4", "/1", "/2", "/3"]
        );
        // What `/1` required is still named by the plan, or forgotten.
        assert_eq!(
            ordered(&[("file:/1", &["file:/kept"]), ("file:/2", &[])]),
            ["/2", "/1"]
        );
        assert_eq!(
            ordered(&[
                ("file:/1", &["file:/2"]),
                ("file:/2", &["file:/1"]),
                ("file:/3", &[]),
            ]),
            ["/3", "/2", "/1"]
        );
        assert_eq!(ordered(&[]), Vec::<String>::new());
    }
    /// A machine with no set has no candidate, and the run says so, an
    /// apply and a preview alike. A set that holds no key the plan
    /// stopped naming has none either, and of that nothing is said.
    #[test]
    fn a_machine_with_no_set_has_no_candidate_and_the_run_says_so() {
        for writes in [asks(), Writes::Off] {
            let mut run = two_epochs_started(writes, &[]);
            let begun: Vec<Effect<Failure>> = run.begin(None, &Others::default());
            assert_eq!(
                told(&begun),
                [
                    "SetHoldsUnnamed: no set",
                    "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                     4 (ResourceStatesNodeStart file:/b)",
                ],
            );
        }

        let mut run = two_epochs_started(asks(), &[]);
        let all_named = vec![held("file:/a", "a", MADE), held("file:/c", "c", FOUND)];
        let begun: Vec<Effect<Failure>> = run.begin(Some(all_named), &Others::default());
        assert_eq!(
            told(&begun),
            [
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
              4 (ResourceStatesNodeStart file:/b)"
            ],
        );
    }

    /// A run of a part reads only the keys recorded at a path under its
    /// selection. One recorded elsewhere is neither forgotten nor said to
    /// wait, and neither is one recorded under an item the selection
    /// only pulled in. Where every such key is outside, the run says
    /// nothing of its set.
    #[test]
    fn a_run_of_a_part_reports_and_forgets_no_key_recorded_outside_the_selection() {
        let set = vec![
            held("file:/c-gone", "c/gone", FOUND),
            held("file:/b-gone", "b/gone", FOUND),
            held("no-such-type:b-made", "b/made", MADE),
            // `c` requires `a`, so a selection of `c` pulls `a` in.
            held("file:/a-gone", "a/gone", CHANGED),
            held("no-such-type:c-made", "c/made", MADE),
        ];
        let mut run = two_epochs_started(asks(), &["c"]);

        let begun: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &Others::default());

        assert_eq!(
            told(&begun),
            [
                "-> forget: file:/c-gone",
                "SetHoldsUnnamed: forgotten [file:/c-gone (c/gone)], waiting [no-such-type:c-made (c/made)]",
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a)",
            ],
        );

        let outside: Vec<Entry> = set
            .into_iter()
            .filter(|entry| !entry.paths[0].to_string().starts_with("c/"))
            .collect();
        let mut run = two_epochs_started(asks(), &["c"]);
        let begun: Vec<Effect<Failure>> = run.begin(Some(outside), &Others::default());
        assert_eq!(
            told(&begun),
            ["-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a)"],
        );
    }

    /// A preview says what an apply would forget and what waits, and
    /// asks for no entry to be forgotten.
    #[test]
    fn a_preview_says_what_an_apply_would_forget_and_asks_for_nothing_to_be_forgotten() {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/gone", "a/gone", FOUND),
            held("no-such-type:curl", "tools", MADE),
        ];
        let mut run = two_epochs_started(Writes::Off, &[]);

        let begun: Vec<Effect<Failure>> = run.begin(Some(set), &Others::default());

        assert_eq!(
            told(&begun),
            [
                "SetHoldsUnnamed: forgotten [file:/gone (a/gone)], waiting [no-such-type:curl (tools)]",
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                 4 (ResourceStatesNodeStart file:/b)",
            ],
        );
    }

    /// A plan of two apt items, started and not begun. `tools` wants
    /// `plugin` installed, and is the atom at 2. `gone` wants `legacy`
    /// gone, by the item's word, and is the atom at 4. Both are in the
    /// one epoch.
    fn two_packages_started(writes: Writes) -> Run {
        use lusid_resource::apt::AptResource;

        let wanted = Resource::Apt(AptResource::Present {
            package: "plugin".into(),
        });
        let unwanted = Resource::Apt(AptResource::Absent {
            package: "legacy".into(),
            with: Vec::new(),
        });
        let leaf = |node: &Resource| PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: node.clone(),
        };
        let item = |id: &str, node: &Resource| PlanTree::Branch {
            meta: PlanMeta {
                id: Some(PlanNodeId::PlanItem {
                    path: id.parse().expect("the test's path is one"),
                    plan_id: PlanId::Path(PathBuf::from("test.lusid")),
                }),
                ..PlanMeta::default()
            },
            children: vec![leaf(node)],
        };
        let tree = atoms(plain_branch(vec![
            item("tools", &wanted),
            item("gone", &unwanted),
        ]));
        let (run, _) = Run::start::<Failure>(
            Planned {
                tree,
                epochs: vec![vec![(2, wanted), (4, unwanted)]],
                requires: HashMap::new(),
                forget: BTreeSet::new(),
            },
            None,
            None,
            writes,
            Vec::new(),
            Redactor::empty(),
            Machine::Live,
        );
        run
    }

    fn not_installed(adds: &[&str]) -> ResourceState {
        ResourceState::Apt(lusid_resource::apt::AptState::NotInstalled {
            adds: adds.iter().map(|package| (*package).to_owned()).collect(),
        })
    }

    /// The state of a package that is installed and wanted gone: a
    /// removal names `packages`, and apt takes `takes`.
    fn removable(packages: &[&str], takes: &[&str]) -> ResourceState {
        let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        ResourceState::Apt(lusid_resource::apt::AptState::Removable {
            packages: owned(packages),
            takes: owned(takes),
        })
    }

    /// The set's entry for a package lusid installs lists the packages
    /// its install adds, as the probe before that install read them: the
    /// package and those apt pulls in with it. An atom that wants a
    /// package gone adds none.
    #[test]
    fn the_set_s_entry_for_an_installed_package_lists_the_packages_its_install_added() {
        let mut run = two_packages_started(asks());
        let _: Vec<Effect<Failure>> = run.begin(Some(Vec::new()), &Others::default());
        run.step(probed(2, not_installed(&["lib-a", "lib-shared", "plugin"])));
        run.step(probed(4, not_installed(&[])));
        let approved = run.step(Input::Approved);
        let Some(Effect::Record { entries, .. }) = approved.first() else {
            panic!(
                "the yes records the epoch's atoms first: {:?}",
                told_with_records(&approved)
            );
        };
        let added: Vec<(String, &[String])> = entries
            .iter()
            .map(|entry| (entry.key.to_string(), entry.added.as_slice()))
            .collect();
        let pulled_in = ["lib-a", "lib-shared", "plugin"].map(str::to_owned);
        assert_eq!(
            added,
            [
                ("apt:plugin".to_owned(), &pulled_in[..]),
                ("apt:legacy".to_owned(), &[][..]),
            ]
        );
        assert_eq!(entries[0].first, MADE);
    }

    /// A set whose plan still names `plugin`, which lusid installed, and
    /// stopped naming `app`, which lusid installed with two more
    /// packages.
    fn plugin_kept_and_app_dropped() -> Vec<Entry> {
        let app = Entry {
            added: ["lib-a", "app", "lib-shared"].map(str::to_owned).to_vec(),
            ..held("apt:app", "old", MADE)
        };
        vec![held("apt:plugin", "tools", MADE), app]
    }

    /// A removal names none of the packages its entry holds that the
    /// run keeps: one the plan has come to name, and one another set of
    /// the machine holds. Each is needed, so it is never taken with
    /// the package, and the run is not refused over it.
    #[test]
    fn a_removal_names_no_package_of_its_entry_s_that_the_plan_names_or_another_set_holds() {
        let mut set = plugin_kept_and_app_dropped();
        set[1].added = ["plugin", "other", "lib-a", "app"]
            .map(str::to_owned)
            .to_vec();
        let infra = Others::of([other_set("infra", &["apt:other"])]);
        for writes in [asks(), Writes::Off] {
            let mut run = two_packages_started(writes);
            let preview = matches!(run.writes, Writes::Off);
            let mut effects: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &infra);
            if !preview {
                effects = run.step(Input::Reread {
                    others: infra.clone(),
                });
            }
            let Some(Effect::ProbeRemovals { probes }) = effects.last() else {
                panic!("the run probes its removal: {:?}", told(&effects));
            };
            let probes: Vec<String> = probes
                .iter()
                .map(|probe| probe.resource.to_string())
                .collect();
            assert_eq!(probes, ["Apt::Absent(app, with = [lib-a])"]);
        }
    }

    /// The removal of a dropped package, in a run whose set is
    /// [`plugin_kept_and_app_dropped`] and whose machine's other sets
    /// are `others`, once its probe found `found`.
    fn app_s_removal_found(writes: Writes, others: &Others, found: ResourceState) -> Vec<String> {
        let mut run = two_packages_started(writes);
        let preview = matches!(run.writes, Writes::Off);
        let set = plugin_kept_and_app_dropped();
        let mut effects: Vec<Effect<Failure>> = run.begin(Some(set), others);
        if !preview {
            effects = run.step(Input::Reread {
                others: others.clone(),
            });
        }
        let Some(Effect::ProbeRemovals { probes }) = effects.last() else {
            panic!("the run probes its removal: {:?}", told(&effects));
        };
        let probes: Vec<String> = probes
            .iter()
            .map(|probe| probe.resource.to_string())
            .collect();
        // The undo holds what the entry says the install added beside
        // the package.
        assert_eq!(probes, ["Apt::Absent(app, with = [lib-a, lib-shared])"]);
        step(&mut run, probed(0, found))
    }

    /// A removal is simulated by its probe, and where apt would take a
    /// package the plan still names, or one another set of the machine
    /// holds, the run is refused, and the refusal names the package: an
    /// apply before its ask and before any entry is dropped, and a
    /// preview alike. A removal that takes only what the entry holds is
    /// asked about, with every package in what the ask shows.
    #[test]
    fn a_removal_whose_simulation_takes_a_package_still_named_in_the_tree_or_one_another_set_holds_is_refused_by_the_package_s_name()
     {
        let none = Others::default();
        let infra = Others::of([other_set("infra", &["apt:other"])]);

        // `plugin` needs `app`, and the plan names `plugin`.
        let takes_named = || removable(&["app", "lib-a"], &["plugin", "app", "lib-a"]);
        for writes in [asks(), Writes::Off] {
            assert_eq!(
                app_s_removal_found(writes, &none, takes_named()),
                ["-> end: a removal takes a kept thing: apt:app takes apt:plugin, named at tools"],
            );
        }

        // `other` needs `lib-shared`, which the entry holds, and the set
        // `infra` holds `other`.
        let takes_held = || removable(&["app", "lib-shared"], &["app", "other", "lib-shared"]);
        for writes in [asks(), Writes::Off] {
            assert_eq!(
                app_s_removal_found(writes, &infra, takes_held()),
                ["-> end: a removal takes a kept thing: apt:app takes apt:other, held by infra"],
            );
        }

        // A package an item of the plan wants gone too is not kept:
        // `legacy` goes with `app`, and the removal is asked about.
        let asked = app_s_removal_found(asks(), &none, removable(&["app"], &["legacy", "app"]));
        assert_eq!(
            asked.last().map(String::as_str),
            Some("-> ask, of the removals")
        );

        // Nothing kept is taken: the removal is asked about, and what the
        // ask shows names each package.
        let asked = app_s_removal_found(
            asks(),
            &infra,
            removable(&["app", "lib-a"], &["app", "lib-a"]),
        );
        assert_eq!(
            asked,
            [
                "EpochReady, of the removals: 1 of 1 remove: apt:app Removed",
                "-> ask, of the removals",
            ],
        );
    }

    /// An item that wants a package gone is held to the same in its
    /// epoch: where apt would take a package the plan still names, the
    /// run is refused before the epoch's ask, and nothing of the epoch is
    /// recorded.
    #[test]
    fn an_item_that_wants_a_package_gone_is_refused_where_its_removal_takes_a_package_the_plan_names()
     {
        for writes in [asks(), Writes::Off] {
            let mut run = two_packages_started(writes);
            let _: Vec<Effect<Failure>> = run.begin(Some(Vec::new()), &Others::default());
            run.step(probed(
                2,
                ResourceState::Apt(lusid_resource::apt::AptState::Installed),
            ));
            let found = run.step(probed(4, removable(&["legacy"], &["plugin", "legacy"])));
            assert_eq!(
                told_with_records(&found).last().map(String::as_str),
                Some(
                    "-> end: a removal takes a kept thing: apt:legacy takes apt:plugin, named at tools"
                ),
            );
            assert!(
                !found.iter().any(|effect| matches!(
                    effect,
                    Effect::AskApproval { .. }
                        | Effect::Record { .. }
                        | Effect::RunOperation { .. }
                )),
                "{:?}",
                told_with_records(&found)
            );
        }

        // One that takes its own package alone is asked about as any
        // change is, and its operation is the removal.
        let mut run = two_packages_started(asks());
        let _: Vec<Effect<Failure>> = run.begin(Some(Vec::new()), &Others::default());
        run.step(probed(
            2,
            ResourceState::Apt(lusid_resource::apt::AptState::Installed),
        ));
        let found = step(&mut run, probed(4, removable(&["legacy"], &["legacy"])));
        assert_eq!(found.last().map(String::as_str), Some("-> ask, of epoch 0"));
        let approved: Vec<Effect<Failure>> = run.step(Input::Approved);
        let operations: Vec<String> = approved
            .iter()
            .filter_map(|effect| match effect {
                Effect::RunOperation { operation, .. } => Some(operation.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(operations, ["Apt::Remove(packages = [legacy])"]);
    }

    /// A plan of two items of packages pacman holds, started and not
    /// begun. `tools` is an aur item that wants `plugin` installed, the
    /// atom at 2. `base` is a pacman item that wants `git` installed,
    /// the atom at 4. Both are in the one epoch.
    fn a_pacman_and_an_aur_package_started(writes: Writes) -> Run {
        use lusid_resource::aur::AurResource;
        use lusid_resource::pacman::PacmanResource;

        let plugin = Resource::Aur(AurResource::Present {
            package: "plugin".into(),
        });
        let git = Resource::Pacman(PacmanResource::Present {
            package: "git".into(),
        });
        let item = |id: &str, node: &Resource| PlanTree::Branch {
            meta: PlanMeta {
                id: Some(PlanNodeId::PlanItem {
                    path: id.parse().expect("the test's path is one"),
                    plan_id: PlanId::Path(PathBuf::from("test.lusid")),
                }),
                ..PlanMeta::default()
            },
            children: vec![PlanTree::Leaf {
                meta: PlanMeta::default(),
                node: node.clone(),
            }],
        };
        let tree = atoms(plain_branch(vec![
            item("tools", &plugin),
            item("base", &git),
        ]));
        let (run, _) = Run::start::<Failure>(
            Planned {
                tree,
                epochs: vec![vec![(2, plugin), (4, git)]],
                requires: HashMap::new(),
                forget: BTreeSet::new(),
            },
            None,
            None,
            writes,
            Vec::new(),
            Redactor::empty(),
            Machine::Live,
        );
        run
    }

    /// The removal pacman was read to make of `packages`, which takes
    /// `takes`.
    fn pacman_s_removal(packages: &[&str], takes: &[&str]) -> lusid_resource::pacman::Removal {
        let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        lusid_resource::pacman::Removal {
            packages: owned(packages),
            takes: owned(takes),
        }
    }

    /// The set's entry for a pacman package lusid installs lists the
    /// packages its install adds, as the probe before that install read
    /// them from pacman: the package and those pulled in with it. The
    /// entry for an aur package lists the package alone, since what its
    /// helper installs with it is not read.
    #[test]
    fn the_set_s_entry_for_an_installed_pacman_package_lists_the_packages_its_install_added_and_an_aur_package_s_lists_the_package()
     {
        use lusid_resource::aur::AurState;
        use lusid_resource::pacman::PacmanState;

        let mut run = a_pacman_and_an_aur_package_started(asks());
        let _: Vec<Effect<Failure>> = run.begin(Some(Vec::new()), &Others::default());
        run.step(probed(2, ResourceState::Aur(AurState::NotInstalled)));
        let adds = ["perl", "zlib", "git"].map(str::to_owned);
        run.step(probed(
            4,
            ResourceState::Pacman(PacmanState::NotInstalled {
                adds: adds.to_vec(),
            }),
        ));
        let approved = run.step(Input::Approved);
        let Some(Effect::Record { entries, .. }) = approved.first() else {
            panic!(
                "the yes records the epoch's atoms first: {:?}",
                told_with_records(&approved)
            );
        };
        let added: Vec<(String, &[String])> = entries
            .iter()
            .map(|entry| (entry.key.to_string(), entry.added.as_slice()))
            .collect();
        let alone = ["plugin".to_owned()];
        assert_eq!(
            added,
            [
                ("aur:plugin".to_owned(), &alone[..]),
                ("pacman:git".to_owned(), &adds[..]),
            ]
        );
        assert!(entries.iter().all(|entry| entry.first == MADE));
    }

    /// The removal of the dropped `key`, whose entry holds `added`, in a
    /// run of [`a_pacman_and_an_aur_package_started`] whose machine's
    /// other sets are `others`: the undo the run probes, and what it
    /// does once that probe found `removal`.
    fn a_dropped_package_s_removal_found(
        writes: Writes,
        key: &str,
        others: &Others,
        removal: lusid_resource::pacman::Removal,
    ) -> (String, Vec<String>) {
        use lusid_resource::aur::AurState;
        use lusid_resource::pacman::PacmanState;

        let mut run = a_pacman_and_an_aur_package_started(writes);
        let preview = matches!(run.writes, Writes::Off);
        let dropped = Entry {
            added: ["plugin", "lib-a", "app", "git", "other"]
                .map(str::to_owned)
                .to_vec(),
            ..held(key, "old", MADE)
        };
        let set = vec![held("aur:plugin", "tools", MADE), dropped];
        let mut effects: Vec<Effect<Failure>> = run.begin(Some(set), others);
        if !preview {
            effects = run.step(Input::Reread {
                others: others.clone(),
            });
        }
        let Some(Effect::ProbeRemovals { probes }) = effects.last() else {
            panic!("the run probes its removal: {:?}", told(&effects));
        };
        let [probe] = &probes[..] else {
            panic!("one removal, one probe");
        };
        let undo = probe.resource.to_string();
        let found = match &probe.resource {
            Resource::Pacman(_) => ResourceState::Pacman(PacmanState::Removable(removal)),
            Resource::Aur(_) => ResourceState::Aur(AurState::Removable(removal)),
            other => panic!("the undo of a package pacman holds: {other}"),
        };
        (undo, step(&mut run, probed(0, found)))
    }

    /// pacman holds one package whichever of `pacman` and `aur` an item
    /// names it by, so a removal by either type is held against a key of
    /// both. Of the packages its entry holds, the undo names none that
    /// the plan names or another set holds, by either type's key. And
    /// where pacman was read to take such a package, since it requires
    /// one that goes, the run is refused by that package's key: an apply
    /// before its ask and before any entry is dropped, and a preview
    /// alike. A removal that takes nothing kept is asked about.
    #[test]
    fn a_pacman_or_an_aur_removal_that_takes_a_package_still_named_in_the_tree_or_one_another_set_holds_by_either_type_is_refused_by_the_package_s_name()
     {
        let infra = Others::of([other_set("infra", &["aur:other"])]);
        for (key, undo) in [
            ("pacman:app", "Pacman::Absent(app, with = [lib-a])"),
            ("aur:app", "Aur::Absent(app, with = [lib-a])"),
        ] {
            for writes in [asks(), Writes::Off] {
                // `plugin` requires `app`, and the plan names `plugin`,
                // as an aur item.
                let takes_named = pacman_s_removal(&["app", "lib-a"], &["plugin", "app", "lib-a"]);
                let (probed_undo, refused) =
                    a_dropped_package_s_removal_found(writes, key, &infra, takes_named);
                // `plugin` and `git` are the plan's, and `other` the
                // set `infra`'s: the undo names none of the three.
                assert_eq!(probed_undo, undo);
                assert_eq!(
                    refused,
                    [format!(
                        "-> end: a removal takes a kept thing: {key} takes aur:plugin, named at tools"
                    )],
                );
            }

            // `other` requires `lib-a`, and the set `infra` holds `other`.
            let takes_held = pacman_s_removal(&["app", "lib-a"], &["other", "app", "lib-a"]);
            let (_, refused) = a_dropped_package_s_removal_found(asks(), key, &infra, takes_held);
            assert_eq!(
                refused,
                [format!(
                    "-> end: a removal takes a kept thing: {key} takes aur:other, held by infra"
                )],
            );

            // Nothing kept is taken: the removal is asked about.
            let as_named = pacman_s_removal(&["app", "lib-a"], &["app", "lib-a"]);
            let (_, asked) = a_dropped_package_s_removal_found(asks(), key, &infra, as_named);
            assert_eq!(
                asked,
                [
                    format!("EpochReady, of the removals: 1 of 1 remove: {key} Removed"),
                    "-> ask, of the removals".to_owned(),
                ],
            );
        }
    }

    /// A package the set holds as a pacman item's, and that the plan
    /// names now as an aur item's, is the plan's still: its removal
    /// would take the package the aur item wants, so the run is refused.
    #[test]
    fn a_package_dropped_as_a_pacman_item_s_and_named_as_an_aur_item_s_is_not_removed() {
        let (undo, refused) = a_dropped_package_s_removal_found(
            asks(),
            "pacman:plugin",
            &Others::default(),
            pacman_s_removal(&["plugin"], &["plugin"]),
        );
        assert_eq!(undo, "Pacman::Absent(plugin, with = [lib-a, app, other])");
        assert_eq!(
            refused,
            [
                "-> end: a removal takes a kept thing: pacman:plugin takes aur:plugin, named at tools"
            ],
        );
    }

    /// A set of the machine named `name` that holds each of `keys`, as a
    /// thing lusid made for that description.
    fn other_set(name: &str, keys: &[&str]) -> crate::set::Set {
        crate::set::Set {
            version: crate::set::SET_VERSION,
            name: name.to_owned(),
            plan: "other.lusid".to_owned(),
            entries: keys.iter().map(|key| held(key, "theirs", MADE)).collect(),
        }
    }

    /// A candidate that another set of the machine holds is dropped from
    /// the run's set and reported with that set's name, under any
    /// reading: one lusid made is not this run's to remove, and one
    /// lusid found or changed is listed with the name and not as
    /// forgotten. Where several sets hold it, each is named. One that no
    /// other set holds is this run's to remove, or is forgotten as
    /// before, and a key another set holds that the plan still names is
    /// no candidate. No operation is asked for but that removal's.
    #[test]
    fn a_candidate_another_set_holds_is_dropped_under_any_reading_and_said_with_that_set_s_name_and_one_no_other_set_holds_is_the_run_s_still()
     {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/made-shared", "a/made-shared", MADE),
            held("file:/made-ours", "a/made-ours", MADE),
            held("file:/found-shared", "a/found-shared", FOUND),
            held("file:/found-ours", "a/found-ours", FOUND),
            held("file:/changed-shared", "a/changed-shared", CHANGED),
        ];
        let others = Others::of([
            other_set(
                "infra",
                &["file:/a", "file:/made-shared", "file:/found-shared"],
            ),
            other_set("wormfarm", &["file:/found-shared", "file:/changed-shared"]),
        ]);
        let mut run = two_epochs_started(asks(), &[]);

        let begun: Vec<Effect<Failure>> = run.begin(Some(set.clone()), &others);

        assert_eq!(
            told(&begun)[..2],
            [
                "-> forget: file:/found-ours, file:/made-shared, file:/found-shared, \
                 file:/changed-shared",
                "SetHoldsUnnamed: forgotten [file:/found-ours (a/found-ours)], waiting [], held \
                 by others [file:/made-shared (a/made-shared) by infra, file:/found-shared \
                 (a/found-shared) by infra and wormfarm, file:/changed-shared \
                 (a/changed-shared) by wormfarm], removing [file:/made-ours (a/made-ours)]",
            ],
        );
        let Some(Effect::Forget { entries }) = begun.first() else {
            panic!("the first effect forgets");
        };
        let whole = [&set[4], &set[1], &set[3], &set[5]];
        assert_eq!(entries.iter().collect::<Vec<_>>(), whole);
        let effects = stepped((run, begun), |atom| probed(atom, present()), There::Yes);
        assert_eq!(operated_for(&effects), [["file:/made-ours"]]);
    }

    /// A preview says which keys another set holds, with each set's
    /// name, and asks for no entry to be dropped. A run of a part says
    /// nothing of such a key recorded outside its selection.
    #[test]
    fn a_preview_says_what_another_set_holds_and_asks_for_nothing_and_a_run_of_a_part_passes_over_one_outside_its_selection()
     {
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/b-shared", "b/shared", MADE),
            held("file:/c-shared", "c/shared", FOUND),
        ];
        let others = Others::of([other_set("infra", &["file:/b-shared", "file:/c-shared"])]);

        let mut preview = two_epochs_started(Writes::Off, &[]);
        let begun: Vec<Effect<Failure>> = preview.begin(Some(set.clone()), &others);
        assert_eq!(
            told(&begun),
            [
                "SetHoldsUnnamed: forgotten [], waiting [], held by others [file:/b-shared \
                 (b/shared) by infra, file:/c-shared (c/shared) by infra]",
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                 4 (ResourceStatesNodeStart file:/b)",
            ],
        );

        let mut part = two_epochs_started(asks(), &["b"]);
        let begun: Vec<Effect<Failure>> = part.begin(Some(set), &others);
        assert_eq!(
            told(&begun),
            [
                "-> forget: file:/b-shared",
                "SetHoldsUnnamed: forgotten [], waiting [], held by others [file:/b-shared \
                 (b/shared) by infra]",
                "-> probe, of epoch 0: 4 (ResourceStatesNodeStart file:/b)",
            ],
        );
    }

    /// A package installed ahead of the machine's lock refuses the run
    /// by the package's name, an apply and a preview alike, as the one
    /// effect of the call that holds the machine to its lock: before the
    /// run begins, so before any probe and any operation. A package
    /// behind the lock refuses nothing, and neither does one at it: the
    /// run goes on to begin.
    #[test]
    fn a_package_ahead_of_the_lock_refuses_the_run_by_its_name_before_any_operation() {
        let of = |package: &str, version: &str| (package.to_owned(), version.to_owned());
        let lock: Vec<Held> = [of("curl", "8.14.1-2"), of("libc6", "2.41-12")]
            .into_iter()
            .map(|(package, version)| Held {
                package,
                version,
                arch: "amd64".into(),
            })
            .collect();
        let machine = |packages: &[(String, String)]| -> Vec<Installed> {
            let installed = packages.iter().cloned();
            installed
                .map(|(package, version)| Installed {
                    package,
                    version,
                    arch: "amd64".into(),
                })
                .collect()
        };

        for writes in [asks(), Writes::Off] {
            let mut run = two_epochs_started(writes, &[]);
            let ahead = machine(&[of("curl", "8.15.0-1"), of("libc6", "2.41-9")]);
            let held: Vec<Effect<Failure>> = run.held_to(&lock, &ahead);
            assert_eq!(
                told(&held),
                [
                    "-> end: ahead of the lock: curl (amd64) is installed at 8.15.0-1, and the \
                  lock holds 8.14.1-2"
                ],
            );
            // The run has ended: what is fed after is dropped.
            assert_eq!(step(&mut run, probed(2, present())), Vec::<String>::new());
        }

        for writes in [asks(), Writes::Off] {
            let mut run = two_epochs_started(writes, &[]);
            let behind = machine(&[of("curl", "8.14.1-2"), of("libc6", "2.41-9")]);
            let held: Vec<Effect<Failure>> = run.held_to(&lock, &behind);
            assert_eq!(told(&held), Vec::<String>::new());
            let begun: Vec<Effect<Failure>> = run.begin(Some(Vec::new()), &Others::default());
            assert_eq!(
                told(&begun),
                [
                    "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                  4 (ResourceStatesNodeStart file:/b)"
                ],
            );
        }
    }

    /// A plan of two items in one epoch, started on a live machine: `conf`,
    /// a file at `/a`, and `dotfiles`, a git checkout at `version`. In
    /// the arena the items are 1 and 3 and their atoms 2 and 4. The run
    /// covers the items `names` name, or the whole plan with none.
    fn started_with_a_checkout(version: Option<&str>, names: &[&str], writes: Writes) -> Run {
        let checkout = Resource::Git(lusid_resource::git::GitResource {
            repo: "https://example.com/dotfiles.git".into(),
            path: lusid_operation::operations::file::FilePath::new("/home/me/dotfiles"),
            version: version.map(str::to_owned),
            update: true,
            force: false,
        });
        let PlanTree::Branch { meta, .. } = item("dotfiles", vec![], &[]) else {
            unreachable!("an item is a branch");
        };
        let dotfiles = PlanTree::Branch {
            meta,
            children: vec![PlanTree::Leaf {
                meta: PlanMeta::default(),
                node: checkout.clone(),
            }],
        };
        let tree = atoms(plain_branch(vec![item("conf", vec![], &["/a"]), dotfiles]));
        let epochs = vec![vec![(2, file("/a")), (4, checkout)]];
        let requires = requires(&[]);
        let cover = (!names.is_empty()).then(|| {
            let names: Vec<SelectionName> = names
                .iter()
                .map(|name| name.parse().expect("a name"))
                .collect();
            select(&tree, &requires, &names).expect("each name names an atom")
        });
        let (run, _) = Run::start::<Failure>(
            Planned {
                tree,
                epochs,
                requires,
                forget: BTreeSet::new(),
            },
            cover,
            None,
            writes,
            Vec::new(),
            Redactor::empty(),
            Machine::Live,
        );
        run
    }

    const A_COMMIT: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";

    /// On a locked machine a fetch that is not pinned refuses the run by
    /// its item's name, an apply and a preview alike, as the one effect
    /// of the call that holds the run to what is pinned: before the run
    /// begins, so before any probe and any operation.
    #[test]
    fn a_fetch_that_is_not_pinned_refuses_a_locked_machine_s_run_by_its_item_before_any_probe() {
        for writes in [asks(), Writes::Off] {
            let mut run = started_with_a_checkout(Some("main"), &[], writes);
            let held: Vec<Effect<Failure>> = run.pinned_to(Vec::new());
            assert_eq!(
                told(&held),
                ["-> end: not pinned: fetches [dotfiles in test.lusid \
                     (git:/home/me/dotfiles): its `version`, \"main\", is no commit's full id, \
                     and a branch, a tag or a shortened id can come to name another commit: \
                     name the commit by its full id, 40 hex digits], sources []"],
            );
            // The run has ended: what is fed after is dropped.
            assert_eq!(step(&mut run, probed(2, present())), Vec::<String>::new());
        }
    }

    /// A checkout at a commit's full id refuses nothing, and neither
    /// does one a selection leaves out: the run goes on to begin.
    #[test]
    fn a_pinned_fetch_and_one_the_run_leaves_out_refuse_nothing_on_a_locked_machine() {
        for (version, names) in [(A_COMMIT, &[][..]), ("main", &["conf"][..])] {
            let mut run = started_with_a_checkout(Some(version), names, asks());
            let held: Vec<Effect<Failure>> = run.pinned_to(Vec::new());
            assert_eq!(told(&held), Vec::<String>::new(), "{version}");
            let begun: Vec<Effect<Failure>> = run.begin(Some(Vec::new()), &Others::default());
            assert!(
                told(&begun).iter().any(|line| line.contains("-> probe")),
                "{version}: {:?}",
                told(&begun)
            );
        }
    }

    /// A source of apt's that the lock does not hold refuses the run by
    /// the source's name, with every fetch of the plan pinned.
    #[test]
    fn an_apt_source_the_lock_does_not_hold_refuses_the_run_by_the_source_s_name() {
        for writes in [asks(), Writes::Off] {
            let mut run = started_with_a_checkout(Some(A_COMMIT), &[], writes);
            let not_held = vec![Source {
                uri: "https://apt.example.com/tools".into(),
                suite: "stable".into(),
                snapshot: None,
            }];
            let held: Vec<Effect<Failure>> = run.pinned_to(not_held);
            assert_eq!(
                told(&held),
                ["-> end: not pinned: fetches [], sources [https://apt.example.com/tools stable]"],
            );
        }
    }

    /// What a run handed `set` and `others` begins with, as an apply and
    /// as a preview, which begin alike here: the selection is `names`.
    /// They part in one thing, after everything they say: an apply that
    /// has a removal to make reads its sets again, where a preview goes
    /// on to the removals' probes. The preview's lines are returned.
    fn begun_on(set: &[Entry], others: &Others, names: &[&str]) -> Vec<String> {
        let [apply, preview] = [asks(), Writes::Off].map(|writes| {
            let mut run = two_epochs_started(writes, names);
            let begun: Vec<Effect<Failure>> = run.begin(Some(set.to_vec()), others);
            if matches!(begun.last(), Some(Effect::End(_))) {
                // The run has ended: what is fed after is dropped.
                assert_eq!(step(&mut run, probed(2, present())), Vec::<String>::new());
            }
            told(&begun)
        });
        let rereads = |line: &&String| line.starts_with("-> read the sets again");
        match apply.last().filter(rereads) {
            Some(_) => {
                let said = apply.len() - 1;
                assert_eq!(apply[..said], preview[..said], "the two say the same");
            }
            None => assert_eq!(apply, preview, "a preview is refused as an apply is"),
        }
        preview
    }

    /// Every key the set records as made is a candidate: the run ends as
    /// it begins, an apply and a preview alike, and the ending is its
    /// one effect. So no probe is asked for, and no operation, nothing
    /// is forgotten, though the set holds a dropped key lusid found, and
    /// no key is dropped for another set's sake, though another set
    /// holds one. The made key another set holds counts among them.
    #[test]
    fn a_run_in_which_every_key_the_set_records_as_made_is_a_candidate_is_refused_before_any_probe_with_no_operation_nothing_forgotten_and_no_key_dropped_for_another_set_s_sake()
     {
        let set = [
            held("file:/found-gone", "a/found-gone", FOUND),
            held("file:/made-ours", "a/made-ours", MADE),
            held("file:/found-shared", "a/found-shared", FOUND),
            held("file:/made-shared", "b/made-shared", MADE),
            // The plan names it still, and lusid only found it.
            held("file:/b", "b", FOUND),
        ];
        let others = Others::of([other_set(
            "infra",
            &["file:/found-shared", "file:/made-shared"],
        )]);

        assert_eq!(
            begun_on(&set, &others, &[]),
            ["-> end: every made key dropped: file:/made-ours, file:/made-shared by infra"],
        );

        // One made key alone, which another set holds: the costly case
        // of the reading, refused though nothing would be removed.
        let handed_over = [held("file:/made-shared", "b/made-shared", MADE)];
        assert_eq!(
            begun_on(&handed_over, &others, &[]),
            ["-> end: every made key dropped: file:/made-shared by infra"],
        );
    }

    /// The refusal reads no type's undo: a made file and a made thing of
    /// another type, both dropped, are refused as two files are, and so
    /// is a unit of which lusid made one aspect.
    #[test]
    fn a_set_of_a_made_file_and_a_made_thing_of_another_type_both_dropped_is_refused_the_same_way()
    {
        let started = First::Unit {
            enabling: Did::Found,
            starting: Some(Did::Made),
        };
        let set = [
            held("file:/made", "web/made", MADE),
            held("apt:curl", "tools/curl", MADE),
            held("systemd:web.service", "web/unit", started),
        ];

        assert_eq!(
            begun_on(&set, &Others::default(), &[]),
            ["-> end: every made key dropped: file:/made, apt:curl, systemd:web.service"],
        );
    }

    /// A set that records no key as made refuses nothing, though the
    /// plan stopped naming every key it holds. Neither does one that
    /// keeps a made key the plan still names beside the made keys it
    /// dropped.
    #[test]
    fn a_set_with_no_key_recorded_as_made_and_one_that_keeps_a_made_key_the_plan_still_names_are_not_refused()
     {
        let probes = "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                      4 (ResourceStatesNodeStart file:/b)";
        let none_made = [
            held("file:/found-gone", "a/found-gone", FOUND),
            held("file:/changed-gone", "a/changed-gone", CHANGED),
        ];
        let mut run = two_epochs_started(asks(), &[]);
        let begun: Vec<Effect<Failure>> = run.begin(Some(none_made.to_vec()), &Others::default());
        assert_eq!(
            told(&begun),
            [
                "-> forget: file:/found-gone, file:/changed-gone",
                "SetHoldsUnnamed: forgotten [file:/found-gone (a/found-gone), file:/changed-gone \
                 (a/changed-gone)], waiting []",
                probes,
            ],
        );

        let keeps_one = [
            held("file:/a", "a", MADE),
            held("file:/made-gone", "a/made-gone", MADE),
        ];
        // The dropped one is the run's to remove: a preview lists it and
        // probes it, and an apply reads the sets again first.
        let said = "SetHoldsUnnamed: forgotten [], waiting [], removing [file:/made-gone \
                    (a/made-gone)]";
        let mut preview = two_epochs_started(Writes::Off, &[]);
        let begun: Vec<Effect<Failure>> =
            preview.begin(Some(keeps_one.to_vec()), &Others::default());
        assert_eq!(
            told(&begun),
            [
                said,
                "-> probe, of the removals: 0 (FileUnmade(/made-gone))"
            ]
        );
        let mut apply = two_epochs_started(asks(), &[]);
        let begun: Vec<Effect<Failure>> = apply.begin(Some(keeps_one.to_vec()), &Others::default());
        assert_eq!(
            told(&begun),
            [said, "-> read the sets again, holding: file:/made-gone"]
        );
        // An empty set holds no made key either.
        assert_eq!(begun_on(&[], &Others::default(), &[]), [probes]);
    }

    /// A run of a part has as candidates only the keys under its
    /// selection, and is held against every made key of the set. So it
    /// is refused where those candidates are every made key, and not
    /// where the set holds a made key outside the selection, dropped or
    /// not.
    #[test]
    fn a_run_of_a_part_is_refused_only_where_its_candidates_are_every_made_key_of_the_set() {
        let under_b = [
            held("file:/b-made", "b/made", MADE),
            held("no-such-type:b-tool", "b/tool", MADE),
            held("file:/c-found", "c/found", FOUND),
        ];
        assert_eq!(
            begun_on(&under_b, &Others::default(), &["b"]),
            ["-> end: every made key dropped: file:/b-made, no-such-type:b-tool"],
        );

        // A made key the plan dropped too, recorded outside the
        // selection: the run of the part passes over it, so it is no
        // candidate of this run, and the run goes on. A run of the
        // whole plan reads it, and is refused.
        let mut and_outside = under_b.to_vec();
        and_outside.push(held("file:/c-made", "c/made", MADE));
        assert_eq!(
            begun_on(&and_outside, &Others::default(), &["b"]),
            [
                "SetHoldsUnnamed: forgotten [], waiting [no-such-type:b-tool (b/tool)], removing \
                 [file:/b-made (b/made)]",
                "-> probe, of the removals: 0 (FileUnmade(/b-made))",
            ],
        );
        assert_eq!(
            begun_on(&and_outside, &Others::default(), &[]),
            ["-> end: every made key dropped: file:/b-made, no-such-type:b-tool, file:/c-made"],
        );
    }

    /// A cancel that comes before the run is handed its set ends it as
    /// aborted at the first epoch's probes, which it has not asked for.
    #[test]
    fn a_cancel_before_the_run_is_handed_its_set_ends_it_at_the_first_epoch_s_probes() {
        let mut run = two_epochs_started(asks(), &[]);
        let by = AbortedBy::Signal;
        assert_eq!(
            step(&mut run, Input::Canceled { by }),
            [format!(
                "-> end: aborted at epoch 0, {}: {}",
                AbortedAt::Probes.words(),
                by.words()
            )],
        );
    }

    #[test]
    fn a_run_of_two_epochs_is_stepped_to_its_end_with_its_effects_in_order() {
        let (mut run, opening) = two_epochs();
        assert_eq!(
            told(&opening),
            [
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), 4 (ResourceStatesNodeStart file:/b)"
            ],
        );

        // The probes come back in the other order. Nothing is said until
        // both are in, and then the atoms are taken in the epoch's order.
        assert_eq!(step(&mut run, probed(4, present())), [] as [&str; 0]);
        assert_eq!(
            step(&mut run, probed(2, absent())),
            [
                "ResourceStatesNodeComplete file:/a: Absent",
                "ResourceChangesNode file:/a: a change",
                "OperationsNode file:/a",
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "EpochReady 0: 1 of 2 atoms change, 0 handlers due",
                "-> ask, of epoch 0",
            ],
        );
        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "OperationsApplyEpochAdded 0: epoch 0, Change, 1 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
            ],
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 0.0",
                "-> probe, of epoch 1: 6 (ResourceStatesNodeStart file:/c)",
            ],
        );
        assert_eq!(
            step(&mut run, probed(6, absent())),
            [
                "ResourceStatesNodeComplete file:/c: Absent",
                "ResourceChangesNode file:/c: a change",
                "OperationsNode file:/c",
                "EpochReady 1: 1 of 1 atoms change, 0 handlers due",
                "-> ask, of epoch 1",
            ],
        );
        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "OperationsApplyEpochAdded 1: epoch 1, Change, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "-> end: succeeded, with changes",
            ],
        );
    }

    /// The effect that records an atom in the run's set is
    /// [`Effect::Record`], and it comes in the epoch the atom is applied
    /// in: once that epoch's ask has its yes, and ahead of the epoch's
    /// first operation. It holds every atom of the epoch, one that stands
    /// among them, as found. An epoch whose ask nobody answers records
    /// nothing.
    #[test]
    fn an_apply_records_each_atom_in_its_own_epoch_once_the_epoch_is_approved_and_before_its_first_operation()
     {
        let (mut run, opening) = two_epochs();
        let mut before_the_yes = told_with_records(&opening);
        before_the_yes.extend(told_with_records(&run.step(probed(4, present()))));
        before_the_yes.extend(told_with_records(&run.step(probed(2, absent()))));
        assert_eq!(
            before_the_yes.last().map(String::as_str),
            Some("-> ask, of epoch 0")
        );
        assert!(
            !before_the_yes
                .iter()
                .any(|line| line.starts_with("-> record"))
        );

        assert_eq!(
            told_with_records(&run.step(Input::Approved)),
            [
                r#"-> record, of epoch 0: file:/a {"thing":"made"}, file:/b {"thing":"found"}"#,
                "OperationsApplyEpochAdded 0: epoch 0, Change, 1 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
            ],
        );
        // Nothing of epoch 1 is recorded as epoch 0 ends, nor as it is
        // diffed.
        let mut into_epoch_1 = run.step(Input::OperationDone(Ok(())));
        into_epoch_1.extend(run.step(probed(6, absent())));
        assert_eq!(told(&into_epoch_1), told_with_records(&into_epoch_1));

        let approved = run.step(Input::Approved);
        let Some(Effect::Record {
            resource_epoch: 1,
            entries,
        }) = approved.first()
        else {
            panic!(
                "the yes to epoch 1 records its atoms first: {:?}",
                told_with_records(&approved)
            );
        };
        let key = |key: &str| key.parse::<AtomKey>().expect("the test's key is one");
        assert_eq!(
            entries,
            &[Entry {
                key: key("file:/c"),
                paths: vec!["c".parse().expect("the test's path is one")],
                requires: vec![key("file:/a")],
                sudo: false,
                first: First::Thing(Did::Made),
                // The atom makes a file with nothing in it.
                wrote: Some(lusid_resource::Wrote::bytes(b"")),
                key_file: None,
                added: Vec::new(),
            }]
        );

        // An epoch with nothing to do asks nothing, and is recorded as it
        // is found: each atom as found.
        let (mut run, _) = two_epochs();
        run.step(probed(2, present()));
        assert_eq!(
            told_with_records(&run.step(probed(4, present())))[4..],
            [
                r#"-> record, of epoch 0: file:/a {"thing":"found"}, file:/b {"thing":"found"}"#,
                "-> probe, of epoch 1: 6 (ResourceStatesNodeStart file:/c)",
            ],
        );

        // An ask nobody answers ends the run with its epoch not recorded,
        // and a preview records nothing at all.
        let found = |atom| probed(atom, absent());
        let unanswered = stepped(two_epochs(), found, There::Nobody);
        assert_eq!(told(&unanswered), told_with_records(&unanswered));
        let previewed = stepped_to_its_end(two_epochs_with(Writes::Off), found);
        assert_eq!(told(&previewed), told_with_records(&previewed));
    }

    /// A preview probes every epoch before anything is changed: `/c`, in
    /// epoch 1, is probed with the change to `/a` in epoch 0 not made, and
    /// its change is predicted all the same. Nothing is asked and no
    /// operation is run, and the run ends by sending the change set.
    #[test]
    fn a_preview_is_stepped_to_its_end_and_asks_for_no_approval_and_no_operation() {
        let (mut run, opening) = two_epochs_with(Writes::Off);
        let mut effects = opening;
        effects.extend(run.step(probed(4, present())));
        effects.extend(run.step(probed(2, absent())));
        effects.extend(run.step(probed(6, absent())));

        assert_eq!(
            told(&effects),
            [
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), 4 (ResourceStatesNodeStart file:/b)",
                "ResourceStatesNodeComplete file:/a: Absent",
                "ResourceChangesNode file:/a: a change",
                "OperationsNode file:/a",
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "-> probe, of epoch 1: 6 (ResourceStatesNodeStart file:/c)",
                "ResourceStatesNodeComplete file:/c: Absent",
                "ResourceChangesNode file:/c: a change",
                "OperationsNode file:/c",
                "ChangeSet: file:/a changes; file:/b stands; file:/c changes, after an earlier change",
                "-> end: succeeded, with no change",
            ],
        );
        assert!(
            !effects.iter().any(|effect| matches!(
                effect,
                Effect::RunOperation { .. } | Effect::AskApproval { .. }
            )),
            "a preview asked for an operation or an approval",
        );
    }

    /// The handler of an item fires where an atom of the item would
    /// change, whichever epoch the atom is in, so the change set holds it
    /// with the atoms that fire it. Where no atom of the item would
    /// change, it holds no handler.
    #[test]
    fn a_preview_s_change_set_holds_each_handler_that_would_fire() {
        let (mut run, _) = item_with_a_handler_with(Writes::Off);
        step(&mut run, probed(2, absent()));
        assert_eq!(
            step(&mut run, probed(3, present())),
            [
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "ChangeSet: file:/a changes; file:/b stands, after an earlier change; \
                 conf fires 1 operations for file:/a",
                "-> end: succeeded, with no change",
            ],
        );

        let (mut run, _) = item_with_a_handler_with(Writes::Off);
        step(&mut run, probed(2, present()));
        assert_eq!(
            step(&mut run, probed(3, present()))
                .get(2)
                .map(String::as_str),
            Some("ChangeSet: file:/a stands; file:/b stands"),
        );
    }

    /// The answer of a probe that could not start its program: `sudo`, for
    /// a file under `sudo: true`. A file's type says of it that the atom
    /// cannot be probed yet.
    fn cannot_probe_yet(atom: usize) -> Input<Failure> {
        let spawn = lusid_cmd::CommandError::Spawn {
            command: "sudo -A sh".into(),
            error: std::io::ErrorKind::NotFound.into(),
        };
        let error = ResourceStateError::File(FileStateError::Probe(spawn.into()));
        assert!(error.cannot_probe_yet(), "{error}");
        Input::Probed {
            atom,
            found: Err(error),
        }
    }

    /// The atoms `effects` asks for a probe of, each with whether the
    /// run goes on past a failure of it.
    fn probes_asked(effects: &[Effect<Failure>]) -> Vec<(usize, bool)> {
        let probes = effects.iter().filter_map(|effect| match effect {
            Effect::Probe { probes, .. } => Some(probes),
            _ => None,
        });
        probes
            .flatten()
            .map(|probe| (probe.atom, probe.goes_on_past_a_failure))
            .collect()
    }

    /// The answer of a probe that failed, and whose type does not say
    /// that it cannot be made yet. Its message names the secret `name`.
    fn failed_probe(atom: usize, name: &str) -> Input<Failure> {
        let unreadable =
            ResourceStateError::File(FileStateError::MissingSecret { name: name.into() });
        assert!(!unreadable.cannot_probe_yet());
        Input::Probed {
            atom,
            found: Err(unreadable),
        }
    }

    /// The answer `change_set` holds for the file at `path`.
    fn answer_for<'a>(change_set: &'a ChangeSet, path: &str) -> &'a Answer {
        let key = format!("file:{path}").parse().expect("a key");
        &change_set.answer(&key).expect("an answer").answer
    }

    /// A preview goes on past a probe that fails: `/a`'s. `/b`, probed
    /// beside it, has its answer. `/c` requires `/a`, so no probe is
    /// asked for it, and it is unknown and names `/a` as what it waits
    /// on. The change set marks `/a` as failed with the probe's message,
    /// redacted, and the run ends as failed after it, naming `/a`.
    #[test]
    fn a_preview_goes_on_past_a_failed_probe_marks_its_atom_failed_and_what_requires_it_unknown_answers_for_every_other_atom_and_ends_as_failed()
     {
        let (mut run, opening) = two_epochs_redacting(Writes::Off, redactor_of(&["hunter2"]));
        assert_eq!(probes_asked(&opening), [(2, true), (4, true)]);
        assert_eq!(step(&mut run, failed_probe(2, "hunter2")), [] as [&str; 0]);

        let ended = run.step(probed(4, absent()));

        assert_eq!(probes_asked(&ended), [], "no probe behind a failed one");
        let told = told(&ended);
        let (end, before) = told.split_last().expect("the run ended");
        assert_eq!(
            before.last().map(String::as_str),
            Some(
                "ChangeSet: file:/a has a failed probe; file:/b changes; \
                 file:/c is unknown, after an earlier change"
            ),
        );
        assert!(
            end.starts_with("-> end: a preview's probes failed: file:/a: ")
                && !end.contains("hunter2"),
            "{end}"
        );
        let change_set = change_set_of(&ended);
        let Answer::Failed { error } = answer_for(&change_set, "/a") else {
            panic!("{change_set:?}");
        };
        assert!(!error.is_empty() && !error.contains("hunter2"), "{error}");
        assert_eq!(
            serde_json::to_value(answer_for(&change_set, "/c")).unwrap(),
            serde_json::json!({ "Unknown": { "waits_on": ["file:/a"] } }),
        );
        assert_eq!(
            (change_set.count_failed(), change_set.count_unknown()),
            (1, 1)
        );
    }

    /// What stands behind a failed probe is unknown as far as the chain
    /// goes, and each such atom names what it waits on, the nearest
    /// alone: `/b` waits on `/a`, and `/c` on `/b`. Neither is probed.
    #[test]
    fn every_atom_behind_a_failed_probe_is_unknown_with_no_probe_however_far_back_the_failure_is() {
        let mut run = chain();

        let ended = run.step(failed_probe(2, "key"));

        assert_eq!(probes_asked(&ended), []);
        let change_set = change_set_of(&ended);
        let waits_on = |path| serde_json::to_value(answer_for(&change_set, path)).unwrap();
        assert_eq!(
            waits_on("/b"),
            serde_json::json!({ "Unknown": { "waits_on": ["file:/a"] } }),
        );
        assert_eq!(
            waits_on("/c"),
            serde_json::json!({ "Unknown": { "waits_on": ["file:/b"] } }),
        );
        assert!(matches!(
            ended.last(),
            Some(Effect::End(Ending::ProbesFailed { failed })) if failed.len() == 1
        ));
    }

    /// An unknown atom names the atoms it waits on: the nearest it
    /// requires that would change or are unknown. Where `/b` would not
    /// change it is passed through, and `/c` waits on `/a`. Where `/b` is
    /// unknown itself `/c` waits on it, and `/b` on `/a`.
    #[test]
    fn an_unknown_answer_names_the_atoms_it_waits_on_and_none_that_stands_between() {
        let mut run = chain();
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, present()));
        let ended = run.step(cannot_probe_yet(6));
        assert_eq!(
            serde_json::to_value(answer_for(&change_set_of(&ended), "/c")).unwrap(),
            serde_json::json!({ "Unknown": { "waits_on": ["file:/a"] } }),
        );

        let mut run = chain();
        step(&mut run, probed(2, absent()));
        step(&mut run, cannot_probe_yet(4));
        let ended = run.step(cannot_probe_yet(6));
        assert_eq!(
            serde_json::to_value(answer_for(&change_set_of(&ended), "/c")).unwrap(),
            serde_json::json!({ "Unknown": { "waits_on": ["file:/b"] } }),
        );
    }

    /// `/c` requires `/a`, which would change, and the probe of `/c`
    /// cannot be made yet. So `/c` is unknown: it has no event of its
    /// epoch, and the change set answers for it with no kind.
    #[test]
    fn a_preview_answers_unknown_for_an_atom_that_cannot_be_probed_until_what_it_requires_is_applied()
     {
        let (mut run, _) = two_epochs_with(Writes::Off);
        step(&mut run, probed(4, present()));
        step(&mut run, probed(2, absent()));

        assert_eq!(
            step(&mut run, cannot_probe_yet(6)),
            [
                "ChangeSet: file:/a changes; file:/b stands; file:/c is unknown, after an earlier change",
                "-> end: succeeded, with no change",
            ],
        );
    }

    /// `/c` requires `/a` alone, which stands. `/b` would change, in the
    /// epoch before `/c`, and `/c` does not require it. So nothing that is
    /// still to be applied can put there what the probe of `/c` met
    /// missing, and the probe has failed. So has the probe of an atom that
    /// requires nothing.
    #[test]
    fn a_probe_that_cannot_be_made_has_failed_where_nothing_its_atom_requires_is_still_to_be_applied()
     {
        let (mut run, _) = two_epochs_with(Writes::Off);
        step(&mut run, probed(2, present()));
        step(&mut run, probed(4, absent()));
        let ended = step(&mut run, cannot_probe_yet(6));
        assert_eq!(
            ended[0],
            "ChangeSet: file:/a stands; file:/b changes; \
             file:/c has a failed probe, after an earlier change",
        );
        assert!(
            ended[1].starts_with("-> end: a preview's probes failed: file:/c: "),
            "{ended:?}"
        );

        let (mut run, _) = two_epochs_with(Writes::Off);
        step(&mut run, cannot_probe_yet(2));
        let ended = step(&mut run, probed(4, present()));
        assert!(
            ended.contains(
                &"ChangeSet: file:/a has a failed probe; file:/b stands; file:/c is unknown"
                    .to_owned()
            ),
            "{ended:?}"
        );
    }

    /// Unknown is kept for a probe whose type says it cannot be made yet.
    /// A probe that fails any other way has failed, whatever its atom
    /// requires.
    #[test]
    fn a_probe_that_fails_another_way_has_failed_though_what_its_atom_requires_would_change() {
        let (mut run, _) = two_epochs_with(Writes::Off);
        step(&mut run, probed(4, present()));
        step(&mut run, probed(2, absent()));

        assert_eq!(
            step(&mut run, failed_probe(6, "key"))
                .first()
                .map(String::as_str),
            Some(
                "ChangeSet: file:/a changes; file:/b stands; \
                 file:/c has a failed probe, after an earlier change"
            ),
        );
    }

    /// A preview of three items of one file each, in a chain: `/b` (4)
    /// requires `/a` (2), and `/c` (6) requires `/b`.
    fn chain() -> Run {
        let tree = plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![], &["/c"]),
        ]);
        let epochs = vec![
            vec![(2, file("/a"))],
            vec![(4, file("/b"))],
            vec![(6, file("/c"))],
        ];
        let requires = requires(&[(4, 2), (6, 4)]);
        started(atoms(tree), epochs, requires, None, Writes::Off).0
    }

    /// What an atom requires reaches as far back as the chain does: `/c`
    /// requires `/a` through `/b`. So `/c` is unknown where `/a` would
    /// change, whether `/b` stands or is unknown itself.
    #[test]
    fn an_atom_is_unknown_where_something_it_requires_through_another_atom_is_still_to_be_applied()
    {
        let mut run = chain();
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, present()));
        assert_eq!(
            step(&mut run, cannot_probe_yet(6))
                .first()
                .map(String::as_str),
            Some(
                "ChangeSet: file:/a changes; file:/b stands, after an earlier change; \
                 file:/c is unknown, after an earlier change"
            ),
        );

        let mut run = chain();
        step(&mut run, probed(2, absent()));
        step(&mut run, cannot_probe_yet(4));
        assert_eq!(
            step(&mut run, cannot_probe_yet(6))
                .first()
                .map(String::as_str),
            Some(
                "ChangeSet: file:/a changes; file:/b is unknown, after an earlier change; \
                 file:/c is unknown, after an earlier change"
            ),
        );

        // With `/a` as the plan wants it, nothing in the chain is still
        // to be applied.
        let mut run = chain();
        step(&mut run, probed(2, present()));
        step(&mut run, probed(4, present()));
        assert_eq!(
            step(&mut run, cannot_probe_yet(6))
                .first()
                .map(String::as_str),
            Some("ChangeSet: file:/a stands; file:/b stands; file:/c has a failed probe"),
        );
    }

    /// An apply probes `/c` after the change to `/a` has been made, so
    /// nothing `/c` requires is still to be applied, and a probe that
    /// cannot be made has failed, as it always has.
    #[test]
    fn an_apply_s_probe_that_cannot_be_made_has_failed() {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, present()));
        step(&mut run, Input::Approved);
        let next = run.step(Input::OperationDone(Ok(())));
        assert_eq!(probes_asked(&next), [(6, false)]);

        assert_eq!(
            step(&mut run, cannot_probe_yet(6)),
            ["-> end: the probe of file:/c failed"],
        );
    }

    /// Both atoms of epoch 0 change, by two file operations in one
    /// operation epoch. Each runs for its own atom, so the failure of the
    /// first names `file:/a` alone, and not `file:/b`, whose operation
    /// never started.
    #[test]
    fn a_failed_operation_ends_the_run_as_failed_and_names_its_atoms() {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, absent()));
        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "OperationsApplyEpochAdded 0: epoch 0, Change, 2 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
            ],
        );

        // Neither the second operation nor the probe of epoch 1 is asked
        // for.
        assert_eq!(
            step(&mut run, Input::OperationDone(Err("disk full"))),
            [
                "OperationApplyComplete 0.0: disk full",
                "ResourceApplyFailed file:/a: disk full",
                "-> end: an operation failed for file:/a: disk full",
            ],
        );
    }

    /// The ending hands the failure back as it was: the driver makes the
    /// final event's message of it, through the same function.
    #[test]
    fn a_failed_operation_s_text_is_redacted_in_the_operation_s_end_and_in_each_atom_s_failure() {
        let redactor = redactor_of(&["hunter2hunter2"]);
        let (mut run, _) = two_epochs_redacting(asks(), redactor);
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, absent()));
        step(&mut run, Input::Approved);

        assert_eq!(
            step(
                &mut run,
                Input::OperationDone(Err("login ci:hunter2hunter2 refused")),
            ),
            [
                "OperationApplyComplete 0.0: login ci:<redacted> refused",
                "ResourceApplyFailed file:/a: login ci:<redacted> refused",
                "-> end: an operation failed for file:/a: login ci:hunter2hunter2 refused",
            ],
        );
    }

    #[test]
    fn a_failed_probe_ends_the_run_as_failed_and_names_its_atom() {
        let (mut run, _) = two_epochs();
        let unreadable = ResourceStateError::File(FileStateError::MissingSecret {
            name: "key".to_string(),
        });
        let failed = Input::Probed {
            atom: 4,
            found: Err(unreadable),
        };
        assert_eq!(
            step(&mut run, failed),
            ["-> end: the probe of file:/b failed"]
        );
        // The probe that was still out comes back to a run that has ended.
        assert_eq!(step(&mut run, probed(2, absent())), [] as [&str; 0]);
    }

    /// A cancel in the middle of an epoch. The driver lets the operation
    /// that is out run to its end and feeds that first, then feeds the
    /// cancel in place of the next operation, which never starts: so
    /// every operation that started has its end, and the ending says
    /// which one the run stopped before.
    #[test]
    fn a_cancel_between_two_operations_of_an_epoch_ends_the_run_as_aborted_before_the_second() {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, absent()));
        assert_eq!(
            step(&mut run, Input::Approved).last().map(String::as_str),
            Some("-> run 0.0"),
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 0.0",
                "OperationApplyStart 0.1",
                "-> run 0.1",
            ],
        );

        assert_eq!(
            step(
                &mut run,
                Input::Canceled {
                    by: AbortedBy::Cancel
                }
            ),
            ["-> end: aborted at epoch 0, before its operation 0.1: it was canceled"],
        );
        // Nothing is asked for after the end, whatever is fed.
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [] as [&str; 0],
        );
    }

    /// The start of an operation is the effect's own, which the driver
    /// writes as it starts the operation: a cancel fed in place of the
    /// operation leaves no start in the stream.
    #[test]
    fn an_operation_s_start_is_written_with_the_operation_and_no_sooner() {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, present()));
        let asked = run.step(Input::<Failure>::Approved);
        assert!(
            !asked.iter().any(|effect| matches!(
                effect,
                Effect::Emit(AppUpdate::OperationApplyStart { .. })
            )),
            "the start is no event of its own",
        );
        assert!(matches!(
            asked.last(),
            Some(Effect::RunOperation {
                index: (0, 0),
                started: AppUpdate::OperationApplyStart { index: (0, 0) },
                ..
            })
        ));
    }

    #[test]
    fn a_cancel_while_probes_are_out_ends_the_run_and_asks_for_nothing_more() {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));

        assert_eq!(
            step(
                &mut run,
                Input::Canceled {
                    by: AbortedBy::Signal
                }
            ),
            ["-> end: aborted at epoch 0, before its probes: a signal told its worker to stop"],
        );
        // A probe that was still out comes back to a run that has ended:
        // nothing is diffed, asked or run for it.
        assert_eq!(step(&mut run, probed(4, absent())), [] as [&str; 0]);
    }

    /// A no to the ask, and a cancel that comes while the ask stands:
    /// each ends the run before any operation of the epoch, and the
    /// ending says which it was.
    #[test]
    fn a_cancel_at_the_ask_ends_the_run_before_the_epoch_s_operations_and_says_what_stopped_it() {
        for (by, said) in [
            (AbortedBy::No, "a front end said no"),
            (
                AbortedBy::NotAnAnswer,
                "a front end wrote a line that is no answer",
            ),
            (AbortedBy::Cancel, "it was canceled"),
        ] {
            let (mut run, _) = two_epochs();
            step(&mut run, probed(2, absent()));
            assert_eq!(
                step(&mut run, probed(4, present()))
                    .last()
                    .map(String::as_str),
                Some("-> ask, of epoch 0"),
            );

            assert_eq!(
                step(&mut run, Input::Canceled { by }),
                [format!("-> end: aborted at epoch 0, at its ask: {said}")],
            );
        }
    }

    /// One item with a handler and two atoms, `/a` (2) in epoch 0 and `/b`
    /// (3) in epoch 1.
    fn item_with_a_handler() -> (Run, Vec<Effect<Failure>>) {
        item_with_a_handler_with(asks())
    }

    /// [`item_with_a_handler`], as an apply or as a preview.
    fn item_with_a_handler_with(writes: Writes) -> (Run, Vec<Effect<Failure>>) {
        let tree = plain_branch(vec![item("conf", vec![handler_op()], &["/a", "/b"])]);
        let epochs = vec![vec![(2, file("/a"))], vec![(3, file("/b"))]];
        started(atoms(tree), epochs, requires(&[(3, 2)]), None, writes)
    }

    #[test]
    fn a_handler_fires_once_after_its_item_s_last_atom_and_only_on_a_change() {
        // Both atoms change. Epoch 0 ends with no handler fired, though an
        // atom of the item has changed: the item's last atom is in epoch 1.
        let (mut run, _) = item_with_a_handler();
        assert_eq!(
            step(&mut run, probed(2, absent())),
            [
                "ResourceStatesNodeComplete file:/a: Absent",
                "ResourceChangesNode file:/a: a change",
                "OperationsNode file:/a",
                "EpochReady 0: 1 of 1 atoms change, 0 handlers due",
                "-> ask, of epoch 0",
            ],
        );
        step(&mut run, Input::Approved);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 0.0",
                "-> probe, of epoch 1: 3 (ResourceStatesNodeStart file:/b)",
            ],
        );

        // In epoch 1 the handler is due. It runs once, after the epoch's
        // own change.
        assert_eq!(
            step(&mut run, probed(3, absent())),
            [
                "ResourceStatesNodeComplete file:/b: Absent",
                "ResourceChangesNode file:/b: a change",
                "OperationsNode file:/b",
                "EpochReady 1: 1 of 1 atoms change, 1 handlers due",
                "-> ask, of epoch 1",
            ],
        );
        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "OperationsApplyEpochAdded 1: epoch 1, Change, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "OperationsApplyEpochAdded 2: epoch 1, OnChange, 1 operations",
                "OperationApplyStart 2.0",
                "-> run 2.0",
            ],
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 2.0",
                "HandlersSettled conf",
                "-> end: succeeded, with changes",
            ],
        );

        // Neither atom changes: no epoch asks, and the handler never
        // fires.
        let (mut run, _) = item_with_a_handler();
        assert_eq!(
            step(&mut run, probed(2, present())),
            [
                "ResourceStatesNodeComplete file:/a: Present",
                "ResourceChangesNode file:/a: no change",
                "-> probe, of epoch 1: 3 (ResourceStatesNodeStart file:/b)",
            ],
        );
        assert_eq!(
            step(&mut run, probed(3, present())),
            [
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "-> end: succeeded, with no change",
            ],
        );
    }

    /// The items whose handlers a run that wrote `effects` leaves owed,
    /// each by its path: each it said is owed, less each it said is
    /// settled. This is the fold a reader of the stream makes
    /// (`AppView::owed`).
    fn leaves_owed(effects: &[Effect<Failure>]) -> Vec<String> {
        let mut owed: Vec<String> = Vec::new();
        for effect in effects {
            match effect {
                Effect::Emit(AppUpdate::HandlersOwed { items }) => {
                    owed.extend(items.iter().map(PlanPath::to_string));
                }
                Effect::Emit(AppUpdate::HandlersSettled { items }) => {
                    owed.retain(|held| !items.iter().any(|item| item.to_string() == *held));
                }
                _ => {}
            }
        }
        owed
    }

    /// [`item_with_a_handler`], stepped to where the change of `/a` is
    /// made in epoch 0 and the probe of `/b` is out in epoch 1, where the
    /// handler of `conf` is due: the run stands between a change and the
    /// handler it fires. With it, every effect so far.
    fn between_a_change_and_its_handler() -> (Run, Vec<Effect<Failure>>) {
        let (mut run, mut effects) = item_with_a_handler();
        effects.extend(run.step(probed(2, absent())));
        effects.extend(run.step(Input::Approved));
        effects.extend(run.step(Input::OperationDone(Ok(()))));
        (run, effects)
    }

    /// A handler is owed from the start of the change phase that holds a
    /// change which fires it: the item is named ahead of the change's
    /// first operation, and once, though a later epoch changes another
    /// atom of it. A cancel between the change and the handler leaves it
    /// owed.
    #[test]
    fn a_run_canceled_between_a_change_and_its_handler_leaves_the_handler_owed_by_its_item_s_path()
    {
        let (mut run, mut effects) = item_with_a_handler();
        effects.extend(run.step(probed(2, absent())));
        assert_eq!(
            leaves_owed(&effects),
            [] as [&str; 0],
            "nothing is approved"
        );
        let approved = run.step(Input::Approved);
        assert_eq!(
            told(&approved),
            [
                "HandlersOwed conf",
                "OperationsApplyEpochAdded 0: epoch 0, Change, 1 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
            ],
        );
        effects.extend(approved);
        effects.extend(run.step(Input::OperationDone(Ok(()))));
        effects.extend(run.step(Input::Canceled {
            by: AbortedBy::Cancel,
        }));
        assert!(matches!(
            effects.last(),
            Some(Effect::End(Ending::Aborted { .. }))
        ));
        assert_eq!(leaves_owed(&effects), ["conf"]);

        // A cancel fed in place of the change's own operation leaves it
        // owed too: the phase had begun.
        let (mut run, mut effects) = item_with_a_handler();
        effects.extend(run.step(probed(2, absent())));
        effects.extend(run.step(Input::Approved));
        effects.extend(run.step(Input::Canceled {
            by: AbortedBy::Signal,
        }));
        assert_eq!(leaves_owed(&effects), ["conf"]);

        // A no at the ask of the epoch that holds the change leaves
        // nothing owed: no change phase began.
        let (mut run, mut effects) = item_with_a_handler();
        effects.extend(run.step(probed(2, absent())));
        effects.extend(run.step(Input::Canceled { by: AbortedBy::No }));
        assert_eq!(leaves_owed(&effects), [] as [&str; 0]);
    }

    /// A failed operation ends the run, and the handler stays owed:
    /// whether the operation is the change's own, or the handler's.
    #[test]
    fn a_handler_stays_owed_where_the_change_s_operation_or_its_own_fails() {
        let (mut run, mut effects) = item_with_a_handler();
        effects.extend(run.step(probed(2, absent())));
        effects.extend(run.step(Input::Approved));
        effects.extend(run.step(Input::OperationDone(Err("disk full"))));
        assert!(matches!(
            effects.last(),
            Some(Effect::End(Ending::OperationFailed { .. }))
        ));
        assert_eq!(leaves_owed(&effects), ["conf"]);

        let (mut run, mut effects) = between_a_change_and_its_handler();
        effects.extend(run.step(probed(3, present())));
        let fires = run.step(Input::Approved);
        assert_eq!(commands(&fires), ["true"]);
        effects.extend(fires);
        let failed = run.step(Input::OperationDone(Err("no such unit")));
        assert_eq!(
            told(&failed),
            [
                "OperationApplyComplete 1.0: no such unit",
                "ResourceApplyFailed file:/a: no such unit",
                "-> end: an operation failed for file:/a: no such unit",
            ],
        );
        effects.extend(failed);
        assert_eq!(leaves_owed(&effects), ["conf"]);
    }

    /// The handler is due in a later epoch than its change, and that
    /// epoch's ask finds nobody: the run needs approval, and the handler
    /// is owed since the earlier epoch's change phase began.
    #[test]
    fn an_ask_nobody_answers_in_a_later_epoch_than_the_change_leaves_the_handler_owed() {
        let (mut run, mut effects) = between_a_change_and_its_handler();
        effects.extend(run.step(probed(3, present())));
        assert!(matches!(
            effects.last(),
            Some(Effect::AskApproval {
                resource_epoch: 1,
                ..
            })
        ));
        effects.extend(run.step(Input::Unanswered));
        assert!(matches!(
            effects.last(),
            Some(Effect::End(Ending::NeedsApproval { .. }))
        ));
        assert_eq!(leaves_owed(&effects), ["conf"]);
    }

    /// An item's two handlers are two operations. The item is settled
    /// after the second and not the first, so a run stopped between them
    /// leaves it owed, and a run that fired both leaves nothing owed.
    #[test]
    fn an_item_is_settled_once_every_operation_that_ran_for_it_has_ended_well() {
        let handlers = vec![shell_op("reload one"), shell_op("reload two")];
        let tree = plain_branch(vec![item("conf", handlers, &["/a"])]);
        let (mut run, mut effects) = started(
            atoms(tree),
            vec![vec![(2, file("/a"))]],
            requires(&[]),
            None,
            asks(),
        );
        effects.extend(run.step(probed(2, absent())));
        effects.extend(run.step(Input::Approved));
        effects.extend(run.step(Input::OperationDone(Ok(()))));
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "OperationApplyStart 1.1",
                "-> run 1.1",
            ],
        );
        assert_eq!(leaves_owed(&effects), ["conf"]);
        let ended = run.step(Input::OperationDone(Ok(())));
        assert_eq!(
            told(&ended),
            [
                "OperationApplyComplete 1.1",
                "HandlersSettled conf",
                "-> end: succeeded, with changes",
            ],
        );
        effects.extend(ended);
        assert_eq!(leaves_owed(&effects), [] as [&str; 0]);
    }

    /// Two items with a handler each, of two commands. The first ends
    /// well and its item is settled there. The second fails, and its item
    /// alone stays owed.
    #[test]
    fn a_handler_that_fails_leaves_its_own_item_owed_and_not_one_whose_handler_ended_well() {
        let tree = plain_branch(vec![
            item("one", vec![shell_op("reload one")], &["/a"]),
            item("two", vec![shell_op("reload two")], &["/b"]),
        ]);
        let epochs = vec![vec![(2, file("/a")), (4, file("/b"))]];
        let (mut run, mut effects) = started(atoms(tree), epochs, requires(&[]), None, asks());
        effects.extend(run.step(probed(2, absent())));
        effects.extend(run.step(probed(4, absent())));
        effects.extend(run.step(Input::Approved));
        effects.extend(run.step(Input::OperationDone(Ok(()))));
        effects.extend(run.step(Input::OperationDone(Ok(()))));
        let first = run.step(Input::OperationDone(Ok(())));
        assert_eq!(
            told(&first),
            [
                "OperationApplyComplete 1.0",
                "HandlersSettled one",
                "OperationApplyStart 1.1",
                "-> run 1.1",
            ],
        );
        effects.extend(first);
        effects.extend(run.step(Input::OperationDone(Err("no such unit"))));
        assert_eq!(leaves_owed(&effects), ["two"]);
    }

    /// The run that left what a test's run carries in.
    const LEFT_BY: &str = "20261206-023643-123-apply";

    /// What a run is handed as carried in: each of `items`, by its path,
    /// as left by [`LEFT_BY`].
    fn carried(items: &[&str]) -> Vec<Carried> {
        items
            .iter()
            .map(|item| Carried {
                item: item.parse().expect("the test's path is one"),
                run: LEFT_BY.parse().expect("a run's name"),
            })
            .collect()
    }

    /// [`item_with_a_handler`], as an apply that asks and that carried in
    /// the handler of `conf`.
    fn item_with_a_handler_carried_in() -> (Run, Vec<Effect<Failure>>) {
        let tree = plain_branch(vec![item("conf", vec![handler_op()], &["/a", "/b"])]);
        let epochs = vec![vec![(2, file("/a"))], vec![(3, file("/b"))]];
        begun(
            Planned {
                tree: atoms(tree),
                epochs,
                requires: requires(&[(3, 2)]),
                forget: BTreeSet::new(),
            },
            None,
            Writes::Asked,
            carried(&["conf"]),
            Redactor::empty(),
            Machine::Live,
        )
    }

    /// The atoms `effects` ask an operation for, each operation's in the
    /// tree's order.
    fn operated_for(effects: &[Effect<Failure>]) -> Vec<Vec<String>> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::RunOperation { atoms, .. } => {
                    Some(atoms.iter().map(ToString::to_string).collect())
                }
                _ => None,
            })
            .collect()
    }

    /// A handler the run carried in fires though no atom of its item
    /// changes: in the on-change phase of the item's last epoch, behind
    /// that epoch's ask, which shows it as owed with the run that left it.
    /// Its operation runs for the atoms of the item the run covers. The
    /// run says the item is settled, never that it came to be owed, and
    /// ends as one that had changes.
    #[test]
    fn a_handler_carried_in_fires_in_its_item_s_last_epoch_with_no_change_behind_an_ask_that_shows_it_as_owed()
     {
        let (mut run, opening) = item_with_a_handler_carried_in();
        assert_eq!(
            told(&opening),
            ["-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a)"],
        );
        // The item's last atom is in epoch 1, so epoch 0 has nothing due
        // and asks nothing.
        assert_eq!(
            step(&mut run, probed(2, present())),
            [
                "ResourceStatesNodeComplete file:/a: Present",
                "ResourceChangesNode file:/a: no change",
                "-> probe, of epoch 1: 3 (ResourceStatesNodeStart file:/b)",
            ],
        );
        let asks = run.step(probed(3, present()));
        assert_eq!(
            told(&asks),
            [
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "EpochReady 1: 0 of 1 atoms change, 1 handlers due, 1 owed",
                "-> ask, of epoch 1",
            ],
        );
        let shown = &asked(&asks).handlers[0];
        assert_eq!(shown.item.to_string(), "conf");
        assert_eq!(
            shown.owed.as_ref().map(ToString::to_string).as_deref(),
            Some(LEFT_BY)
        );
        assert_eq!(
            shown
                .atoms
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["file:/a", "file:/b"],
        );

        let approved = run.step(Input::Approved);
        assert_eq!(
            told(&approved),
            [
                "OperationsApplyEpochAdded 0: epoch 1, OnChange, 1 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
            ],
        );
        assert_eq!(operated_for(&approved), [["file:/a", "file:/b"]]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 0.0",
                "HandlersSettled conf",
                "-> end: succeeded, with changes",
            ],
        );
    }

    /// A no at the ask that shows a handler carried in, an ask nobody
    /// answers and a handler that fails again each end the run with no
    /// word that the item is settled: it stays owed. A failure's ending
    /// names the atoms the handler ran for, and no event says of one that
    /// its apply failed: none of them changed.
    #[test]
    fn a_handler_carried_in_stays_owed_where_its_ask_gets_no_yes_or_its_operation_fails() {
        let at_its_ask = || {
            let (mut run, _) = item_with_a_handler_carried_in();
            step(&mut run, probed(2, present()));
            step(&mut run, probed(3, present()));
            run
        };
        let by = AbortedBy::No;
        assert_eq!(
            step(&mut at_its_ask(), Input::Canceled { by }),
            ["-> end: aborted at epoch 1, at its ask: a front end said no"],
        );
        assert_eq!(
            step(&mut at_its_ask(), Input::Unanswered),
            ["-> end: needs approval of epoch 1, with 0 differences"],
        );

        let mut run = at_its_ask();
        step(&mut run, Input::Approved);
        assert_eq!(
            step(&mut run, Input::OperationDone(Err("no such unit"))),
            [
                "OperationApplyComplete 0.0: no such unit",
                "-> end: an operation failed for file:/a, file:/b: no such unit",
            ],
        );
    }

    /// Where an atom of the item changes in this run too, the handler
    /// fires once, for the atom that changed, and its ask shows it as
    /// owed. The item was owed already, so the run does not say that it
    /// came to be.
    #[test]
    fn a_handler_carried_in_fires_once_with_what_this_run_s_own_change_fires() {
        let (mut run, _) = item_with_a_handler_carried_in();
        run.step(probed(2, present()));
        let asks = run.step(probed(3, absent()));
        assert_eq!(
            told(&asks)[3..],
            [
                "EpochReady 1: 1 of 1 atoms change, 1 handlers due, 1 owed",
                "-> ask, of epoch 1",
            ],
        );

        let mut effects = run.step(Input::Approved);
        effects.extend(run.step(Input::OperationDone(Ok(()))));
        effects.extend(run.step(Input::OperationDone(Ok(()))));
        assert_eq!(operated_for(&effects), [["file:/b"], ["file:/b"]]);
        let said: Vec<String> = told(&effects)
            .into_iter()
            .filter(|line| line.starts_with("Handlers") || line.starts_with("-> end"))
            .collect();
        assert_eq!(
            said,
            ["HandlersSettled conf", "-> end: succeeded, with changes"]
        );
    }

    /// An item the plan, read whole, gives no handlers to fire is dropped,
    /// and the run says so with why, before its first probe: the item is
    /// gone, has no `on_change` now, or has no atom. Nothing is asked and
    /// nothing runs for it.
    #[test]
    fn what_is_carried_in_for_an_item_the_plan_gives_no_handlers_to_fire_is_dropped_and_said() {
        let tree = plain_branch(vec![
            item("plain", vec![], &["/a"]),
            item("empty", vec![handler_op()], &[]),
        ]);
        let epochs = vec![vec![(2, file("/a"))]];
        let (mut run, opening) = begun(
            Planned {
                tree: atoms(tree),
                epochs,
                requires: requires(&[]),
                forget: BTreeSet::new(),
            },
            None,
            Writes::Asked,
            carried(&["gone", "plain", "empty"]),
            Redactor::empty(),
            Machine::Live,
        );

        assert_eq!(
            told(&opening),
            [
                "HandlersDropped gone (ItemGone), plain (NoOnChange), empty (NoAtom)",
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a)",
            ],
        );
        assert_eq!(
            step(&mut run, probed(2, present())),
            [
                "ResourceStatesNodeComplete file:/a: Present",
                "ResourceChangesNode file:/a: no change",
                "-> end: succeeded, with no change",
            ],
        );
    }

    /// A run whose selection covers a part of the item's atoms fires the
    /// handler it carried in for those alone, in the last epoch that holds
    /// one of them, and names no atom it leaves out.
    #[test]
    fn a_handler_carried_in_runs_for_the_atoms_of_its_item_that_a_selection_covers() {
        let tree = atoms(plain_branch(vec![item(
            "conf",
            vec![handler_op()],
            &["/a", "/b"],
        )]));
        let requires = requires(&[(3, 2)]);
        let names = ["file:/a".parse().expect("the test's name is one")];
        let cover = select(&tree, &requires, &names).expect("the name names an atom");
        let epochs = vec![vec![(2, file("/a"))], vec![(3, file("/b"))]];
        let run = begun(
            Planned {
                tree,
                epochs,
                requires,
                forget: BTreeSet::new(),
            },
            Some(cover),
            Writes::Asked,
            carried(&["conf"]),
            Redactor::empty(),
            Machine::Live,
        );

        let effects = stepped(run, |atom| probed(atom, present()), There::Yes);

        assert_eq!(operated_for(&effects), [["file:/a"]]);
        let said: Vec<String> = told(&effects)
            .into_iter()
            .filter(|line| line.starts_with("EpochReady") || line.starts_with("Handlers"))
            .collect();
        assert_eq!(
            said,
            [
                "EpochReady 0: 0 of 1 atoms change, 1 handlers due, 1 owed",
                "HandlersSettled conf",
            ],
        );
    }

    /// A run whose selection covers no atom of the item carries its
    /// handler on: nothing is said of it, nothing is asked and nothing
    /// runs, so the item stays owed as it was carried in.
    #[test]
    fn a_run_whose_selection_covers_no_atom_of_the_item_carries_its_handler_on() {
        let epochs = vec![
            vec![(2, file("/a")), (4, file("/b"))],
            vec![(6, file("/c"))],
        ];
        let run = begun(
            Planned {
                tree: handlers_tree(),
                epochs,
                requires: requires(&[(6, 2)]),
                forget: BTreeSet::new(),
            },
            Some(part_of_two_epochs(&["b"])),
            Writes::Asked,
            carried(&["a"]),
            Redactor::empty(),
            Machine::Live,
        );

        let effects = stepped_to_its_end(run, |atom| probed(atom, present()));

        let said: Vec<String> = told(&effects)
            .into_iter()
            .filter(|line| !line.starts_with("Resource"))
            .collect();
        assert_eq!(
            said,
            [
                "RunCovers: file:/b",
                "-> probe, of epoch 0: 4 (ResourceStatesNodeStart file:/b)",
                "-> end: succeeded, with no change",
            ],
        );
    }

    /// The item `conf`, with a handler and the file `/a`, and the item
    /// `c`, whose file `/c` requires `/a` and so is in the epoch after.
    /// In the arena `/a` is 2 and `/c` is 4.
    fn conf_then_c_tree() -> PlanTree<Atom> {
        atoms(plain_branch(vec![
            item("conf", vec![handler_op()], &["/a"]),
            item("c", vec![], &["/c"]),
        ]))
    }

    /// A run of [`conf_then_c_tree`], handed `owed`.
    fn conf_then_c(writes: Writes, owed: &[&str]) -> (Run, Vec<Effect<Failure>>) {
        begun(
            Planned {
                tree: conf_then_c_tree(),
                epochs: vec![vec![(2, file("/a"))], vec![(4, file("/c"))]],
                requires: requires(&[(4, 2)]),
                forget: BTreeSet::new(),
            },
            None,
            writes,
            carried(owed),
            Redactor::empty(),
            Machine::Live,
        )
    }

    /// The change set of a preview of [`conf_then_c`] that finds each
    /// file there, handed `owed`.
    fn conf_then_c_previewed(owed: &[&str]) -> ChangeSet {
        let preview = conf_then_c(Writes::Off, owed);
        change_set_of(&stepped_to_its_end(preview, |atom| probed(atom, present())))
    }

    /// [`conf_then_c`], as an apply held to `change_set`.
    fn conf_then_c_held_to(change_set: &ChangeSet, owed: &[&str]) -> (Run, Vec<Effect<Failure>>) {
        let approved = Approved::of(change_set, &conf_then_c_tree(), None, None)
            .expect("the change set is of this plan");
        conf_then_c(held_to(approved), owed)
    }

    /// What `effects` say of handlers, the operations they ask for and
    /// how the run ended.
    fn handlers_and_end(effects: &[Effect<Failure>]) -> Vec<String> {
        let said = told(effects).into_iter();
        said.filter(|line| {
            ["Handlers", "-> run", "-> end"]
                .iter()
                .any(|start| line.starts_with(start))
        })
        .collect()
    }

    /// A preview handed a handler as owed holds it in its change set,
    /// marked as owed, for the atoms of its item, though none would
    /// change. It would fire in the item's last epoch, so an atom of a
    /// later epoch is answered as a prediction. A preview carries nothing:
    /// it drops no item the plan no longer holds, and says nothing of one.
    #[test]
    fn a_preview_holds_an_owed_handler_in_its_change_set_as_owed_and_what_follows_it_is_a_prediction()
     {
        let preview = conf_then_c(Writes::Off, &["conf", "gone"]);

        let effects = stepped_to_its_end(preview, |atom| probed(atom, present()));

        let said = told(&effects);
        assert!(
            !said.iter().any(|line| line.starts_with("Handlers")),
            "{said:?}"
        );
        assert_eq!(
            said[said.len() - 2..],
            [
                "ChangeSet: file:/a stands; file:/c stands, after an earlier change; \
                 conf fires 1 operations for file:/a, as owed",
                "-> end: succeeded, with no change",
            ],
        );
        let change_set = change_set_of(&effects);
        let owed = change_set.handlers()[0].owed.as_ref();
        assert_eq!(owed.map(ToString::to_string).as_deref(), Some(LEFT_BY));
        // With nothing owed the same machine gives another change set.
        assert_ne!(
            change_set.digest(),
            conf_then_c_previewed(&[]).digest(),
            "the digest covers the mark"
        );
    }

    /// An apply held to a change set that holds a handler as owed fires
    /// it where the run carried it in, with nothing asked and no atom
    /// changed, says the item is settled and ends as one that had changes.
    #[test]
    fn an_apply_held_to_a_change_set_fires_the_handler_it_holds_as_owed() {
        let held = conf_then_c_held_to(&conf_then_c_previewed(&["conf"]), &["conf"]);

        let effects = stepped_to_its_end(held, |atom| probed(atom, present()));

        assert_eq!(operated_for(&effects), [["file:/a"]]);
        assert_eq!(
            handlers_and_end(&effects),
            [
                "-> run 0.0",
                "HandlersSettled conf",
                "-> end: succeeded, with changes"
            ],
        );
    }

    /// Where the change set does not hold the handler as owed, no approval
    /// covers it: the run fires nothing for it, says nothing of it, and
    /// goes on to its end as approved. And a mark of a handler the run did
    /// not carry in, as one a run in between settled, fires nothing.
    #[test]
    fn an_apply_held_to_a_change_set_fires_no_owed_handler_the_change_set_does_not_hold_so_and_none_it_did_not_carry_in()
     {
        let not_held = conf_then_c_held_to(&conf_then_c_previewed(&[]), &["conf"]);
        let not_carried = conf_then_c_held_to(&conf_then_c_previewed(&["conf"]), &[]);

        for run in [not_held, not_carried] {
            let effects = stepped_to_its_end(run, |atom| probed(atom, present()));
            assert_eq!(
                handlers_and_end(&effects),
                ["-> end: succeeded, with no change"]
            );
        }
    }

    /// The mark approves the item's handlers whole, whichever atoms fire
    /// them. Here the preview held them for `/b`, whose change it
    /// predicted. The apply finds `/b` as wanted, so no atom of the item
    /// changes, and the handlers run for each atom of the item, `/a`
    /// among them, with nothing asked.
    #[test]
    fn the_mark_of_an_owed_handler_approves_it_for_atoms_the_change_set_does_not_list() {
        // In the arena `/x` is 2, `/a` is 4 and `/b` is 5, and `/b`
        // requires `/x`.
        let tree = || {
            atoms(plain_branch(vec![
                item("x", vec![], &["/x"]),
                item("conf", vec![handler_op()], &["/a", "/b"]),
            ]))
        };
        let start = |writes| {
            begun(
                Planned {
                    tree: tree(),
                    epochs: vec![
                        vec![(2, file("/x")), (4, file("/a"))],
                        vec![(5, file("/b"))],
                    ],
                    requires: requires(&[(5, 2)]),
                    forget: BTreeSet::new(),
                },
                None,
                writes,
                carried(&["conf"]),
                Redactor::empty(),
                Machine::Live,
            )
        };
        let previewed = |atom| probed(atom, if atom == 4 { present() } else { absent() });
        let change_set = change_set_of(&stepped_to_its_end(start(Writes::Off), previewed));
        let held = &change_set.handlers()[0];
        assert_eq!(
            (held.atoms.len(), held.atoms[0].to_string().as_str()),
            (1, "file:/b")
        );

        let approved = Approved::of(&change_set, &tree(), None, None).expect("of this plan");
        let applied = |atom| probed(atom, if atom == 2 { absent() } else { present() });
        let effects = stepped_to_its_end(start(held_to(approved)), applied);

        assert_eq!(
            operated_for(&effects),
            [vec!["file:/x"], vec!["file:/a", "file:/b"]]
        );
        assert_eq!(
            handlers_and_end(&effects).last().map(String::as_str),
            Some("-> end: succeeded, with changes")
        );
    }

    /// Two items whose handlers are written alike fire one operation
    /// between them. It counts for each: its end settles both.
    #[test]
    fn an_operation_merged_across_two_items_settles_each_of_them() {
        let tree = plain_branch(vec![
            item("one", vec![shell_op("reload nginx")], &["/a"]),
            item("two", vec![shell_op("reload nginx")], &["/b"]),
        ]);
        let epochs = vec![vec![(2, file("/a")), (4, file("/b"))]];
        let (mut run, _) = started(atoms(tree), epochs, requires(&[]), None, asks());
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, absent()));
        assert_eq!(
            step(&mut run, Input::Approved).first().map(String::as_str),
            Some("HandlersOwed one, two"),
        );
        step(&mut run, Input::OperationDone(Ok(())));
        let fires = run.step(Input::OperationDone(Ok(())));
        assert_eq!(commands(&fires), ["reload nginx"]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "HandlersSettled one, two",
                "-> end: succeeded, with changes",
            ],
        );
    }

    /// Only the first atom changes. The handler waits for the item's last
    /// atom all the same, and its epoch asks though no atom of it changes.
    #[test]
    fn a_handler_whose_item_changed_in_an_earlier_epoch_makes_its_last_epoch_ask() {
        let (mut run, _) = item_with_a_handler();
        step(&mut run, probed(2, absent()));
        step(&mut run, Input::Approved);
        step(&mut run, Input::OperationDone(Ok(())));

        assert_eq!(
            step(&mut run, probed(3, present())),
            [
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "EpochReady 1: 0 of 1 atoms change, 1 handlers due",
                "-> ask, of epoch 1",
            ],
        );
        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "OperationsApplyEpochAdded 1: epoch 1, OnChange, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
    }

    /// An epoch's ask, in an apply with no change set, says that it is
    /// one, and holds each handler due in the epoch, with its item's path,
    /// the atoms that fire it, in this epoch or an earlier one, and its
    /// operations.
    #[test]
    fn an_epoch_s_ask_holds_each_handler_that_is_due() {
        let (mut run, _) = item_with_a_handler();
        step(&mut run, probed(2, absent()));
        step(&mut run, Input::Approved);
        step(&mut run, Input::OperationDone(Ok(())));
        let last = run.step(probed(3, absent()));
        let summary = asked(&last);
        assert_eq!(summary.ask, EpochAsk::Epoch);
        assert_eq!(
            handlers_of(summary),
            [(
                "conf".to_string(),
                vec!["file:/a".to_string(), "file:/b".to_string()],
                vec!["true".to_string()],
            )],
        );
    }

    /// The summary of the one ask among `effects`.
    fn asked(effects: &[Effect<Failure>]) -> &EpochSummary {
        let mut asks = effects.iter().filter_map(|effect| match effect {
            Effect::AskApproval { summary, .. } => Some(summary),
            _ => None,
        });
        let summary = asks.next().expect("the step asks");
        assert!(asks.next().is_none(), "the step asks once");
        summary
    }

    /// Each handler `summary` holds: its item's path, the keys of the
    /// atoms that fire it, and the shell command of each of its
    /// operations.
    fn handlers_of(summary: &EpochSummary) -> Vec<(String, Vec<String>, Vec<String>)> {
        summary
            .handlers
            .iter()
            .map(|fired| {
                let commands = fired.operations.iter().map(|operation| match operation {
                    Operation::Command(operation) => operation.command.clone(),
                    other => panic!("a test's handler runs a command, not {other:?}"),
                });
                (
                    fired.item.to_string(),
                    fired.atoms.iter().map(ToString::to_string).collect(),
                    commands.collect(),
                )
            })
            .collect()
    }

    /// The shell command of each operation `effects` asks to run.
    fn commands(effects: &[Effect<Failure>]) -> Vec<&str> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::RunOperation {
                    operation: Operation::Command(operation),
                    ..
                } => Some(operation.command.as_str()),
                _ => None,
            })
            .collect()
    }

    /// `one` and `again` both declare `/a`, which is one atom (2), under
    /// `one` (1). `again` (3) declares `/b` (4) too, in epoch 1. Each item
    /// has a handler of its own, which fires in its item's last epoch:
    /// that of `one` in epoch 0, and that of `again` in epoch 1, though
    /// `/b` does not change, and though `/a` does not stand under it.
    #[test]
    fn a_change_to_an_atom_that_two_items_declare_fires_a_handler_of_each_item_once() {
        let tree = plain_branch(vec![
            item("one", vec![shell_op("reload one")], &["/a"]),
            item("again", vec![shell_op("reload again")], &["/a", "/b"]),
        ]);
        let epochs = vec![vec![(2, file("/a"))], vec![(4, file("/b"))]];
        let (mut run, _) = started(atoms(tree), epochs, requires(&[(4, 2)]), None, asks());

        assert_eq!(
            step(&mut run, probed(2, absent())),
            [
                "ResourceStatesNodeComplete file:/a: Absent",
                "ResourceChangesNode file:/a: a change",
                "OperationsNode file:/a",
                "EpochReady 0: 1 of 1 atoms change, 1 handlers due",
                "-> ask, of epoch 0",
            ],
        );
        step(&mut run, Input::Approved);
        let on_change = run.step(Input::OperationDone(Ok(())));
        assert_eq!(
            told(&on_change),
            [
                "OperationApplyComplete 0.0",
                "OperationsApplyEpochAdded 1: epoch 0, OnChange, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
        assert_eq!(commands(&on_change), ["reload one"]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "HandlersSettled one",
                "-> probe, of epoch 1: 4 (ResourceStatesNodeStart file:/b)",
            ],
        );

        assert_eq!(
            step(&mut run, probed(4, present())),
            [
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "EpochReady 1: 0 of 1 atoms change, 1 handlers due",
                "-> ask, of epoch 1",
            ],
        );
        let on_change = run.step(Input::Approved);
        assert_eq!(
            told(&on_change),
            [
                "OperationsApplyEpochAdded 2: epoch 1, OnChange, 1 operations",
                "OperationApplyStart 2.0",
                "-> run 2.0",
            ],
        );
        assert_eq!(commands(&on_change), ["reload again"]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 2.0",
                "HandlersSettled again",
                "-> end: succeeded, with changes",
            ],
        );
    }

    /// Three items of one file each, as [`two_epochs`] has them, where `a`
    /// and `c` each have a handler of their own. `/a` (2) and `/b` (4) are
    /// in epoch 0, and `/c` (6), which requires `/a`, in epoch 1.
    fn two_epochs_with_handlers(writes: Writes) -> (Run, Vec<Effect<Failure>>) {
        let epochs = vec![
            vec![(2, file("/a")), (4, file("/b"))],
            vec![(6, file("/c"))],
        ];
        started(handlers_tree(), epochs, requires(&[(6, 2)]), None, writes)
    }

    fn handlers_tree() -> PlanTree<Atom> {
        atoms(plain_branch(vec![
            item("a", vec![shell_op("reload a")], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![shell_op("reload c")], &["/c"]),
        ]))
    }

    /// Step a run to its end with no machine: `found` answers each probe,
    /// by its atom, and every operation succeeds. Returns each effect the
    /// run asked for, in order. A run that asks for an approval is not one
    /// of these.
    fn stepped_to_its_end(
        run: (Run, Vec<Effect<Failure>>),
        found: impl Fn(usize) -> Input<Failure>,
    ) -> Vec<Effect<Failure>> {
        stepped(run, found, There::NoAsk)
    }

    /// [`stepped_to_its_end`], for a run that may ask for an approval:
    /// `there` is who each ask finds.
    fn stepped(
        run: (Run, Vec<Effect<Failure>>),
        found: impl Fn(usize) -> Input<Failure>,
        there: There,
    ) -> Vec<Effect<Failure>> {
        stepped_on(run, found, |_| {}, there)
    }

    /// Who an ask of a stepped run finds.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum There {
        /// The run is one that asks nothing, and an ask fails the test.
        NoAsk,

        /// Someone who answers yes.
        Yes,

        /// Nobody.
        Nobody,
    }

    /// [`stepped`], on a machine that operations change: `ran` is told the
    /// atoms of each operation as it runs, before the run is told that it
    /// succeeded, so that `found` may answer a later probe from it.
    fn stepped_on(
        (mut run, opening): (Run, Vec<Effect<Failure>>),
        found: impl Fn(usize) -> Input<Failure>,
        mut ran: impl FnMut(&[AtomKey]),
        there: There,
    ) -> Vec<Effect<Failure>> {
        let mut asked = Vec::new();
        let mut effects: VecDeque<Effect<Failure>> = opening.into();
        while let Some(effect) = effects.pop_front() {
            match &effect {
                Effect::Probe { probes, .. } => {
                    for probe in probes {
                        effects.extend(run.step(found(probe.atom)));
                    }
                }
                Effect::RunOperation { atoms, .. } => {
                    ran(atoms);
                    effects.extend(run.step(Input::OperationDone(Ok(()))));
                }
                // A stepped run's other sets hold nothing, and each
                // thing it is to remove is there.
                Effect::Reread { .. } => {
                    let others = Others::default();
                    effects.extend(run.step(Input::Reread { others }));
                }
                Effect::ProbeRemovals { probes } => {
                    for probe in probes {
                        effects.extend(run.step(probed(probe.atom, present())));
                    }
                }
                Effect::AskApproval { .. } => match there {
                    There::Yes => effects.extend(run.step(Input::Approved)),
                    There::Nobody => effects.extend(run.step(Input::Unanswered)),
                    There::NoAsk => panic!("the run asked for an approval"),
                },
                Effect::Emit(_)
                | Effect::Record { .. }
                | Effect::Forget { .. }
                | Effect::End(_) => {}
            }
            asked.push(effect);
        }
        asked
    }

    /// The change set a preview's run sent.
    fn change_set_of(effects: &[Effect<Failure>]) -> ChangeSet {
        let mut sent = effects.iter().filter_map(|effect| match effect {
            Effect::Emit(AppUpdate::ChangeSet(change_set)) => Some(change_set.clone()),
            _ => None,
        });
        sent.next().expect("the preview sent a change set")
    }

    /// The change set of a preview of [`two_epochs`] that finds `/a` and
    /// `/c` absent and `/b` present: `/a` and `/c` would change.
    fn a_and_c_would_change() -> ChangeSet {
        let found = |atom| probed(atom, if atom == 4 { present() } else { absent() });
        change_set_of(&stepped_to_its_end(two_epochs_with(Writes::Off), found))
    }

    /// An apply held to `approved`.
    fn held_to(approved: Approved) -> Writes {
        Writes::Approved { approved }
    }

    /// [`two_epochs`], as an apply held to `change_set`.
    fn two_epochs_held_to(change_set: &ChangeSet) -> (Run, Vec<Effect<Failure>>) {
        let tree = atoms(plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![], &["/c"]),
        ]));
        let approved =
            Approved::of(change_set, &tree, None, None).expect("the change set is of this plan");
        two_epochs_with(held_to(approved))
    }

    /// The change set is the approval, so a run whose epochs are each as
    /// approved asks nothing and sends no `EpochReady`: each epoch goes
    /// from its diff to its operations.
    #[test]
    fn an_apply_held_to_a_change_set_asks_nothing_where_each_epoch_is_as_approved() {
        let (mut run, _) = two_epochs_held_to(&a_and_c_would_change());
        step(&mut run, probed(4, present()));
        assert_eq!(
            step(&mut run, probed(2, absent())),
            [
                "ResourceStatesNodeComplete file:/a: Absent",
                "ResourceChangesNode file:/a: a change",
                "OperationsNode file:/a",
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "OperationsApplyEpochAdded 0: epoch 0, Change, 1 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
            ],
        );
        step(&mut run, Input::OperationDone(Ok(())));
        assert_eq!(
            step(&mut run, probed(6, absent())),
            [
                "ResourceStatesNodeComplete file:/c: Absent",
                "ResourceChangesNode file:/c: a change",
                "OperationsNode file:/c",
                "OperationsApplyEpochAdded 1: epoch 1, Change, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "-> end: succeeded, with changes",
            ],
        );
    }

    /// Each way an epoch can be other than approved stops the run before
    /// the epoch's first operation, and names the atom. `/b` was approved
    /// to stand and `/a` to change, and both were probed before any
    /// change.
    #[test]
    fn an_epoch_that_is_not_as_approved_stops_the_run_before_its_first_operation() {
        let (mut run, _) = two_epochs_held_to(&a_and_c_would_change());
        step(&mut run, probed(2, absent()));
        assert_eq!(
            step(&mut run, probed(4, absent()))
                .last()
                .map(String::as_str),
            Some(
                "-> end: not as approved at epoch 0: file:/b would change, where no change was approved"
            ),
        );

        let (mut run, _) = two_epochs_held_to(&a_and_c_would_change());
        step(&mut run, probed(2, present()));
        assert_eq!(
            step(&mut run, probed(4, present())),
            [
                "ResourceStatesNodeComplete file:/a: Present",
                "ResourceChangesNode file:/a: no change",
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "-> end: not as approved at epoch 0: file:/a would not change, where a change was approved",
            ],
        );
        // The run has ended, and asks for nothing more.
        assert_eq!(step(&mut run, probed(6, absent())), [] as [&str; 0]);
    }

    /// The change of `/c` was predicted, with the change to `/a` not yet
    /// made. Found not needed in the apply, it is as approved: nothing is
    /// run for it, and the run goes on to its end. The change of `/a` was
    /// no prediction, since the run had changed nothing when it probed
    /// `/a`. Found not needed, it stops the run before the epoch's first
    /// operation.
    #[test]
    fn a_predicted_change_found_not_needed_goes_on_and_one_that_was_no_prediction_stops_the_run() {
        let (mut run, _) = two_epochs_held_to(&a_and_c_would_change());
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, present()));
        step(&mut run, Input::OperationDone(Ok(())));
        assert_eq!(
            step(&mut run, probed(6, present())),
            [
                "ResourceStatesNodeComplete file:/c: Present",
                "ResourceChangesNode file:/c: no change",
                "-> end: succeeded, with changes",
            ],
        );

        let (mut run, _) = two_epochs_held_to(&a_and_c_would_change());
        step(&mut run, probed(4, present()));
        assert_eq!(
            step(&mut run, probed(2, present())),
            [
                "ResourceStatesNodeComplete file:/a: Present",
                "ResourceChangesNode file:/a: no change",
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "-> end: not as approved at epoch 0: file:/a would not change, where a change was approved",
            ],
        );
    }

    /// A change is approved as it was read, to its last field. The file
    /// `/a` is to hold the bytes of a source, and the preview found no
    /// file there. The apply finds one that holds other bytes, so its
    /// change would overwrite what nobody approved the loss of: it is
    /// another change than the approved one.
    #[test]
    fn a_change_other_than_the_approved_one_stops_the_run() {
        let sourced = || {
            Resource::File(FileResource::Sourced {
                mode: None,
                owner: Default::default(),
                source: SourceName::InProject("source".into()),
                path: FilePath::new("/a"),
                is_secret: false,
                sudo: false,
            })
        };
        let tree = || {
            let mut item = item("a", vec![], &[]);
            if let PlanTree::Branch { children, .. } = &mut item {
                children.push(PlanTree::Leaf {
                    meta: PlanMeta::default(),
                    node: sourced(),
                });
            }
            atoms(plain_branch(vec![item]))
        };
        let run = |writes| {
            started(
                tree(),
                vec![vec![(2, sourced())]],
                requires(&[]),
                None,
                writes,
            )
        };
        let not_sourced = |current: Option<&str>| {
            ResourceState::File(FileState::NotSourced {
                current: current.map(|bytes| Content::Bytes(bytes.into())),
                desired: Content::Bytes("wanted".into()),
            })
        };

        let preview = stepped_to_its_end(run(Writes::Off), |atom| probed(atom, not_sourced(None)));
        let held = || {
            let approved = Approved::of(&change_set_of(&preview), &tree(), None, None);
            run(held_to(approved.expect("the change set is of this plan"))).0
        };

        // Found as the preview found it, the file's change is the approved
        // one, and its operation is asked for.
        let as_approved = step(&mut held(), probed(2, not_sourced(None)));
        assert_eq!(as_approved.last().map(String::as_str), Some("-> run 0.0"));

        let other = step(&mut held(), probed(2, not_sourced(Some("someone else's"))));
        assert_eq!(
            other.last().map(String::as_str),
            Some(
                "-> end: not as approved at epoch 0: file:/a would change another way than was approved"
            ),
        );
    }

    /// The item `conf` has a handler and the file `/a`, and the file `/c`
    /// of the epoch after is to hold a source's bytes. The preview was
    /// handed the handler as owed, so its answer for `/c` is a prediction,
    /// and `/c` was edited after it. An apply that carried the handler in
    /// fires it before it probes `/c`, and the handler can have written
    /// the file: the write is held to what it leaves, and is made. An
    /// apply that did not carry it in has done nothing by then, so the
    /// write is held whole and stops the run, with no mark of a
    /// prediction.
    #[test]
    fn a_predicted_write_that_replaces_other_bytes_is_made_after_an_owed_handler_fired_and_stops_the_run_where_none_did()
     {
        let sourced = || {
            Resource::File(FileResource::Sourced {
                mode: None,
                owner: Default::default(),
                source: SourceName::InProject("source".into()),
                path: FilePath::new("/c"),
                is_secret: false,
                sudo: false,
            })
        };
        // In the arena `/a` is 2 and `/c` is 4.
        let tree = || {
            let mut c = item("c", vec![], &[]);
            if let PlanTree::Branch { children, .. } = &mut c {
                children.push(PlanTree::Leaf {
                    meta: PlanMeta::default(),
                    node: sourced(),
                });
            }
            atoms(plain_branch(vec![
                item("conf", vec![handler_op()], &["/a"]),
                c,
            ]))
        };
        let run = |writes, owed: &[&str]| {
            begun(
                Planned {
                    tree: tree(),
                    epochs: vec![vec![(2, file("/a"))], vec![(4, sourced())]],
                    requires: requires(&[(4, 2)]),
                    forget: BTreeSet::new(),
                },
                None,
                writes,
                carried(owed),
                Redactor::empty(),
                Machine::Live,
            )
        };
        let found = |holds: &'static str| {
            move |atom| match atom {
                2 => probed(2, present()),
                _ => probed(
                    atom,
                    ResourceState::File(FileState::NotSourced {
                        current: Some(Content::Bytes(holds.into())),
                        desired: Content::Bytes("wanted".into()),
                    }),
                ),
            }
        };
        let preview = stepped_to_its_end(run(Writes::Off, &["conf"]), found("old"));
        let held = |owed: &[&str]| {
            let approved = Approved::of(&change_set_of(&preview), &tree(), None, None);
            run(held_to(approved.expect("of this plan")), owed)
        };

        let fired = stepped_to_its_end(held(&["conf"]), found("edited"));
        assert_eq!(operated_for(&fired), [["file:/a"], ["file:/c"]]);
        assert_eq!(
            told(&fired).last().map(String::as_str),
            Some("-> end: succeeded, with changes")
        );

        let nothing_fired = stepped_to_its_end(held(&[]), found("edited"));
        assert_eq!(operated_for(&nothing_fired), Vec::<Vec<String>>::new());
        assert_eq!(
            told(&nothing_fired).last().map(String::as_str),
            Some(
                "-> end: not as approved at epoch 1: file:/c would change another way than was approved"
            ),
        );
    }

    /// `/c` could not be probed in the preview, so the change set answers
    /// unknown for it. Found as the plan wants it, it is no change, and
    /// the run goes on. Found to change, with nobody watching, the run
    /// needs approval.
    #[test]
    fn an_unknown_that_is_no_change_goes_on_and_one_that_is_a_change_needs_approval() {
        let unknown = || {
            let found = |atom| match atom {
                2 => probed(2, absent()),
                4 => probed(4, present()),
                _ => cannot_probe_yet(atom),
            };
            change_set_of(&stepped_to_its_end(two_epochs_with(Writes::Off), found))
        };

        let (mut run, _) = two_epochs_held_to(&unknown());
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, present()));
        step(&mut run, Input::OperationDone(Ok(())));
        assert_eq!(
            step(&mut run, probed(6, present())),
            [
                "ResourceStatesNodeComplete file:/c: Present",
                "ResourceChangesNode file:/c: no change",
                "-> end: succeeded, with changes",
            ],
        );

        let (mut run, _) = two_epochs_held_to(&unknown());
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, present()));
        step(&mut run, Input::OperationDone(Ok(())));
        assert_eq!(
            step(&mut run, probed(6, absent())),
            [
                "ResourceStatesNodeComplete file:/c: Absent",
                "ResourceChangesNode file:/c: a change",
                "OperationsNode file:/c",
                "EpochReady 1: 1 of 1 atoms change, 0 handlers due",
                "-> ask, of epoch 1",
            ],
        );
        assert_eq!(
            step(&mut run, Input::Unanswered),
            [
                "-> end: needs approval at epoch 1: file:/c would change, which the preview could not know"
            ],
        );
    }

    /// `a` is the file `/a` (2), in epoch 0. `web` (3) has a handler, and
    /// is the files `/b` (4) and `/c` (5), which both require `/a`, in
    /// epoch 1. `d` is the file `/d` (7), which requires `/c`, in epoch 2.
    fn three_epochs_with(writes: Writes) -> (Run, Vec<Effect<Failure>>) {
        three_epochs_of(three_epochs_tree(), writes)
    }

    /// [`three_epochs_with`], over `tree`: [`three_epochs_tree`], or that
    /// tree with other handlers.
    fn three_epochs_of(tree: PlanTree<Atom>, writes: Writes) -> (Run, Vec<Effect<Failure>>) {
        three_epochs_on(Machine::Live, tree, writes)
    }

    /// [`three_epochs_of`], on a machine that is booted or not.
    fn three_epochs_on(
        machine: Machine,
        tree: PlanTree<Atom>,
        writes: Writes,
    ) -> (Run, Vec<Effect<Failure>>) {
        let epochs = vec![
            vec![(2, file("/a"))],
            vec![(4, file("/b")), (5, file("/c"))],
            vec![(7, file("/d"))],
        ];
        let requires = requires(&[(4, 2), (5, 2), (7, 5)]);
        begun(
            Planned {
                tree,
                epochs,
                requires,
                forget: BTreeSet::new(),
            },
            None,
            writes,
            Vec::new(),
            Redactor::empty(),
            machine,
        )
    }

    fn three_epochs_tree() -> PlanTree<Atom> {
        three_epochs_tree_with(vec![shell_op("reload web")])
    }

    /// [`three_epochs_tree`], with `handlers` as the `on_change` of `web`.
    fn three_epochs_tree_with(handlers: Vec<Operation>) -> PlanTree<Atom> {
        atoms(plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("web", handlers, &["/b", "/c"]),
            item("d", vec![], &["/d"]),
        ]))
    }

    /// [`three_epochs_with`], as an apply held to the change set of a
    /// preview that found no file there and could not probe `/c`: `/a`,
    /// `/b` and `/d` would change, `/c` is unknown, and the handler of
    /// `web` would fire for `/b`.
    fn three_epochs_with_an_unknown() -> Run {
        three_epochs_with_an_unknown_on(Machine::Live)
    }

    /// [`three_epochs_with_an_unknown`], with the preview and the apply
    /// both on a machine that is booted or not.
    fn three_epochs_with_an_unknown_on(machine: Machine) -> Run {
        let found = |atom| match atom {
            5 => cannot_probe_yet(5),
            _ => probed(atom, absent()),
        };
        let preview = three_epochs_on(machine, three_epochs_tree(), Writes::Off);
        let preview = stepped_to_its_end(preview, found);
        let approved = Approved::of(&change_set_of(&preview), &three_epochs_tree(), None, None)
            .expect("the change set is of this plan");
        let (mut run, _) = three_epochs_on(machine, three_epochs_tree(), held_to(approved));
        // Epoch 0 is as approved, and is applied.
        assert_eq!(
            step(&mut run, probed(2, absent()))
                .last()
                .map(String::as_str),
            Some("-> run 0.0"),
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(())))
                .last()
                .map(String::as_str),
            Some(
                "-> probe, of epoch 1: 4 (ResourceStatesNodeStart file:/b), \
                 5 (ResourceStatesNodeStart file:/c)"
            ),
        );
        run
    }

    /// The unknown `/c` turns out to change, in an epoch that is otherwise
    /// as approved. The run asks, and nobody is there to answer. It ends
    /// there as one that needs approval, with the change and the handler
    /// it fires: no operation of that epoch is asked for, the approved
    /// change to `/b` among them, and none of the epoch after it.
    #[test]
    fn an_unknown_s_ask_with_nobody_there_ends_the_run_as_needing_approval_before_the_epoch_s_first_operation()
     {
        let mut run = three_epochs_with_an_unknown();
        step(&mut run, probed(4, absent()));
        assert_eq!(
            step(&mut run, probed(5, absent())),
            [
                "ResourceStatesNodeComplete file:/b: Absent",
                "ResourceChangesNode file:/b: a change",
                "OperationsNode file:/b",
                "ResourceStatesNodeComplete file:/c: Absent",
                "ResourceChangesNode file:/c: a change",
                "OperationsNode file:/c",
                "EpochReady 1: 1 of 2 atoms change, 1 handlers due",
                "-> ask, of epoch 1",
            ],
        );
        assert_eq!(
            step(&mut run, Input::Unanswered),
            ["-> end: needs approval at epoch 1: \
                 file:/c would change, which the preview could not know; \
                 file:/c would fire the `on_change` of web, which was not approved as it would fire",],
        );
        // The run has ended: whatever it is fed, it asks for nothing more.
        assert_eq!(step(&mut run, Input::Approved), [] as [&str; 0]);
        assert_eq!(step(&mut run, probed(7, absent())), [] as [&str; 0]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [] as [&str; 0]
        );
    }

    /// An apply with no change set asks about its first epoch, and nobody
    /// is there to answer. It ends there as one that needs approval, and
    /// holds no difference, since no change set approved anything: no
    /// operation of the epoch is asked for, and no probe of the next.
    #[test]
    fn an_epoch_s_ask_with_nobody_there_ends_the_run_as_needing_approval_before_the_epoch_s_first_operation()
     {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));
        assert_eq!(
            step(&mut run, probed(4, absent()))
                .last()
                .map(String::as_str),
            Some("-> ask, of epoch 0"),
        );
        assert_eq!(
            step(&mut run, Input::Unanswered),
            ["-> end: needs approval of epoch 0, with 0 differences"],
        );
        assert_eq!(step(&mut run, Input::Approved), [] as [&str; 0]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [] as [&str; 0]
        );
    }

    /// The same epoch, where someone answers. The ask shows the change the
    /// preview could not know and the handler it fires, and not the
    /// approved change beside it. A yes approves both:
    /// the epoch's changes run, then the handler, which the change set
    /// holds for `/b` alone, and the run goes on to its end.
    #[test]
    fn a_run_asks_about_an_unknown_that_is_a_change_and_a_yes_applies_it() {
        let mut run = three_epochs_with_an_unknown();
        step(&mut run, probed(4, absent()));
        let asked = run.step(probed(5, absent()));
        assert_eq!(
            told(&asked)[6..],
            [
                "EpochReady 1: 1 of 2 atoms change, 1 handlers due",
                "-> ask, of epoch 1"
            ],
        );
        let shown: Vec<String> = asked
            .iter()
            .filter_map(|effect| match effect {
                Effect::AskApproval { summary, .. } => Some(summary),
                _ => None,
            })
            .flat_map(|summary| &summary.change_labels)
            .map(|label| label.atom.to_string())
            .collect();
        assert_eq!(shown, ["file:/c"]);

        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "HandlersOwed web",
                "OperationsApplyEpochAdded 1: epoch 1, Change, 2 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
        step(&mut run, Input::OperationDone(Ok(())));
        let on_change = run.step(Input::OperationDone(Ok(())));
        assert_eq!(
            told(&on_change),
            [
                "OperationApplyComplete 1.1",
                "OperationsApplyEpochAdded 2: epoch 1, OnChange, 1 operations",
                "OperationApplyStart 2.0",
                "-> run 2.0",
            ],
        );
        assert_eq!(commands(&on_change), ["reload web"]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 2.0",
                "HandlersSettled web",
                "-> probe, of epoch 2: 7 (ResourceStatesNodeStart file:/d)",
            ],
        );
        // The rest of the run is held to the change set as before.
        assert_eq!(
            step(&mut run, probed(7, absent()))
                .last()
                .map(String::as_str),
            Some("-> run 3.0"),
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 3.0",
                "-> end: succeeded, with changes",
            ],
        );
    }

    /// The ask about a change the preview could not know says that it is
    /// one, and holds the handler that change fires, with its item's path,
    /// the unknown atom that fires it and no other, and its operations.
    #[test]
    fn the_ask_about_an_unknown_says_so_and_holds_each_handler_its_change_fires() {
        let mut run = three_epochs_with_an_unknown();
        step(&mut run, probed(4, absent()));
        let effects = run.step(probed(5, absent()));
        let summary = asked(&effects);
        assert_eq!(summary.ask, EpochAsk::Unknown);
        assert_eq!(
            handlers_of(summary),
            [(
                "web".to_string(),
                vec!["file:/c".to_string()],
                vec!["reload web".to_string()],
            )],
        );
    }

    /// A no to that ask ends the run as aborted, before any operation of
    /// the epoch.
    #[test]
    fn a_no_to_the_ask_about_an_unknown_ends_the_run_as_aborted() {
        let mut run = three_epochs_with_an_unknown();
        step(&mut run, probed(4, absent()));
        step(&mut run, probed(5, absent()));
        assert_eq!(
            step(&mut run, Input::Canceled { by: AbortedBy::No }),
            ["-> end: aborted at epoch 1, at its ask: a front end said no"],
        );
    }

    /// On a machine that is not booted the same run asks nobody: a build
    /// into a root is a rehearsal, which runs to its end. The unknown `/c`
    /// turns out to change, and its change is applied beside the approved
    /// change to `/b`, then the handler it fires, and the run goes on to
    /// its end, held to its change set as before. It never waits on an
    /// answer, so nothing can end it as one that needs approval.
    #[test]
    fn offline_an_unknown_that_turns_out_to_be_a_change_is_applied_with_its_handlers_and_the_run_does_not_end_as_needing_approval()
     {
        let mut run = three_epochs_with_an_unknown_on(Machine::Offline);
        step(&mut run, probed(4, absent()));
        let diffed = run.step(probed(5, absent()));
        assert_eq!(
            told(&diffed)[6..],
            [
                "UnknownsAppliedOffline 1: 1 of 2 atoms change, 1 handlers fire",
                "HandlersOwed web",
                "OperationsApplyEpochAdded 1: epoch 1, Change, 2 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
        let mut all = diffed;
        all.extend(run.step(Input::OperationDone(Ok(()))));
        let on_change = run.step(Input::OperationDone(Ok(())));
        assert_eq!(commands(&on_change), ["reload web"]);
        let fired_for = on_change.iter().find_map(|effect| match effect {
            Effect::RunOperation { atoms, .. } => Some(atoms.clone()),
            _ => None,
        });
        assert_eq!(
            fired_for,
            Some(vec![AtomKey::new("file", "/b"), AtomKey::new("file", "/c")]),
        );
        all.extend(on_change);
        all.extend(run.step(Input::OperationDone(Ok(()))));
        // The rest of the run is held to the change set as before.
        all.extend(run.step(probed(7, absent())));
        all.extend(run.step(Input::OperationDone(Ok(()))));
        assert_eq!(
            told(&all).last().map(String::as_str),
            Some("-> end: succeeded, with changes"),
        );
        assert!(
            !all.iter().any(|effect| matches!(
                effect,
                Effect::AskApproval { .. } | Effect::End(Ending::NeedsApproval { .. })
            )),
            "an offline run asked, or ended as one that needs approval",
        );
    }

    /// What the stream says of such a change: that the run applied it
    /// with no approval, since its machine is not booted. The event's name
    /// is the why, and its summary is what a live run would have asked
    /// about: the change the preview could not know and no other change
    /// of the epoch, and the handler that change fires, with its item's
    /// path, the unknown atom alone and its operations. It stands after
    /// the epoch's last change and before its first operation.
    #[test]
    fn offline_the_stream_says_which_changes_were_applied_with_no_approval_and_that_the_machine_is_not_booted()
     {
        let mut run = three_epochs_with_an_unknown_on(Machine::Offline);
        step(&mut run, probed(4, absent()));
        let effects = run.step(probed(5, absent()));
        let said: Vec<(usize, &EpochSummary)> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Emit(AppUpdate::UnknownsAppliedOffline {
                    resource_epoch,
                    summary,
                }) => Some((*resource_epoch, summary)),
                _ => None,
            })
            .collect();
        assert_eq!(said.len(), 1, "said once for the epoch");
        let (resource_epoch, summary) = said[0];
        assert_eq!(resource_epoch, 1);
        assert_eq!(summary.ask, EpochAsk::Unknown);
        assert_eq!((summary.atoms_changed, summary.atoms_total), (1, 2));
        let shown: Vec<String> = summary
            .change_labels
            .iter()
            .map(|label| label.atom.to_string())
            .collect();
        assert_eq!(shown, ["file:/c"]);
        assert_eq!(
            handlers_of(summary),
            [(
                "web".to_string(),
                vec!["file:/c".to_string()],
                vec!["reload web".to_string()],
            )],
        );

        // A live run says no such thing: it asks. And an offline run in
        // which the unknown is no change has nothing to say.
        let mut live = three_epochs_with_an_unknown();
        step(&mut live, probed(4, absent()));
        let mut stands = three_epochs_with_an_unknown_on(Machine::Offline);
        step(&mut stands, probed(4, absent()));
        for told in [
            step(&mut live, probed(5, absent())),
            step(&mut stands, probed(5, present())),
        ] {
            assert!(
                !told
                    .iter()
                    .any(|line| line.starts_with("UnknownsAppliedOffline")),
                "{told:?}",
            );
        }
    }

    /// Everything else of an approved change set stands on a machine that
    /// is not booted. `/b` was predicted to stand and is found to change,
    /// which is no unknown: the run stops before the epoch's first
    /// operation, with no unknown in the epoch and beside one that turns
    /// out to change, and applies neither.
    #[test]
    fn offline_a_change_the_change_set_does_not_hold_that_is_no_unknown_still_stops_the_run_as_not_as_approved()
     {
        let held = |unknown: bool| {
            let found = |atom| match atom {
                4 => probed(4, present()),
                5 if unknown => cannot_probe_yet(5),
                _ => probed(atom, absent()),
            };
            let preview = three_epochs_on(Machine::Offline, three_epochs_tree(), Writes::Off);
            let change_set = change_set_of(&stepped_to_its_end(preview, found));
            let approved = Approved::of(&change_set, &three_epochs_tree(), None, None)
                .expect("the change set is of this plan");
            let (mut run, _) =
                three_epochs_on(Machine::Offline, three_epochs_tree(), held_to(approved));
            step(&mut run, probed(2, absent()));
            step(&mut run, Input::OperationDone(Ok(())));
            step(&mut run, probed(4, absent()));
            step(&mut run, probed(5, absent()))
        };

        assert_eq!(
            held(false).last().map(String::as_str),
            Some(
                "-> end: not as approved at epoch 1: \
                 file:/b would change, where no change was approved \
                 (a prediction, made ahead of an earlier change); \
                 file:/b would fire the `on_change` of web, which was not approved as it would fire"
            ),
        );
        let beside_an_unknown = held(true);
        assert_eq!(
            beside_an_unknown.last().map(String::as_str),
            Some(
                "-> end: not as approved at epoch 1: \
                 file:/b would change, where no change was approved \
                 (a prediction, made ahead of an earlier change); \
                 file:/c would change, which the preview could not know; \
                 file:/b would fire the `on_change` of web, which was not approved as it would fire; \
                 file:/c would fire the `on_change` of web, which was not approved as it would fire"
            ),
        );
        assert!(
            !beside_an_unknown.iter().any(
                |line| line.starts_with("UnknownsAppliedOffline") || line.starts_with("-> run")
            ),
            "{beside_an_unknown:?}",
        );
    }

    /// An epoch that holds an unknown that turns out to change and an
    /// atom that is not as approved stops the run: here `/b`, which the
    /// preview predicted to stand and the apply finds to change. The run
    /// does not ask.
    #[test]
    fn an_unknown_that_is_a_change_beside_a_prediction_that_missed_stops_the_run() {
        let found = |atom| match atom {
            4 => probed(4, present()),
            5 => cannot_probe_yet(5),
            _ => probed(atom, absent()),
        };
        let change_set = change_set_of(&stepped_to_its_end(three_epochs_with(Writes::Off), found));
        let approved = Approved::of(&change_set, &three_epochs_tree(), None, None)
            .expect("the change set is of this plan");
        let (mut run, _) = three_epochs_with(Writes::Approved { approved });
        step(&mut run, probed(2, absent()));
        step(&mut run, Input::OperationDone(Ok(())));
        step(&mut run, probed(4, absent()));
        assert_eq!(
            step(&mut run, probed(5, absent()))
                .last()
                .map(String::as_str),
            Some(
                "-> end: not as approved at epoch 1: \
                 file:/b would change, where no change was approved \
                 (a prediction, made ahead of an earlier change); \
                 file:/c would change, which the preview could not know; \
                 file:/b would fire the `on_change` of web, which was not approved as it would fire; \
                 file:/c would fire the `on_change` of web, which was not approved as it would fire"
            ),
        );
    }

    /// `/b`'s change was predicted, and the change set holds the handler of
    /// `web` for it. The apply finds `/b` as the plan wants it, which is as
    /// approved, and the unknown `/c` to change, which fires that handler
    /// for `/c` alone. Nothing else of the epoch is other than approved, so
    /// the run asks. With nobody there it needs approval, and on a yes it
    /// runs `/c`'s change and the handler.
    #[test]
    fn a_predicted_change_not_needed_beside_an_unknown_that_is_a_change_asks_or_needs_approval() {
        let mut run = three_epochs_with_an_unknown();
        step(&mut run, probed(4, present()));
        step(&mut run, probed(5, absent()));
        assert_eq!(
            step(&mut run, Input::Unanswered),
            ["-> end: needs approval at epoch 1: \
              file:/c would change, which the preview could not know; \
              file:/c would fire the `on_change` of web, which was not approved as it would fire"],
        );

        let mut run = three_epochs_with_an_unknown();
        step(&mut run, probed(4, present()));
        assert_eq!(
            step(&mut run, probed(5, absent()))[5..],
            [
                "EpochReady 1: 1 of 2 atoms change, 1 handlers due",
                "-> ask, of epoch 1"
            ],
        );
        assert_eq!(
            step(&mut run, Input::Approved).last().map(String::as_str),
            Some("-> run 1.0"),
        );
        let on_change = run.step(Input::OperationDone(Ok(())));
        assert_eq!(commands(&on_change), ["reload web"]);
        let fired_for = on_change.iter().find_map(|effect| match effect {
            Effect::RunOperation { atoms, .. } => Some(atoms.clone()),
            _ => None,
        });
        assert_eq!(fired_for, Some(vec![AtomKey::new("file", "/c")]));
    }

    /// An ask about an unknown's change covers that atom's firing of a
    /// handler, and no other atom's. Here `web` gained its `on_change`
    /// after the preview: the handler fires for `/b`, which changes as
    /// approved, and for the unknown `/c`, and the change set holds it for
    /// neither. No approval covers `/b`'s firing of it, so the run stops,
    /// and does not ask.
    #[test]
    fn an_unknown_that_is_a_change_does_not_cover_a_handler_the_plan_gained() {
        let found = |atom| match atom {
            5 => cannot_probe_yet(5),
            _ => probed(atom, absent()),
        };
        let before = three_epochs_of(three_epochs_tree_with(vec![]), Writes::Off);
        let change_set = change_set_of(&stepped_to_its_end(before, found));
        let approved = Approved::of(&change_set, &three_epochs_tree(), None, None)
            .expect("the change set is of this plan's atoms");
        let (mut run, _) = three_epochs_with(Writes::Approved { approved });
        step(&mut run, probed(2, absent()));
        step(&mut run, Input::OperationDone(Ok(())));
        step(&mut run, probed(4, absent()));
        assert_eq!(
            step(&mut run, probed(5, absent()))
                .last()
                .map(String::as_str),
            Some(
                "-> end: not as approved at epoch 1: \
                 file:/c would change, which the preview could not know; \
                 file:/b would fire the `on_change` of web, which was not approved as it would fire; \
                 file:/c would fire the `on_change` of web, which was not approved as it would fire"
            ),
        );
    }

    /// The handler an unknown's change fires may be due in a later epoch
    /// than the ask. `web` is the files `/b` (4), in epoch 1, and `/c`
    /// (5), in epoch 2, and the preview could not probe `/b`. The ask
    /// about `/b` counts the handler, and the yes covers it: in epoch 2
    /// the handler fires for `/b` and `/c`, where the change set holds it
    /// for `/c` alone, and the run does not stop.
    #[test]
    fn a_yes_to_an_unknown_covers_the_handler_it_fires_in_a_later_epoch() {
        let tree = || {
            atoms(plain_branch(vec![
                item("a", vec![], &["/a"]),
                item("web", vec![shell_op("reload web")], &["/b", "/c"]),
            ]))
        };
        let start = |writes| {
            let epochs = vec![
                vec![(2, file("/a"))],
                vec![(4, file("/b"))],
                vec![(5, file("/c"))],
            ];
            started(tree(), epochs, requires(&[(4, 2), (5, 4)]), None, writes)
        };
        let found = |atom| match atom {
            4 => cannot_probe_yet(4),
            _ => probed(atom, absent()),
        };
        let preview = stepped_to_its_end(start(Writes::Off), found);
        let approved = Approved::of(&change_set_of(&preview), &tree(), None, None)
            .expect("the change set is of this plan");
        let (mut run, _) = start(Writes::Approved { approved });
        step(&mut run, probed(2, absent()));
        step(&mut run, Input::OperationDone(Ok(())));

        assert_eq!(
            step(&mut run, probed(4, absent()))[3..],
            [
                "EpochReady 1: 1 of 1 atoms change, 1 handlers due",
                "-> ask, of epoch 1"
            ],
        );
        step(&mut run, Input::Approved);
        step(&mut run, Input::OperationDone(Ok(())));
        assert_eq!(
            step(&mut run, probed(5, absent()))
                .last()
                .map(String::as_str),
            Some("-> run 2.0"),
        );
        let on_change = run.step(Input::OperationDone(Ok(())));
        assert_eq!(commands(&on_change), ["reload web"]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(())))
                .last()
                .map(String::as_str),
            Some("-> end: succeeded, with changes"),
        );
    }

    /// The property an approval rests on, over every pair of machines a
    /// preview and an apply can find for three files, each there or not,
    /// where the preview may also be unable to probe `/c`, and on the
    /// apply's machine the change to `/a` may also make `/c` right, as a
    /// package writes a file a later item manages. Each is applied with
    /// nobody there to answer and with someone who answers yes: 320 runs. A file
    /// here changes one way alone, so a change that is another than the
    /// approved one has a test of its own. The apply is held to the
    /// preview's change set, and its probes answer what the apply's
    /// machine holds when it probes, whatever the preview found.
    ///
    /// - An operation runs only for atoms the change set approves a
    ///   change for, and a handler's only where the change set holds it.
    /// - The run stops at the first epoch that is not as approved, with no
    ///   operation of that epoch or a later one. A change of `/c` that was
    ///   predicted, ahead of a change in epoch 0, and is found not needed
    ///   is as approved. Where all that is not as approved is an unknown
    ///   `/c` that turns out to change, the run asks once, there and
    ///   nowhere else. With nobody there it stops as needing approval. A
    ///   yes covers that change and the handler it fires, and nothing
    ///   more.
    /// - Where every epoch is as approved, or was asked about, it runs
    ///   every approved change and handler but those of a predicted change
    ///   it found not needed.
    #[test]
    fn no_operation_is_asked_for_outside_the_approved_change_set() {
        // Whether `/a`, `/b` and `/c` are there, and for a preview whether
        // `/c` can be probed.
        let machines = |with_unknown: bool| {
            let mut machines = Vec::new();
            for bits in 0..8 {
                let there = [bits & 1 != 0, bits & 2 != 0, bits & 4 != 0];
                machines.push((there, true));
                // `/c` cannot be probed yet only where `/a` would change.
                if with_unknown && !there[0] && there[2] {
                    machines.push((there, false));
                }
            }
            machines
        };
        let found = |(there, probes_c): ([bool; 3], bool)| {
            move |atom: usize| {
                let there = there[atom / 2 - 1];
                match (atom, probes_c) {
                    (6, false) => cannot_probe_yet(6),
                    _ => probed(atom, if there { present() } else { absent() }),
                }
            }
        };
        let key = |atom: usize| AtomKey::new("file", ["/a", "/b", "/c"][atom / 2 - 1]);

        let mut runs = 0;
        for previewed in machines(true) {
            let preview =
                stepped_to_its_end(two_epochs_with_handlers(Writes::Off), found(previewed));
            let change_set = change_set_of(&preview);
            let approved_changes: BTreeSet<AtomKey> = change_set
                .answers()
                .iter()
                .filter(|answer| answer.is_change())
                .map(|answer| answer.atom.clone())
                .collect();
            let approved_handlers: Vec<String> = change_set
                .handlers()
                .iter()
                .flat_map(|fired| &fired.operations)
                .map(|operation| format!("{operation:?}"))
                .collect();
            // `/c` is in the epoch after `/a` and `/b`, so its answer is a
            // prediction where either would change.
            let c_predicted = !(previewed.0[0] && previewed.0[1]);

            for ((applied, answered), a_makes_c_right) in machines(false)
                .into_iter()
                .flat_map(|applied| [(applied, false), (applied, true)])
                .flat_map(|run| [(run, false), (run, true)])
            {
                runs += 1;
                let said = format!(
                    "previewed {previewed:?}, applied to {applied:?}, answered: {answered}, \
                     the change to /a makes /c right: {a_makes_c_right}"
                );
                let approved =
                    Approved::of(&change_set, &handlers_tree(), None, None).expect(&said);
                let held = Writes::Approved { approved };
                // The apply's machine: `/c` is there once an operation for
                // `/a` has run, where that makes it right.
                let a_ran = Cell::new(false);
                let found_now = |atom: usize| {
                    let there = applied.0[atom / 2 - 1] || (atom == 6 && a_ran.get());
                    probed(atom, if there { present() } else { absent() })
                };
                let ran = |atoms: &[AtomKey]| {
                    if a_makes_c_right && atoms.contains(&key(2)) {
                        a_ran.set(true);
                    }
                };
                let there = if answered { There::Yes } else { There::Nobody };
                let apply = stepped_on(two_epochs_with_handlers(held), found_now, ran, there);

                // Where epoch 0 is as approved, its approved change to `/a`
                // runs before `/c` is probed.
                let c_there = applied.0[2] || (a_makes_c_right && !previewed.0[0]);
                // An atom is as approved where the apply finds it as the
                // preview did, or finds an unknown `/c` there, or finds a
                // predicted change to `/c` not needed.
                let c_not_needed = previewed.1 && c_predicted && !previewed.0[2] && c_there;
                let as_approved = |atom: usize| {
                    let at = atom / 2 - 1;
                    match (atom, previewed.1) {
                        (6, false) => c_there,
                        (6, true) => previewed.0[at] == c_there || c_not_needed,
                        _ => previewed.0[at] == applied.0[at],
                    }
                };
                let stopped_at = if !(as_approved(2) && as_approved(4)) {
                    Some(0)
                } else if !as_approved(6) {
                    Some(1)
                } else {
                    None
                };
                // `/c` is alone in its epoch, so an unknown `/c` that
                // changes is all that is not as approved there. The run
                // asks about it, whoever is there, and a yes approves it.
                let needs_approval = stopped_at == Some(1) && !previewed.1;
                let asked = answered && needs_approval;
                let asks = apply
                    .iter()
                    .filter(|effect| matches!(effect, Effect::AskApproval { .. }))
                    .count();
                assert_eq!(asks, usize::from(needs_approval), "{said}");
                let mut covered = approved_changes.clone();
                let mut covered_handlers = approved_handlers.clone();
                if asked {
                    covered.insert(key(6));
                    covered_handlers.push(format!("{:?}", shell_op("reload c")));
                }

                let mut ran_for: BTreeSet<AtomKey> = BTreeSet::new();
                let mut handlers_run = Vec::new();
                for effect in &apply {
                    let Effect::RunOperation {
                        atoms, operation, ..
                    } = effect
                    else {
                        continue;
                    };
                    assert!(
                        atoms.iter().all(|atom| covered.contains(atom)),
                        "{said}: an operation ran for {atoms:?}",
                    );
                    if let Operation::Command(_) = operation {
                        let handler = format!("{operation:?}");
                        assert!(
                            covered_handlers.contains(&handler),
                            "{said}: the handler {operation:?} ran",
                        );
                        handlers_run.push(handler);
                    }
                    ran_for.extend(atoms.iter().cloned());
                }

                match (apply.last(), stopped_at.filter(|_| !asked)) {
                    (
                        Some(Effect::End(
                            ending @ (Ending::NotAsApproved { resource_epoch, .. }
                            | Ending::NeedsApproval { resource_epoch, .. }),
                        )),
                        Some(epoch),
                    ) => {
                        assert_eq!(*resource_epoch, epoch, "{said}");
                        assert_eq!(
                            matches!(ending, Ending::NeedsApproval { .. }),
                            needs_approval,
                            "{said}: ended as {ending:?}",
                        );
                        let later: Vec<AtomKey> = match epoch {
                            0 => vec![key(2), key(4), key(6)],
                            _ => vec![key(6)],
                        };
                        assert!(
                            later.iter().all(|atom| !ran_for.contains(atom)),
                            "{said}: an operation ran for {ran_for:?}",
                        );
                    }
                    (Some(Effect::End(Ending::Succeeded { .. })), None) => {
                        // A predicted change found not needed runs nothing,
                        // and fires no handler.
                        if c_not_needed {
                            covered.remove(&key(6));
                            let reload_c = format!("{:?}", shell_op("reload c"));
                            covered_handlers.retain(|handler| *handler != reload_c);
                        }
                        assert_eq!(ran_for, covered, "{said}");
                        handlers_run.sort();
                        covered_handlers.sort();
                        assert_eq!(handlers_run, covered_handlers, "{said}");
                    }
                    (ending, _) => panic!("{said}: ended as {ending:?}"),
                }
            }
        }
        assert_eq!(runs, 320);
    }

    /// An atom approved to change on an answer that was no prediction,
    /// and found as the plan wants it, stops the run. It fires nothing, so
    /// the handlers of its item fire for `/b` alone, of the two atoms the
    /// change set holds them for: they are held, and are no difference.
    #[test]
    fn an_atom_found_not_to_change_on_an_answer_that_was_no_prediction_stops_the_run_and_its_item_s_handlers_stay_held()
     {
        let conf = || {
            atoms(plain_branch(vec![item(
                "conf",
                vec![handler_op()],
                &["/a", "/b"],
            )]))
        };
        let epochs = || vec![vec![(2, file("/a")), (3, file("/b"))]];
        let preview = started(conf(), epochs(), requires(&[]), None, Writes::Off);
        let change_set = change_set_of(&stepped_to_its_end(preview, |atom| probed(atom, absent())));

        let approved = Approved::of(&change_set, &conf(), None, None).expect("its atoms");
        let (mut run, _) = started(conf(), epochs(), requires(&[]), None, held_to(approved));
        step(&mut run, probed(2, present()));
        assert_eq!(
            step(&mut run, probed(3, absent()))
                .last()
                .map(String::as_str),
            Some(
                "-> end: not as approved at epoch 0: \
                 file:/a would not change, where a change was approved"
            ),
        );
    }

    /// `web` is the files `/b` and `/c`, each predicted to change ahead of
    /// the change to `/a`, and the change set holds its handler for both.
    /// The apply finds `/c` as the plan wants it: nothing runs for it, and
    /// the handler fires for `/b` alone, with the operations approved.
    #[test]
    fn an_item_s_handlers_fire_as_approved_where_one_atom_changed_and_the_other_a_prediction_did_not()
     {
        let preview = stepped_to_its_end(three_epochs_with(Writes::Off), |atom| {
            probed(atom, absent())
        });
        let change_set = change_set_of(&preview);
        let held: Vec<(String, Vec<String>)> = change_set
            .handlers()
            .iter()
            .map(|fired| {
                let atoms = fired.atoms.iter().map(AtomKey::to_string).collect();
                (fired.item.to_string(), atoms)
            })
            .collect();
        assert_eq!(
            held,
            [(
                "web".to_string(),
                vec!["file:/b".to_string(), "file:/c".to_string()]
            )],
        );
        let approved = Approved::of(&change_set, &three_epochs_tree(), None, None)
            .expect("the change set is of this plan");
        let (mut run, _) = three_epochs_with(held_to(approved));
        step(&mut run, probed(2, absent()));
        step(&mut run, Input::OperationDone(Ok(())));
        step(&mut run, probed(4, absent()));
        assert_eq!(
            step(&mut run, probed(5, present())),
            [
                "ResourceStatesNodeComplete file:/b: Absent",
                "ResourceChangesNode file:/b: a change",
                "OperationsNode file:/b",
                "ResourceStatesNodeComplete file:/c: Present",
                "ResourceChangesNode file:/c: no change",
                "HandlersOwed web",
                "OperationsApplyEpochAdded 1: epoch 1, Change, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
        let on_change = run.step(Input::OperationDone(Ok(())));
        assert_eq!(
            told(&on_change),
            [
                "OperationApplyComplete 1.0",
                "OperationsApplyEpochAdded 2: epoch 1, OnChange, 1 operations",
                "OperationApplyStart 2.0",
                "-> run 2.0",
            ],
        );
        assert_eq!(commands(&on_change), ["reload web"]);
        let fired_for = on_change.iter().find_map(|effect| match effect {
            Effect::RunOperation { atoms, .. } => Some(atoms.clone()),
            _ => None,
        });
        assert_eq!(fired_for, Some(vec![AtomKey::new("file", "/b")]));
        step(&mut run, Input::OperationDone(Ok(())));
        step(&mut run, probed(7, absent()));
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 3.0",
                "-> end: succeeded, with changes",
            ],
        );
    }

    /// The change set holds the handler of `web` for `/b` alone, since the
    /// preview found `/c` as the plan wants it. The apply finds `/c` to
    /// change, so the handler would fire for an atom the change set does
    /// not hold it for, and the run stops. The handler is listed on `/c`,
    /// whose firing no approval covers, and not on `/b`, which changed as
    /// approved and which the change set holds it for.
    #[test]
    fn a_handler_is_listed_on_the_atom_no_approval_covers_and_not_on_one_the_change_set_holds_it_for()
     {
        let found = |atom| match atom {
            5 => probed(5, present()),
            _ => probed(atom, absent()),
        };
        let change_set = change_set_of(&stepped_to_its_end(three_epochs_with(Writes::Off), found));
        let approved = Approved::of(&change_set, &three_epochs_tree(), None, None)
            .expect("the change set is of this plan");
        let (mut run, _) = three_epochs_with(held_to(approved));
        step(&mut run, probed(2, absent()));
        step(&mut run, Input::OperationDone(Ok(())));
        step(&mut run, probed(4, absent()));
        assert_eq!(
            step(&mut run, probed(5, absent()))
                .last()
                .map(String::as_str),
            Some(
                "-> end: not as approved at epoch 1: \
                 file:/c would change, where no change was approved \
                 (a prediction, made ahead of an earlier change); \
                 file:/c would fire the `on_change` of web, which was not approved as it would fire"
            ),
        );
    }

    /// An item whose atoms are in two epochs, so that a change in the first
    /// fires its handlers in the second. `a` is `/a` (2), in epoch 0.
    /// `web` is `/b` (4), in epoch 1, and `/c` (5), in epoch 2, so its
    /// handlers are due in epoch 2. `d` is `/d` (7), in epoch 2.
    /// `/b` requires `/a`, `/c` requires `/b` and `/d` requires `/a`.
    /// `tree` is [`three_epochs_tree`], or that tree with other handlers.
    fn web_across_two_epochs(tree: PlanTree<Atom>, writes: Writes) -> (Run, Vec<Effect<Failure>>) {
        let epochs = vec![
            vec![(2, file("/a"))],
            vec![(4, file("/b"))],
            vec![(5, file("/c")), (7, file("/d"))],
        ];
        let requires = requires(&[(4, 2), (5, 4), (7, 2)]);
        started(tree, epochs, requires, None, writes)
    }

    /// The epoch a run stopped at as not as approved, and the differences
    /// it ended on.
    fn not_as_approved(effects: &[Effect<Failure>]) -> (usize, Vec<Unapproved>) {
        match effects.last() {
            Some(Effect::End(Ending::NotAsApproved {
                resource_epoch,
                differences,
            })) => (*resource_epoch, differences.clone()),
            ending => panic!("the run ended as {ending:?}"),
        }
    }

    /// [`web_across_two_epochs`], previewed with `/a` absent, `/b` not yet
    /// probed, `/c` there or not as `c_there` says, and `/d` there, then
    /// applied to a machine where `/c` is as the preview found it and `/d`
    /// is absent, with someone there who answers yes. The yes covers `/b`'s
    /// change and the handler of `web` it fires. Where `/c` is absent the
    /// change set holds that handler for `/c`. Returns where the run
    /// stopped and its differences.
    fn stopped_after_a_yes(c_there: bool) -> (usize, Vec<Unapproved>) {
        let c = || if c_there { present() } else { absent() };
        let previewed = |atom| match atom {
            4 => cannot_probe_yet(4),
            5 => probed(5, c()),
            7 => probed(7, present()),
            _ => probed(atom, absent()),
        };
        let preview = web_across_two_epochs(three_epochs_tree(), Writes::Off);
        let change_set = change_set_of(&stepped_to_its_end(preview, previewed));
        let approved = Approved::of(&change_set, &three_epochs_tree(), None, None)
            .expect("the change set is of this plan");
        let applied = |atom| match atom {
            5 => probed(5, c()),
            _ => probed(atom, absent()),
        };
        let run = web_across_two_epochs(three_epochs_tree(), held_to(approved));
        let effects = stepped(run, applied, There::Yes);
        let asks: Vec<usize> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::AskApproval { resource_epoch, .. } => Some(*resource_epoch),
                _ => None,
            })
            .collect();
        assert_eq!(asks, [1], "the run asks about `/b`, and about nothing else");
        not_as_approved(&effects)
    }

    /// After a yes, the run stops at epoch 2 on `/d` alone. No handler is
    /// listed: not on `/b`, whose change the yes covered with the handler
    /// it fires, and not on `/c`, which the change set holds it for.
    #[test]
    fn a_stop_after_a_yes_lists_no_handler_on_the_atom_the_yes_covered_nor_on_one_the_change_set_holds_it_for()
     {
        for c_there in [true, false] {
            assert_eq!(
                stopped_after_a_yes(c_there),
                (
                    2,
                    vec![Unapproved {
                        atom: AtomKey::new("file", "/d"),
                        difference: Difference::Change { predicted: true },
                    }],
                ),
                "/c there: {c_there}",
            );
        }
    }

    /// The message of that stop says that an earlier change of the run
    /// may have done other than the preview predicted, and not that the
    /// plan was edited, which nobody did.
    #[test]
    fn the_message_of_a_stop_after_a_yes_does_not_say_the_plan_was_edited() {
        for c_there in [true, false] {
            let (resource_epoch, differences) = stopped_after_a_yes(c_there);
            let message = crate::format_not_as_approved(resource_epoch, 3, &differences);
            assert!(
                !message.contains("edited"),
                "/c there: {c_there}: {message}"
            );
            assert!(
                message
                    .contains("An earlier change of this run did other than the preview predicted"),
                "/c there: {c_there}: {message}"
            );
        }
    }

    /// The plan gained the `on_change` of `web` after its preview. Its
    /// atoms change as approved, `/b` in epoch 1 and `/c` in epoch 2, and
    /// the change set holds no handler for either. `/b`'s change runs, and
    /// the run stops at epoch 2, where the handler is due, before any
    /// operation of that epoch. The handler is listed on each atom that
    /// fires it, and the message says that the plan was edited.
    #[test]
    fn a_plan_that_gained_an_on_change_stops_where_its_handlers_are_due_and_lists_each_atom_that_fires_them()
     {
        let preview = web_across_two_epochs(three_epochs_tree_with(vec![]), Writes::Off);
        let change_set = change_set_of(&stepped_to_its_end(preview, |atom| probed(atom, absent())));
        let approved = Approved::of(&change_set, &three_epochs_tree(), None, None)
            .expect("the change set is of this plan's atoms");
        let run = web_across_two_epochs(three_epochs_tree(), held_to(approved));
        let effects = stepped_to_its_end(run, |atom| probed(atom, absent()));

        let ran: Vec<AtomKey> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::RunOperation { atoms, .. } => Some(atoms.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(
            ran,
            [AtomKey::new("file", "/a"), AtomKey::new("file", "/b")]
        );
        let (resource_epoch, differences) = not_as_approved(&effects);
        let fires = |path| Unapproved {
            atom: AtomKey::new("file", path),
            difference: Difference::Handlers {
                item: "web".parse().expect("the test's path is one"),
            },
        };
        assert_eq!(
            (resource_epoch, differences.clone()),
            (2, vec![fires("/b"), fires("/c")]),
        );
        let message = crate::format_not_as_approved(resource_epoch, 3, &differences);
        assert!(
            message.contains(
                "Every atom that fires the `on_change` of web changed as approved, \
                 so the plan was edited since the preview"
            ),
            "{message}"
        );
    }

    /// A change set approves the plan it was made of. One of another plan
    /// approves no run: it is refused before the run starts, so before any
    /// probe.
    #[test]
    fn a_change_set_of_another_plan_is_refused() {
        let plan = |items: Vec<PlanTree<Resource>>| atoms(plain_branch(items));
        let change_set_of_plan = |tree: PlanTree<Atom>, epochs| {
            let preview = started(tree, epochs, requires(&[]), None, Writes::Off);
            change_set_of(&stepped_to_its_end(preview, |atom| probed(atom, absent())))
        };
        let a = || item("a", vec![handler_op()], &["/a"]);
        let change_set = change_set_of_plan(plan(vec![a()]), vec![vec![(2, file("/a"))]]);
        let refused = |tree: PlanTree<Atom>| {
            let refusal = Approved::of(&change_set, &tree, None, None).expect_err("another plan");
            refusal.to_string()
        };

        assert_eq!(
            refused(plan(vec![a(), item("b", vec![], &["/b"])])),
            "the plan holds the atom file:/b, and the change set has no answer for it",
        );
        assert_eq!(
            refused(plan(vec![])),
            "the change set answers for the atom file:/a, which the plan does not hold",
        );
        assert_eq!(
            refused(plan(vec![item("renamed", vec![handler_op()], &["/a"])])),
            "the plan declares the atom file:/a in other items than the change set lists for it",
        );
        assert_eq!(
            refused(plan(vec![item("a", vec![shell_op("false")], &["/a"])])),
            "the change set holds `on_change` operations for the item a, and the plan declares \
             others for it, or none",
        );
        assert_eq!(
            refused(plan(vec![item("a", vec![], &["/a"])])),
            "the change set holds `on_change` operations for the item a, and the plan declares \
             others for it, or none",
        );
        assert!(Approved::of(&change_set, &plan(vec![a()]), None, None).is_ok());
    }

    /// The part of [`handlers_tree`] that the names of `selection` cover,
    /// where `/c` requires `/a`.
    fn part_of_two_epochs(selection: &[&str]) -> Selected {
        let names: Vec<SelectionName> = selection
            .iter()
            .map(|name| name.parse().expect("the test's name is one"))
            .collect();
        select(&handlers_tree(), &requires(&[(6, 2)]), &names).expect("each name names an atom")
    }

    /// [`two_epochs_with_handlers`], as a run that covers `cover` alone.
    fn two_epochs_covering(cover: Selected, writes: Writes) -> (Run, Vec<Effect<Failure>>) {
        let epochs = vec![
            vec![(2, file("/a")), (4, file("/b"))],
            vec![(6, file("/c"))],
        ];
        started(
            handlers_tree(),
            epochs,
            requires(&[(6, 2)]),
            Some(cover),
            writes,
        )
    }

    /// The atoms `effects` ask a probe of, and then the atoms they ask an
    /// operation for, each in the order asked.
    fn probed_and_operated(effects: &[Effect<Failure>]) -> (Vec<usize>, Vec<String>) {
        let mut probed = Vec::new();
        let mut operated = Vec::new();
        for effect in effects {
            match effect {
                Effect::Probe { probes, .. } => probed.extend(probes.iter().map(|p| p.atom)),
                Effect::RunOperation { atoms, .. } => {
                    operated.extend(atoms.iter().map(AtomKey::to_string));
                }
                _ => {}
            }
        }
        (probed, operated)
    }

    /// A selection of `c` covers `/c` and `/a`, which it requires. `/b` is
    /// left out: no probe is asked for it, and the change set has no
    /// answer for it.
    #[test]
    fn a_preview_of_a_selection_answers_for_what_it_covers_and_marks_what_was_pulled_in() {
        let preview = two_epochs_covering(part_of_two_epochs(&["c"]), Writes::Off);

        let effects = stepped_to_its_end(preview, |atom| probed(atom, absent()));

        assert_eq!(probed_and_operated(&effects), (vec![2, 6], vec![]));
        let change_set = change_set_of(&effects);
        let selection: Vec<String> = change_set
            .selection()
            .iter()
            .map(SelectionName::to_string)
            .collect();
        assert_eq!(selection, ["c"]);
        let answers: Vec<(String, bool, bool)> = change_set
            .answers()
            .iter()
            .map(|answer| {
                (
                    answer.atom.to_string(),
                    answer.pulled_in,
                    answer.is_change(),
                )
            })
            .collect();
        assert_eq!(
            answers,
            [
                ("file:/a".to_string(), true, true),
                ("file:/c".to_string(), false, true),
            ]
        );
        // A handler fires as it would in a whole run, for the atoms that
        // are covered.
        let fired: Vec<String> = change_set
            .handlers()
            .iter()
            .map(|fired| fired.item.to_string())
            .collect();
        assert_eq!(fired, ["a", "c"]);
    }

    /// A selection of `c` covers `/c` and `/a`, which it requires. The run
    /// says so before its first probe, each atom by its key and `/a` as
    /// pulled in, and names `/b`, which it leaves out, in no event. An
    /// apply that asks, one held to the change set of that selection and
    /// a preview all say the same.
    #[test]
    fn a_run_of_a_selection_says_which_atoms_it_covers_before_its_first_probe() {
        let cover = || part_of_two_epochs(&["c"]);
        let preview = two_epochs_covering(cover(), Writes::Off);
        let change_set = change_set_of(&stepped_to_its_end(preview, |atom| probed(atom, absent())));
        let approved = Approved::of(&change_set, &handlers_tree(), Some(&cover()), None)
            .expect("the change set is of this plan and this selection");

        for writes in [asks(), held_to(approved), Writes::Off] {
            let said = format!("{writes:?}");
            let (_, opening) = two_epochs_covering(cover(), writes);
            assert_eq!(
                told(&opening),
                [
                    "RunCovers: file:/a (pulled in), file:/c",
                    "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a)",
                ],
                "{said}"
            );
        }
    }

    #[test]
    fn an_apply_held_to_a_selection_s_change_set_covers_what_the_preview_did_and_no_other_atom() {
        let cover = part_of_two_epochs(&["c"]);
        let preview = two_epochs_covering(cover.clone(), Writes::Off);
        let change_set = change_set_of(&stepped_to_its_end(preview, |atom| probed(atom, absent())));
        let approved = Approved::of(&change_set, &handlers_tree(), Some(&cover), None)
            .expect("the change set is of this plan and this selection");

        let run = two_epochs_covering(cover, held_to(approved));
        let effects = stepped_to_its_end(run, |atom| probed(atom, absent()));

        // Each covered atom's change, then its item's handler. `/b` would
        // change too, and is neither probed nor changed.
        assert_eq!(
            probed_and_operated(&effects),
            (
                vec![2, 6],
                vec![
                    "file:/a".to_string(),
                    "file:/a".to_string(),
                    "file:/c".to_string(),
                    "file:/c".to_string(),
                ]
            )
        );
        assert!(
            matches!(
                effects.last(),
                Some(Effect::End(Ending::Succeeded { had_changes: true }))
            ),
            "{:?}",
            told(&effects)
        );
    }

    /// A change set of a selection approves the part its names cover in
    /// the plan as it is, so it is held against that part and no other.
    #[test]
    fn a_selection_s_change_set_is_refused_where_it_does_not_answer_for_exactly_what_it_covers() {
        let preview = two_epochs_covering(part_of_two_epochs(&["c"]), Writes::Off);
        let change_set = change_set_of(&stepped_to_its_end(preview, |atom| probed(atom, absent())));
        let refused = |cover: Option<&Selected>| {
            Approved::of(&change_set, &handlers_tree(), cover, None)
                .expect_err("the change set covers another part")
                .to_string()
        };

        assert_eq!(
            refused(None),
            "the plan holds the atom file:/b, and the change set has no answer for it",
        );
        assert_eq!(
            refused(Some(&part_of_two_epochs(&["b", "c"]))),
            "the change set's selection covers the atom file:/b in the plan as it is, and the \
             change set has no answer for it",
        );
        assert_eq!(
            refused(Some(&part_of_two_epochs(&["a"]))),
            "the change set answers for the atom file:/c, which its selection does not cover in \
             the plan as it is",
        );
    }

    /// An item's handlers are due in the last epoch of an atom the run
    /// covers. In a whole run this item's would wait for `/later`, in
    /// epoch 1. A selection of `/first` alone leaves `/later` out, so
    /// they are due with `/first`, and epoch 1 has nothing to do.
    #[test]
    fn a_handler_is_due_in_the_last_epoch_of_an_atom_the_run_covers() {
        let tree = atoms(plain_branch(vec![item(
            "conf",
            vec![handler_op()],
            &["/first", "/later"],
        )]));
        let epochs = vec![vec![(2, file("/first"))], vec![(3, file("/later"))]];
        let requires = requires(&[(3, 2)]);
        let names = ["file:/first".parse().expect("a key")];
        let cover = select(&tree, &requires, &names).expect("the key names an atom");
        let (mut run, _) = started(tree, epochs, requires, Some(cover), asks());

        let asked = step(&mut run, probed(2, absent()));
        assert_eq!(
            asked[asked.len() - 2..],
            [
                "EpochReady 0: 1 of 1 atoms change, 1 handlers due",
                "-> ask, of epoch 0"
            ]
        );
        step(&mut run, Input::Approved);
        step(&mut run, Input::OperationDone(Ok(())));
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "HandlersSettled conf",
                "-> end: succeeded, with changes"
            ]
        );
    }

    #[test]
    fn a_run_of_no_epochs_ends_at_its_start_with_no_change() {
        let (_, opening) = started(
            atoms(plain_branch(vec![])),
            vec![],
            requires(&[]),
            None,
            asks(),
        );
        assert_eq!(told(&opening), ["-> end: succeeded, with no change"]);
    }

    #[test]
    #[should_panic(expected = "did not ask for")]
    fn an_input_the_run_did_not_ask_for_is_refused() {
        let (mut run, _) = two_epochs();
        step(&mut run, Input::Approved);
    }

    fn handler_op() -> Operation {
        shell_op("true")
    }

    /// A plan of three items in one epoch: `conf`, a file at `/a`; `web`,
    /// a container, which no machine that is not booted can hold; and
    /// `site`, a file at `/b` whose `on_change` starts a container. In the
    /// arena the items are 1, 3 and 5 and their atoms 2, 4 and 6.
    fn with_a_container() -> (PlanTree<Atom>, Vec<Vec<(usize, Resource)>>) {
        let container = Resource::Podman(lusid_resource::podman::PodmanResource::Absent {
            name: "web".into(),
            sudo: false,
        });
        let PlanTree::Branch { meta, .. } = item("web", vec![], &[]) else {
            unreachable!("an item is a branch");
        };
        let web = PlanTree::Branch {
            meta,
            children: vec![PlanTree::Leaf {
                meta: PlanMeta::default(),
                node: container.clone(),
            }],
        };
        let tree = atoms(plain_branch(vec![
            item("conf", vec![], &["/a"]),
            web,
            item("site", vec![starts_a_container()], &["/b"]),
        ]));
        let epochs = vec![vec![(2, file("/a")), (4, container), (6, file("/b"))]];
        (tree, epochs)
    }

    fn starts_a_container() -> Operation {
        Operation::Podman(
            lusid_operation::operations::podman::PodmanOperation::Start {
                name: "web".into(),
                sudo: false,
            },
        )
    }

    /// Start a run of [`with_a_container`] on `machine`, covering the
    /// items `names` name, or the whole plan with none, and say what it
    /// opens with.
    fn opened_with_a_container(machine: Machine, names: &[&str], writes: Writes) -> Vec<String> {
        let (tree, epochs) = with_a_container();
        let requires = requires(&[]);
        let cover = (!names.is_empty()).then(|| {
            let names: Vec<SelectionName> = names
                .iter()
                .map(|name| name.parse().expect("a name"))
                .collect();
            select(&tree, &requires, &names).expect("each name names an atom")
        });
        let (_, effects) = begun::<Failure>(
            Planned {
                tree,
                epochs,
                requires,
                forget: BTreeSet::new(),
            },
            cover,
            writes,
            Vec::new(),
            Redactor::empty(),
            machine,
        );
        told(&effects)
    }

    #[test]
    fn an_offline_run_that_covers_what_cannot_be_applied_there_ends_as_it_starts_with_no_probe() {
        let refused = format!(
            "-> end: refused offline: web in test.lusid (podman@user:web); \
             site in test.lusid (its on_change operation {})",
            starts_a_container()
        );
        for writes in [asks(), Writes::Off] {
            assert_eq!(
                opened_with_a_container(Machine::Offline, &[], writes),
                [refused.as_str()]
            );
        }
    }

    /// An atom a selection leaves out raises nothing, and neither does
    /// the `on_change` of an item whose atoms are all left out.
    #[test]
    fn an_offline_run_whose_selection_leaves_out_what_cannot_be_applied_there_runs() {
        let opened = opened_with_a_container(Machine::Offline, &["conf"], asks());
        assert_eq!(opened[0], "RunCovers: file:/a");
        assert!(
            opened.iter().all(|line| !line.starts_with("-> end")),
            "{opened:?}"
        );
        assert!(
            opened
                .iter()
                .any(|line| line.contains("file:/a") && line.contains("probe")),
            "the run probes what it covers: {opened:?}"
        );
    }

    #[test]
    fn an_item_whose_on_change_is_a_podman_operation_is_refused_offline_where_the_run_covers_it() {
        let refused = format!(
            "-> end: refused offline: site in test.lusid (its on_change operation {})",
            starts_a_container()
        );
        assert_eq!(
            opened_with_a_container(Machine::Offline, &["site"], asks()),
            [refused.as_str()]
        );
    }

    #[test]
    fn a_run_on_a_live_machine_asks_nothing_of_what_cannot_be_applied_offline() {
        let opened = opened_with_a_container(Machine::Live, &[], asks());
        assert!(
            opened.iter().all(|line| !line.starts_with("-> end")),
            "{opened:?}"
        );
        assert!(
            opened.iter().any(|line| line.contains("podman@user:web")),
            "the container is probed: {opened:?}"
        );
    }

    /// A run of a plan of four items in one epoch: `conf`, a file at
    /// `/a`, `tools`, a Homebrew formula and a cask, `upgrade`, an
    /// upgrade of every package Homebrew holds, and `refresh`, a refresh
    /// of Homebrew. It covers the items `names` name, or the whole plan
    /// with none, of `side` where it is told one.
    fn started_with_brew(names: &[&str], side: Option<Side>) -> Run {
        use lusid_resource::brew::{BrewKind, BrewResource};
        use lusid_resource::brew_refresh::BrewRefreshResource;
        use lusid_resource::brew_upgrade::BrewUpgradeResource;

        let brew = |package: &str, kind| {
            let package = package.to_owned();
            Resource::Brew(BrewResource::Present { package, kind })
        };
        let (formula, cask) = (
            brew("wget", BrewKind::Formula),
            brew("docker", BrewKind::Cask),
        );
        let every = Resource::BrewUpgrade(BrewUpgradeResource {});
        let homebrew = Resource::BrewRefresh(BrewRefreshResource {});
        let leaf = |node: &Resource| PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: node.clone(),
        };
        let item_of = |id: &str, nodes: &[&Resource]| {
            let PlanTree::Branch { meta, .. } = item(id, vec![], &[]) else {
                unreachable!("an item is a branch");
            };
            PlanTree::Branch {
                meta,
                children: nodes.iter().map(|node| leaf(node)).collect(),
            }
        };
        let tools = item_of("tools", &[&formula, &cask]);
        let upgrade = item_of("upgrade", &[&every]);
        let refresh = item_of("refresh", &[&homebrew]);
        let conf = item("conf", vec![], &["/a"]);
        let tree = atoms(plain_branch(vec![conf, tools, upgrade, refresh]));
        let epochs = vec![vec![
            (2, file("/a")),
            (4, formula),
            (5, cask),
            (7, every),
            (9, homebrew),
        ]];
        let requires = requires(&[]);
        let cover = (!names.is_empty()).then(|| {
            let names: Vec<SelectionName> = names
                .iter()
                .map(|name| name.parse().expect("a name"))
                .collect();
            select(&tree, &requires, &names).expect("each name names an atom")
        });
        let sided = side.map(|side| Sided::of(side, &epochs));
        let planned = Planned {
            tree,
            epochs,
            requires,
            forget: BTreeSet::new(),
        };
        let (run, _) = Run::start::<Failure>(
            planned,
            cover,
            sided,
            asks(),
            Vec::new(),
            Redactor::empty(),
            Machine::Live,
        );
        run
    }

    /// Homebrew refuses root, so a worker that is root is refused each
    /// `brew` atom, each `brew-upgrade` atom and each `brew-refresh`
    /// atom its run covers, by its item and its key. A worker that is
    /// not root is refused nothing, and neither is a root worker's run
    /// that leaves those items out, by its selection or as a run of the
    /// machine's side. The driver asks as the run starts, before it asks
    /// for a probe (`run` in `lib.rs`).
    #[test]
    fn a_worker_that_is_root_is_refused_each_brew_atom_each_brew_upgrade_atom_and_each_brew_refresh_atom_its_run_covers_by_its_item_and_its_key()
     {
        let run = started_with_brew(&[], None);
        let refused = crate::never_as_root(true, &run);
        let error = crate::ApplyError::NeverAsRoot { refused };
        assert_eq!(
            error.to_string(),
            "this run's worker is root, and the plan holds what never runs as root: tools in \
             test.lusid (brew:formula/wget); tools in test.lusid (brew:cask/docker); upgrade \
             in test.lusid (brew-upgrade:packages); refresh in test.lusid \
             (brew-refresh:homebrew). Nothing was probed. Homebrew refuses root, so a `brew`, a \
             `brew-refresh` and a `brew-upgrade` item are applied by a run as the user who owns \
             Homebrew: start lusid as that user, or name the rest of the plan with `--select`"
        );

        let refused = |worker_is_root, names: &[&str], side| {
            let run = started_with_brew(names, side);
            let refused = crate::never_as_root(worker_is_root, &run);
            let keys = refused.iter().map(|refused| refused.key.to_string());
            keys.collect::<Vec<String>>()
        };
        let both = ["brew:formula/wget", "brew:cask/docker"];
        let all = [
            both[0],
            both[1],
            "brew-upgrade:packages",
            "brew-refresh:homebrew",
        ];
        assert_eq!(refused(false, &[], None), [] as [&str; 0]);
        assert_eq!(refused(true, &["conf"], None), [] as [&str; 0]);
        assert_eq!(refused(true, &[], Some(Side::Machine)), [] as [&str; 0]);
        assert_eq!(refused(true, &["tools"], None), both);
        assert_eq!(refused(true, &["upgrade"], None), all[2..3]);
        assert_eq!(refused(true, &["refresh"], None), all[3..]);
        assert_eq!(refused(true, &[], Some(Side::User)), all);
    }

    /// On a locked machine a run that covers a `brew-upgrade` item is
    /// refused by the item's name, before any probe: no lock holds a
    /// package of Homebrew's. A run that leaves the item out is not.
    #[test]
    fn a_locked_machine_s_run_that_covers_a_brew_upgrade_item_is_refused_by_its_name_before_any_probe()
     {
        let mut run = started_with_brew(&["upgrade"], None);
        let held: Vec<Effect<Failure>> = run.pinned_to(Vec::new());
        assert_eq!(
            told(&held),
            [
                "-> end: not pinned: fetches [upgrade in test.lusid (brew-upgrade:packages): a \
              lock holds no package of its type yet: leave the item out of a locked machine's \
              plan], sources []"
            ],
        );

        let mut run = started_with_brew(&["conf"], None);
        let held: Vec<Effect<Failure>> = run.pinned_to(Vec::new());
        assert_eq!(told(&held), Vec::<String>::new());
    }

    /// On a locked machine a run that covers a `brew-refresh` item is
    /// refused by the item's name, before any probe: a refresh fetches
    /// what nothing pins, and no lock holds a package of Homebrew's. A
    /// run that leaves the item out is not.
    #[test]
    fn a_locked_machine_s_run_that_covers_a_brew_refresh_item_is_refused_by_its_name_before_any_probe()
     {
        let mut run = started_with_brew(&["refresh"], None);
        let held: Vec<Effect<Failure>> = run.pinned_to(Vec::new());
        assert_eq!(
            told(&held),
            [
                "-> end: not pinned: fetches [refresh in test.lusid (brew-refresh:homebrew): a \
              lock holds no package of its type yet: leave the item out of a locked machine's \
              plan], sources []"
            ],
        );

        let mut run = started_with_brew(&["conf"], None);
        let held: Vec<Effect<Failure>> = run.pinned_to(Vec::new());
        assert_eq!(told(&held), Vec::<String>::new());
    }

    fn restarts_nginx() -> Operation {
        Operation::Systemd(
            lusid_operation::operations::systemd::SystemdOperation::Restart {
                name: "nginx.service".into(),
                user: false,
            },
        )
    }

    /// A unit wanted enabled and running, of the system's instance or of
    /// a user's own.
    fn unit(name: &str, user: bool) -> Resource {
        Resource::Systemd(lusid_resource::systemd::SystemdResource {
            name: name.into(),
            enabled: Some(true),
            active: Some(true),
            user,
        })
    }

    /// What a unit's probe finds: `active` is `None` where the machine is
    /// not booted.
    fn unit_found(enabled: bool, active: Option<bool>) -> ResourceState {
        ResourceState::Systemd(lusid_resource::systemd::SystemdState { enabled, active })
    }

    /// A run on `machine` of a plan of two items in one epoch: `conf`, a
    /// file at `/a` whose `on_change` restarts nginx and then runs
    /// `true`; and `unit`, which is `wanted`. In the arena the items are 1
    /// and 3 and their atoms 2 and 4.
    fn with_a_unit(
        machine: Machine,
        wanted: Resource,
        writes: Writes,
    ) -> (Run, Vec<Effect<Failure>>) {
        let epochs = vec![vec![(2, file("/a")), (4, wanted.clone())]];
        begun(
            Planned {
                tree: with_a_unit_tree(wanted),
                epochs,
                requires: requires(&[]),
                forget: BTreeSet::new(),
            },
            None,
            writes,
            Vec::new(),
            Redactor::empty(),
            machine,
        )
    }

    /// The tree of [`with_a_unit`].
    fn with_a_unit_tree(wanted: Resource) -> PlanTree<Atom> {
        let PlanTree::Branch { meta, .. } = item("unit", vec![], &[]) else {
            unreachable!("an item is a branch");
        };
        let unit = PlanTree::Branch {
            meta,
            children: vec![PlanTree::Leaf {
                meta: PlanMeta::default(),
                node: wanted,
            }],
        };
        atoms(plain_branch(vec![
            item("conf", vec![restarts_nginx(), handler_op()], &["/a"]),
            unit,
        ]))
    }

    /// Whether a run on `machine` of a plan of the one atom `wanted` has
    /// a privileged step.
    fn privileged_with(machine: Machine, wanted: Resource, writes: Writes) -> bool {
        let PlanTree::Branch { meta, .. } = item("only", vec![], &[]) else {
            unreachable!("an item is a branch");
        };
        let only = PlanTree::Branch {
            meta,
            children: vec![PlanTree::Leaf {
                meta: PlanMeta::default(),
                node: wanted.clone(),
            }],
        };
        let (run, _): (Run, Vec<Effect<Failure>>) = begun(
            Planned {
                tree: atoms(plain_branch(vec![only])),
                epochs: vec![vec![(2, wanted)]],
                requires: requires(&[]),
                forget: BTreeSet::new(),
            },
            None,
            writes,
            Vec::new(),
            Redactor::empty(),
            machine,
        );
        run.has_privileged_step()
    }

    /// A file under `sudo: true`, which is probed and changed under `sudo`.
    fn file_under_sudo() -> Resource {
        Resource::File(FileResource::Present {
            mode: None,
            owner: Default::default(),
            path: FilePath::new("/etc/a"),
            sudo: true,
        })
    }

    /// The driver authenticates a run to `sudo` before its first effect
    /// where this says so, and starts no `sudo` for it where it does not.
    #[test]
    fn a_run_has_a_privileged_step_where_what_it_covers_is_probed_or_changed_under_sudo_and_a_preview_only_where_it_is_probed_under_it()
     {
        let system_unit = || unit("nginx.service", false);
        let own_unit = || unit("syncthing.service", true);

        // An item under `sudo: true`: its probe runs under `sudo`.
        assert!(privileged_with(Machine::Live, file_under_sudo(), asks()));
        assert!(privileged_with(
            Machine::Live,
            file_under_sudo(),
            Writes::Off
        ));
        // A type that is changed under `sudo` and probed without it.
        assert!(privileged_with(Machine::Live, system_unit(), asks()));
        assert!(!privileged_with(Machine::Live, system_unit(), Writes::Off));
        // Neither.
        assert!(!privileged_with(Machine::Live, file("/a"), asks()));
        assert!(!privileged_with(Machine::Live, own_unit(), asks()));
        // Nothing is wrapped in `sudo` on a machine that is not booted.
        assert!(!privileged_with(
            Machine::Offline,
            file_under_sudo(),
            asks()
        ));
        assert!(!privileged_with(
            Machine::Offline,
            system_unit(),
            Writes::Off
        ));
    }

    /// The plan of [`with_a_unit`] holds a file with no `sudo: true` whose
    /// `on_change` restarts a unit of the system's, under `sudo`.
    #[test]
    fn an_apply_has_a_privileged_step_where_an_on_change_operation_it_can_fire_runs_under_sudo_and_a_preview_of_it_has_none()
     {
        let own_unit = || unit("syncthing.service", true);
        let (apply, _) = with_a_unit(Machine::Live, own_unit(), asks());
        assert!(apply.has_privileged_step());
        let (preview, _) = with_a_unit(Machine::Live, own_unit(), Writes::Off);
        assert!(!preview.has_privileged_step());
    }

    /// A plan of two items of one file each, in one epoch, as a run told
    /// `side` that covers what `names` name, and the whole plan with
    /// none: `conf`, whose file `/a` (2) needs no root, and `unit`, whose
    /// file `/etc/a` (4) is under `sudo: true`. `handlers` are those of
    /// `conf`. The run is started, and waits on its set.
    fn of_two_sides(
        side: Option<Side>,
        names: &[&str],
        handlers: Vec<Operation>,
        writes: Writes,
    ) -> (Run, Vec<Effect<Failure>>) {
        of_two_sides_where(side, names, handlers, writes, false)
    }

    /// [`of_two_sides`], where `conf_requires_unit` says that `/a`
    /// requires `/etc/a`, which is then in the epoch before it.
    fn of_two_sides_where(
        side: Option<Side>,
        names: &[&str],
        handlers: Vec<Operation>,
        writes: Writes,
        conf_requires_unit: bool,
    ) -> (Run, Vec<Effect<Failure>>) {
        let PlanTree::Branch { meta, .. } = item("unit", vec![], &[]) else {
            unreachable!("an item is a branch");
        };
        let unit = PlanTree::Branch {
            meta,
            children: vec![PlanTree::Leaf {
                meta: PlanMeta::default(),
                node: file_under_sudo(),
            }],
        };
        let tree = atoms(plain_branch(vec![item("conf", handlers, &["/a"]), unit]));
        let (epochs, requires) = match conf_requires_unit {
            true => (
                vec![vec![(4, file_under_sudo())], vec![(2, file("/a"))]],
                requires(&[(2, 4)]),
            ),
            false => (
                vec![vec![(2, file("/a")), (4, file_under_sudo())]],
                requires(&[]),
            ),
        };
        let names: Vec<SelectionName> = names
            .iter()
            .map(|name| name.parse().expect("the test's name is one"))
            .collect();
        let cover = (!names.is_empty())
            .then(|| select(&tree, &requires, &names).expect("each name names an atom"));
        let sided = side.map(|side| Sided::of(side, &epochs));
        Run::start(
            Planned {
                tree,
                epochs,
                requires,
                forget: BTreeSet::new(),
            },
            cover,
            sided,
            writes,
            Vec::new(),
            Redactor::empty(),
            Machine::Live,
        )
    }

    /// A run told a side leaves each atom of the other: it says which as
    /// it opens, before any probe, and asks no probe and no operation
    /// for one, an apply and a preview alike. The machine's side is what
    /// is probed or changed under `sudo`, and the user's the rest. A run
    /// told no side says nothing and probes both. A preview's change set
    /// holds the side and no answer for an atom that was left.
    #[test]
    fn a_run_of_a_side_leaves_each_atom_of_the_other_with_no_probe_and_says_so_before_its_first_probe()
     {
        let opened = |side: Option<Side>, writes: Writes| {
            let (mut run, mut effects) = of_two_sides(side, &[], vec![], writes);
            if side == Some(Side::User) {
                let refused: Vec<Effect<Failure>> = run.of_a_user();
                assert_eq!(told(&refused), [] as [&str; 0], "nothing is refused");
            }
            let privileged = run.has_privileged_step();
            effects.extend(run.begin(Some(Vec::new()), &Others::default()));
            (told(&effects), privileged, run)
        };
        for writes in [asks(), Writes::Off] {
            let (machine_s, privileged, _) = opened(Some(Side::Machine), writes);
            assert_eq!(
                machine_s,
                [
                    "RunLeaves, of the side machine: file:/a",
                    "-> probe, of epoch 0: 4 (ResourceStatesNodeStart file:/etc/a)",
                ],
            );
            assert!(privileged, "the machine's side starts sudo");
        }
        for writes in [asks(), Writes::Off] {
            let (user_s, privileged, _) = opened(Some(Side::User), writes);
            assert_eq!(
                user_s,
                [
                    "RunLeaves, of the side user: file:/etc/a",
                    "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a)",
                ],
            );
            assert!(!privileged, "the user's side starts no sudo");
        }
        let (both, _, _) = opened(None, asks());
        assert_eq!(
            both,
            [
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), \
                 4 (ResourceStatesNodeStart file:/etc/a)"
            ],
        );

        let (_, _, mut preview) = opened(Some(Side::User), Writes::Off);
        let ended: Vec<Effect<Failure>> = preview.step(probed(2, present()));
        let change_set = change_set_of(&ended);
        assert_eq!(change_set.side(), Some(Side::User));
        let answered: Vec<String> = change_set
            .answers()
            .iter()
            .map(|answer| answer.atom.to_string())
            .collect();
        assert_eq!(answered, ["file:/a"]);
    }

    /// A side wins over a selection: an atom of the other side is left
    /// though a name names it, and the run says what its selection
    /// covers and then what its side leaves of that. One thing is
    /// refused and not left: a user's own run that a name asks for what
    /// needs root, before it is handed its set, a preview as an apply.
    #[test]
    fn a_side_wins_over_a_selection_and_a_user_s_run_asked_by_name_for_what_needs_root_is_refused_before_it_begins()
     {
        let (mut machine_s, mut opened) =
            of_two_sides(Some(Side::Machine), &["conf"], vec![], asks());
        opened.extend(machine_s.begin(Some(Vec::new()), &Others::default()));
        let opened = told(&opened);
        assert_eq!(
            opened[..2],
            [
                "RunCovers: file:/a",
                "RunLeaves, of the side machine: file:/a"
            ],
        );
        assert!(
            opened.iter().all(|effect| !effect.contains("-> probe")),
            "{opened:?}"
        );

        for writes in [asks(), Writes::Off] {
            let (mut user_s, opened) =
                of_two_sides(Some(Side::User), &["unit", "conf"], vec![], writes);
            assert_eq!(
                told(&opened),
                [
                    "RunCovers: file:/a, file:/etc/a",
                    "RunLeaves, of the side user: file:/etc/a"
                ],
            );
            let refused: Vec<Effect<Failure>> = user_s.of_a_user();
            assert_eq!(
                told(&refused),
                ["-> end: needs root: unit in test.lusid (file:/etc/a)"],
            );
        }

        // An atom of the machine's side that a named atom requires, and
        // that no name names, is left with nothing refused: the user's
        // atom is probed with no wait on it.
        let (mut user_s, mut opened) =
            of_two_sides_where(Some(Side::User), &["conf"], vec![], asks(), true);
        assert_eq!(told(&user_s.of_a_user()), [] as [&str; 0]);
        opened.extend(user_s.begin(Some(Vec::new()), &Others::default()));
        let opened = told(&opened);
        assert_eq!(
            opened[..2],
            [
                "RunCovers: file:/a, file:/etc/a (pulled in)",
                "RunLeaves, of the side user: file:/etc/a"
            ],
        );
        let probes: Vec<&String> = opened.iter().filter(|e| e.contains("-> probe")).collect();
        assert_eq!(probes.len(), 1, "{opened:?}");
        assert!(
            probes[0].contains("2 (ResourceStatesNodeStart file:/a)"),
            "{opened:?}"
        );
        assert!(!probes[0].contains("file:/etc/a"), "{opened:?}");
    }

    /// A user's own run starts no `sudo`. An atom that needs root is the
    /// machine's side, which the run leaves with nothing refused. An
    /// item of the user's side whose `on_change` runs under `sudo` is of
    /// both sides at once, and ends the run as it is said to be a
    /// user's, before it is handed its set: a preview as an apply, the
    /// operation named by its item. A run that holds none goes on, and
    /// is refused a removal its set says to make under `sudo`, with
    /// nothing forgotten.
    #[test]
    fn a_user_s_run_is_refused_an_on_change_under_sudo_of_an_item_it_covers_before_it_begins_and_a_removal_its_set_says_to_make_under_sudo()
     {
        for writes in [asks(), Writes::Off] {
            let handlers = vec![restarts_nginx(), handler_op()];
            let (mut run, _) = of_two_sides(Some(Side::User), &[], handlers, writes);
            let refused: Vec<Effect<Failure>> = run.of_a_user();
            assert_eq!(
                told(&refused),
                [
                    "-> end: needs root: conf in test.lusid (its on_change operation \
                     Systemd::Restart(nginx.service))"
                ],
            );
        }

        let (mut run, _) = of_two_sides(Some(Side::User), &[], vec![], asks());
        assert_eq!(told(&run.of_a_user()), [] as [&str; 0]);
        let set = vec![
            held("file:/a", "a", MADE),
            held("file:/found", "old", FOUND),
            held_requiring("file:/etc/gone", &[], true),
        ];
        let begun: Vec<Effect<Failure>> = run.begin(Some(set), &Others::default());
        assert_eq!(
            told(&begun),
            ["-> end: needs root: file:/etc/gone, which the run's set says to remove under sudo"],
        );
    }

    /// The refusal of a run of the machine's side that `sudo` granted
    /// nothing names each thing of that side the run covers, and nothing
    /// of the user's.
    #[test]
    fn a_run_of_the_machine_s_side_names_each_thing_it_covers_that_needs_root() {
        let handlers = vec![restarts_nginx(), handler_op()];
        let (run, _) = of_two_sides(Some(Side::Machine), &[], handlers, asks());
        let needs: Vec<String> = run
            .covers_what_needs_root()
            .iter()
            .map(NeedsRoot::to_string)
            .collect();
        assert_eq!(needs, ["unit in test.lusid (file:/etc/a)"]);
    }

    /// A side is what needs root, and not the mark `sudo: true` alone: a
    /// unit of the system's, which is probed as the user and changed
    /// under `sudo`, is the machine's with no mark, and a unit of a
    /// user's own instance is the user's.
    #[test]
    fn an_atom_that_is_changed_under_sudo_with_no_mark_is_the_machine_s_side() {
        assert_eq!(side_of(&unit("nginx.service", false)), Side::Machine);
        assert_eq!(side_of(&unit("syncthing.service", true)), Side::User);
    }

    const NOT_STARTED: &str = "ResourceLeftOffline systemd:nginx.service: \
        not started: nothing can start on a machine that is not booted";

    #[test]
    fn offline_a_unit_wanted_active_gives_no_operation_and_the_run_and_the_change_set_say_nothing_can_start()
     {
        // The unit is enabled already, so nothing of it changes.
        let nginx = || unit("nginx.service", false);
        let (mut run, _) = with_a_unit(Machine::Offline, nginx(), asks());
        step(&mut run, probed(2, present()));
        assert_eq!(
            step(&mut run, probed(4, unit_found(true, None))),
            [
                "ResourceStatesNodeComplete file:/a: Present",
                "ResourceChangesNode file:/a: no change",
                "ResourceStatesNodeComplete systemd:nginx.service: \
                 Systemd(enabled = true, active = not read)",
                NOT_STARTED,
                "ResourceChangesNode systemd:nginx.service: no change",
                "-> end: succeeded, with no change",
            ]
        );

        // A unit that is not enabled is enabled, and no more.
        let (mut run, _) = with_a_unit(Machine::Offline, nginx(), asks());
        step(&mut run, probed(2, present()));
        let diffed = run.step(probed(4, unit_found(false, None)));
        assert!(told(&diffed).contains(&NOT_STARTED.to_owned()));
        assert_eq!(
            asked(&diffed).change_labels[0].summary,
            "Systemd::enable(nginx.service)"
        );
        let enabling: Vec<Effect<Failure>> = run.step(Input::Approved);
        let run_for: Vec<String> = enabling
            .iter()
            .filter_map(|effect| match effect {
                Effect::RunOperation { operation, .. } => Some(operation.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(run_for, ["Systemd::Enable(nginx.service)"]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 0.0",
                "-> end: succeeded, with changes"
            ]
        );

        // A preview says the same of each, in its events and its change set.
        for enabled in [true, false] {
            let (mut run, _) = with_a_unit(Machine::Offline, nginx(), Writes::Off);
            step(&mut run, probed(2, present()));
            let ended = run.step(probed(4, unit_found(enabled, None)));
            assert!(told(&ended).contains(&NOT_STARTED.to_owned()));
            let change_set = change_set_of(&ended);
            let answer = change_set
                .answer(&"systemd:nginx.service".parse().unwrap())
                .expect("the unit is answered for");
            assert_eq!(answer.left_offline, Some(Left::Start));
            assert_eq!(answer.is_change(), !enabled);
            let file = change_set.answer(&"file:/a".parse().unwrap()).unwrap();
            assert_eq!(file.left_offline, None);
        }
    }

    #[test]
    fn offline_a_fired_systemd_operation_runs_no_command_and_is_shown_as_nothing_to_do() {
        let nginx = || unit("nginx.service", false);
        let (mut run, _) = with_a_unit(Machine::Offline, nginx(), asks());
        step(&mut run, probed(4, unit_found(true, None)));
        let diffed = run.step(probed(2, absent()));
        let fired = &asked(&diffed).handlers[0];
        let runs: Vec<String> = fired.runs().map(ToString::to_string).collect();
        assert_eq!(runs, ["Command(true)"]);
        assert_eq!(fired.operations.len(), 2, "as the plan declares them");
        let left: Vec<String> = fired.left_offline.iter().map(ToString::to_string).collect();
        assert_eq!(left, ["Systemd::Restart(nginx.service)"]);

        step(&mut run, Input::Approved);
        let fires = run.step(Input::OperationDone(Ok(())));
        assert_eq!(
            told(&fires),
            [
                "OperationApplyComplete 0.0",
                "OperationsLeftOffline, of epoch 0: Systemd::Restart(nginx.service)",
                "OperationsApplyEpochAdded 1: epoch 0, OnChange, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ]
        );
        assert_eq!(commands(&fires), ["true"]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "HandlersSettled conf",
                "-> end: succeeded, with changes"
            ]
        );

        // A preview's change set holds the handler the same way.
        let (mut run, _) = with_a_unit(Machine::Offline, nginx(), Writes::Off);
        step(&mut run, probed(4, unit_found(true, None)));
        let change_set = change_set_of(&run.step(probed(2, absent())));
        let fired = &change_set.handlers()[0];
        assert_eq!(fired.operations.len(), 2);
        assert_eq!(fired.left_offline.len(), 1);
        assert_eq!(fired.runs().count(), 1);

        // An apply held to that change set goes on with nothing asked,
        // and starts the one operation the change set says it would.
        let approved =
            Approved::of(&change_set, &with_a_unit_tree(nginx()), None, None).expect("of the plan");
        let (mut run, _) = with_a_unit(Machine::Offline, nginx(), held_to(approved));
        step(&mut run, probed(4, unit_found(true, None)));
        let diffed = run.step(probed(2, absent()));
        assert!(
            !told(&diffed)
                .iter()
                .any(|line| line.starts_with("-> end") || line.contains("ask")),
            "{:?}",
            told(&diffed)
        );
        let fires = run.step(Input::OperationDone(Ok(())));
        assert_eq!(commands(&fires), ["true"]);
    }

    /// `conf` holds `/a` in epoch 0 and `/b` in epoch 1, and its one
    /// handler restarts nginx. `/a` changes, so the handler is due in
    /// epoch 1, where nothing changes: nothing would run, so nobody is
    /// asked, and the run still says what it left.
    #[test]
    fn offline_an_epoch_whose_handlers_are_all_nothing_to_do_asks_nothing_and_says_what_it_left() {
        let tree = plain_branch(vec![item("conf", vec![restarts_nginx()], &["/a", "/b"])]);
        let epochs = vec![vec![(2, file("/a"))], vec![(3, file("/b"))]];
        let (mut run, _) = begun::<Failure>(
            Planned {
                tree: atoms(tree),
                epochs,
                requires: requires(&[(3, 2)]),
                forget: BTreeSet::new(),
            },
            None,
            asks(),
            Vec::new(),
            Redactor::empty(),
            Machine::Offline,
        );
        step(&mut run, probed(2, absent()));
        step(&mut run, Input::Approved);
        step(&mut run, Input::OperationDone(Ok(())));
        assert_eq!(
            step(&mut run, probed(3, present())),
            [
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "OperationsLeftOffline, of epoch 1: Systemd::Restart(nginx.service)",
                "-> end: succeeded, with changes",
            ]
        );
    }

    /// On a machine that is not booted, a handler of a unit's restart
    /// alone is never owed: the run starts no operation of it. One that
    /// runs a command beside the restart is owed as on any machine, and
    /// a run stopped before the command leaves it so.
    #[test]
    fn offline_a_handler_that_is_all_nothing_to_do_is_never_owed_and_one_that_runs_a_command_is() {
        let of = |handlers: Vec<Operation>, machine: Machine| {
            let tree = plain_branch(vec![item("conf", handlers, &["/a", "/b"])]);
            let epochs = vec![vec![(2, file("/a"))], vec![(3, file("/b"))]];
            let (mut run, mut effects) = begun::<Failure>(
                Planned {
                    tree: atoms(tree),
                    epochs,
                    requires: requires(&[(3, 2)]),
                    forget: BTreeSet::new(),
                },
                None,
                asks(),
                Vec::new(),
                Redactor::empty(),
                machine,
            );
            effects.extend(run.step(probed(2, absent())));
            effects.extend(run.step(Input::Approved));
            effects.extend(run.step(Input::OperationDone(Ok(()))));
            effects.extend(run.step(Input::Canceled {
                by: AbortedBy::Signal,
            }));
            leaves_owed(&effects)
        };
        assert_eq!(
            of(vec![restarts_nginx()], Machine::Offline),
            [] as [&str; 0]
        );
        assert_eq!(
            of(vec![restarts_nginx(), handler_op()], Machine::Offline),
            ["conf"]
        );
        // On a live machine the restart runs, so it is owed.
        assert_eq!(of(vec![restarts_nginx()], Machine::Live), ["conf"]);
    }

    #[test]
    fn a_unit_of_a_user_s_own_instance_is_a_plan_error_offline_that_names_its_item() {
        for writes in [asks(), Writes::Off] {
            let (_, effects) =
                with_a_unit(Machine::Offline, unit("syncthing.service", true), writes);
            assert_eq!(
                told(&effects),
                ["-> end: refused offline: unit in test.lusid (systemd@user:syncthing.service)"]
            );
        }
    }

    /// The same plan and the same answers but for what a live probe
    /// reads: the unit is started, and the handler restarts nginx.
    #[test]
    fn on_a_live_machine_a_unit_is_started_and_a_fired_systemd_operation_runs() {
        let (mut run, _) = with_a_unit(Machine::Live, unit("nginx.service", false), asks());
        step(&mut run, probed(2, absent()));
        let diffed = run.step(probed(4, unit_found(true, Some(false))));
        assert!(
            told(&diffed)
                .iter()
                .all(|line| !line.contains("LeftOffline")),
            "{:?}",
            told(&diffed)
        );
        let summary = asked(&diffed);
        assert_eq!(
            summary.change_labels[1].summary,
            "Systemd::start(nginx.service)"
        );
        assert_eq!(summary.handlers[0].operations.len(), 2);
        assert!(summary.handlers[0].left_offline.is_empty());

        let mut effects = run.step(Input::Approved);
        let mut run_for = Vec::new();
        loop {
            let told = told(&effects);
            assert!(
                told.iter().all(|line| !line.contains("LeftOffline")),
                "{told:?}"
            );
            let Some(Effect::RunOperation { operation, .. }) = effects.last() else {
                break;
            };
            run_for.push(operation.to_string());
            effects = run.step(Input::OperationDone(Ok(())));
        }
        assert!(
            run_for.contains(&"Systemd::Start(nginx.service)".to_owned()),
            "{run_for:?}"
        );
        assert!(
            run_for.contains(&"Systemd::Restart(nginx.service)".to_owned()),
            "{run_for:?}"
        );
    }

    fn resource_leaf(path: &str) -> PlanTree<Resource> {
        PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: file(path),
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
    fn nearest_handler_branch_skips_intermediate_no_handler_branches() {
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
            nearest_handler_branch(leaf_idx, &parent_of, &flat),
            Some(handler_branch_idx),
        );
    }

    #[test]
    fn nearest_handler_branch_returns_nearest_not_outermost() {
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
            nearest_handler_branch(leaf_idx, &parent_of, &flat),
            Some(inner_handler_idx),
        );
    }

    #[test]
    fn nearest_handler_branch_returns_none_when_no_ancestor_has_handlers() {
        let tree = plain_branch(vec![resource_leaf("/a")]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        assert_eq!(nearest_handler_branch(1, &parent_of, &flat), None);
    }

    #[test]
    fn build_latest_epoch_records_max_epoch_per_handler_branch() {
        // Two atoms of one item with a handler, placed in epochs 0 and 2.
        let tree = plain_branch(vec![item("conf", vec![handler_op()], &["/a", "/b"])]);
        let flat: PlanFlatTree<Atom> = atoms(tree).into();

        // Arena layout: 0=root, 1=the item's branch, 2=leaf /a, 3=leaf /b.
        let epochs = vec![vec![(2, file("/a"))], vec![], vec![(3, file("/b"))]];

        let latest = build_latest_epoch_by_branch(&epochs, &build_handler_branches_of(&flat));
        assert_eq!(latest.get(&1), Some(&2), "branch's latest epoch is 2");
        assert_eq!(
            latest.len(),
            1,
            "only the handler-bearing branch is tracked"
        );
    }

    #[test]
    fn build_latest_epoch_skips_branches_without_handlers() {
        let tree = plain_branch(vec![item("conf", vec![], &["/a"])]);
        let flat: PlanFlatTree<Atom> = atoms(tree).into();

        let epochs = vec![vec![(2, file("/a"))]];
        let latest = build_latest_epoch_by_branch(&epochs, &build_handler_branches_of(&flat));
        assert!(latest.is_empty());
    }

    #[test]
    fn build_epoch_summary_truncates_long_change_lists() {
        let labels: Vec<ChangeLabel> = (0..MAX_CHANGE_LABELS + 5)
            .map(|i| ChangeLabel {
                atom: AtomKey::new("file", format!("/etc/foo-{i}")),
                kind: ChangeKind::Modified,
                summary: "modify".into(),
            })
            .collect();
        let total_labels = labels.len();
        let summary = build_epoch_summary(EpochAsk::Epoch, 20, total_labels, Vec::new(), labels);
        assert_eq!(summary.change_labels.len(), MAX_CHANGE_LABELS);
        assert_eq!(summary.truncated_count, 5);
        // atoms_changed mirrors the producer's count, not the truncated
        // list length, so the consumer can report "5 changes (showing 16)".
        assert_eq!(summary.atoms_changed, total_labels);
    }

    #[test]
    fn build_epoch_summary_under_cap_keeps_everything() {
        let labels = vec![ChangeLabel {
            atom: AtomKey::new("file", "/etc/foo"),
            kind: ChangeKind::Modified,
            summary: "modify".into(),
        }];
        let summary = build_epoch_summary(EpochAsk::Epoch, 1, 1, Vec::new(), labels);
        assert_eq!(summary.change_labels.len(), 1);
        assert_eq!(summary.truncated_count, 0);
    }

    fn shell_op(cmd: &str) -> Operation {
        Operation::Command(CommandOperation {
            command: cmd.to_string(),
            executor: CommandExecutor::Shell,
            sudo: false,
        })
    }

    #[test]
    fn tag_subtree_attaches_what_it_runs_for_to_every_leaf() {
        // Branch with two leaves: every descendant leaf inherits the same
        // atoms and items; branch metadata is preserved.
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
        let runs_for = RunsFor {
            atoms: BTreeSet::from([3, 4]),
            items: BTreeSet::from([1]),
        };
        let tagged = tag_subtree(&runs_for, subtree);
        let leaves = collect_leaves(&tagged);
        assert_eq!(leaves.len(), 2);
        for (leaf_runs_for, _) in &leaves {
            assert_eq!(leaf_runs_for, &runs_for);
        }
    }

    fn collect_leaves<T: Clone>(tree: &PlanTree<T>) -> Vec<T> {
        match tree {
            Tree::Leaf { node, .. } => vec![node.clone()],
            Tree::Branch { children, .. } => children.iter().flat_map(collect_leaves).collect(),
        }
    }

    /// A handler of the item whose branch is at `item`, fired by `atom`.
    fn handler_of(item: usize, atom: usize) -> RunsFor {
        RunsFor {
            atoms: BTreeSet::from([atom]),
            items: BTreeSet::from([item]),
        }
    }

    #[test]
    fn merge_with_attributions_unions_atoms_and_items_across_dedup() {
        // Two identical Command ops, handlers of two items fired by two
        // atoms, collapse to one merged op that runs for both items and
        // both atoms.
        let op = shell_op("reload nginx");
        let merged =
            merge_with_attributions(vec![(handler_of(0, 1), op.clone()), (handler_of(6, 7), op)]);
        assert_eq!(merged.len(), 1);
        let (runs_for, _) = &merged[0];
        assert_eq!(runs_for.atoms, BTreeSet::from([1, 7]));
        assert_eq!(runs_for.items, BTreeSet::from([0, 6]));
    }

    /// Two items whose handlers are two commands: each op keeps its own
    /// item and the atom that fired it.
    #[test]
    fn merge_with_attributions_keeps_each_item_on_the_op_written_alike_its_own() {
        let merged = merge_with_attributions(vec![
            (handler_of(0, 1), shell_op("reload a")),
            (handler_of(6, 7), shell_op("reload b")),
        ]);
        let runs_for: Vec<&RunsFor> = merged.iter().map(|(runs, _)| runs).collect();
        assert_eq!(runs_for, [&handler_of(0, 1), &handler_of(6, 7)]);
    }

    /// The merge folds two atoms' installs into one op written alike
    /// neither, and nothing says which op of the family took them: every
    /// op of the family runs for both, the update that one op is written
    /// alike as well as the install.
    #[test]
    fn merge_with_attributions_gives_the_atoms_of_an_op_folded_into_another_to_each_op_of_its_family()
     {
        let install = |package: &str| {
            Operation::Apt(AptOperation::Install {
                packages: vec![package.to_string()],
            })
        };
        let merged = merge_with_attributions(vec![
            (RunsFor::change_of(1), install("a")),
            (RunsFor::change_of(2), install("b")),
            (RunsFor::change_of(3), Operation::Apt(AptOperation::Update)),
            (RunsFor::change_of(4), shell_op("echo d")),
        ]);
        let runs_for: Vec<(String, BTreeSet<usize>)> = merged
            .into_iter()
            .map(|(runs, op)| (op.to_string(), runs.atoms))
            .collect();
        assert_eq!(
            runs_for,
            [
                ("Apt::Update".to_string(), BTreeSet::from([1, 2, 3])),
                (
                    "Apt::Install(packages = [a, b])".to_string(),
                    BTreeSet::from([1, 2])
                ),
                ("Command(echo d)".to_string(), BTreeSet::from([4])),
            ]
        );
    }

    #[test]
    fn merge_with_attributions_empty_input_is_empty_output() {
        let merged = merge_with_attributions(Vec::new());
        assert!(merged.is_empty());
    }

    /// [`two_epochs_started`], held to `list` and then begun over a set
    /// with no entry: the run, and every effect so far.
    fn two_epochs_listed(
        writes: Writes,
        list: List,
        handed: Option<&ChangeSet>,
    ) -> (Run, Vec<Effect<Failure>>) {
        let mut run = two_epochs_started(writes, &[]);
        let mut effects: Vec<Effect<Failure>> = run.listed(list, handed);
        if !matches!(effects.last(), Some(Effect::End(_))) {
            effects.extend(run.begin(Some(Vec::new()), &Others::default()));
        }
        (run, effects)
    }

    /// `/a` and `/c` are absent and `/b` is there, at every probe.
    fn a_and_c_absent(atom: usize) -> Input<Failure> {
        probed(atom, if atom == 4 { present() } else { absent() })
    }

    const ADDED: ChangeKind = ChangeKind::Added;

    /// An apply handed a change set is held to its machine's list whole,
    /// as the change set is read: one change off the list ends the run
    /// in that call, as its one effect, with the change named. No probe,
    /// no ask and no operation is asked for. A preview of the same
    /// machine sends its change set and then ends the same way.
    #[test]
    fn a_change_set_with_one_change_off_the_list_refuses_the_whole_run_names_that_change_and_starts_no_operation()
     {
        let change_set = a_and_c_would_change();
        let list = List::of(&[("file:/a", ADDED)]);
        let tree = atoms(plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![], &["/c"]),
        ]));
        let approved = Approved::of(&change_set, &tree, None, None).expect("of this plan");
        let (_, effects) = two_epochs_listed(held_to(approved), list.clone(), Some(&change_set));
        assert_eq!(
            told(&effects),
            ["-> end: off the list, by the whole change set: file:/c would be added"],
            "the refusal is the call's one effect",
        );

        let preview = two_epochs_listed(Writes::Off, list, None);
        let effects = stepped_to_its_end(preview, a_and_c_absent);
        assert_eq!(operated_for(&effects), Vec::<Vec<String>>::new());
        let said = told(&effects);
        assert_eq!(
            &said[said.len() - 2..],
            [
                "ChangeSet: file:/a changes; file:/b stands; file:/c changes, after an earlier change",
                "-> end: off the list, by the whole change set: file:/c would be added",
            ],
            "a preview of a listed machine sends its change set, then ends as the apply would",
        );
    }

    /// A change set whose every change is on the list runs as on a
    /// machine with no list: nothing is asked, and each change is made.
    #[test]
    fn a_change_set_whose_every_change_is_on_the_list_runs() {
        let change_set = a_and_c_would_change();
        let list = List::of(&[("file:/a", ADDED), ("file:/c", ADDED)]);
        let tree = atoms(plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![], &["/c"]),
        ]));
        let approved = Approved::of(&change_set, &tree, None, None).expect("of this plan");
        let apply = two_epochs_listed(held_to(approved), list.clone(), Some(&change_set));
        let effects = stepped_to_its_end(apply, a_and_c_absent);
        assert_eq!(operated_for(&effects), [["file:/a"], ["file:/c"]]);
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some("-> end: succeeded, with changes")
        );

        // A preview of it ends well too.
        let preview = two_epochs_listed(Writes::Off, list, None);
        let effects = stepped_to_its_end(preview, a_and_c_absent);
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some("-> end: succeeded, with no change")
        );
    }

    /// [`conf_then_c`], started and held to `list`, then begun.
    fn conf_then_c_listed(
        writes: Writes,
        list: List,
        handed: Option<&ChangeSet>,
        owed: &[&str],
    ) -> (Run, Vec<Effect<Failure>>) {
        let (mut run, mut effects) = Run::start(
            Planned {
                tree: conf_then_c_tree(),
                epochs: vec![vec![(2, file("/a"))], vec![(4, file("/c"))]],
                requires: requires(&[(4, 2)]),
                forget: BTreeSet::new(),
            },
            None,
            None,
            writes,
            carried(owed),
            Redactor::empty(),
            Machine::Live,
        );
        effects.extend(run.listed(list, handed));
        if !matches!(effects.last(), Some(Effect::End(_))) {
            effects.extend(run.begin(Some(Vec::new()), &Others::default()));
        }
        (run, effects)
    }

    /// A handler that would fire refuses the run, whatever the list
    /// holds: a list that holds every change of the change set refuses
    /// it all the same, for the handler alone. So do handlers an apply
    /// left owed, which fire though nothing changes.
    #[test]
    fn a_handler_that_would_fire_refuses_the_run_the_same_way_whatever_the_list_holds() {
        let every_change = List::of(&[
            ("file:/a", ADDED),
            ("file:/c", ADDED),
            ("file:/a", ChangeKind::Modified),
            ("file:/a", ChangeKind::Removed),
        ]);
        let preview = conf_then_c(Writes::Off, &[]);
        let change_set = change_set_of(&stepped_to_its_end(preview, |atom| {
            probed(atom, if atom == 2 { absent() } else { present() })
        }));
        let approved =
            Approved::of(&change_set, &conf_then_c_tree(), None, None).expect("of this plan");
        let (_, effects) = conf_then_c_listed(
            held_to(approved),
            every_change.clone(),
            Some(&change_set),
            &[],
        );
        assert_eq!(
            told(&effects),
            [
                "-> end: off the list, by the whole change set: the on_change of conf would fire, \
                 for file:/a: no list allows a handler"
            ],
        );

        // Owed handlers, in a preview that finds nothing to change.
        let preview = conf_then_c_listed(Writes::Off, every_change, None, &["conf"]);
        let effects = stepped_to_its_end(preview, |atom| probed(atom, present()));
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some(
                "-> end: off the list, by the whole change set: the on_change of conf would fire, \
                 for file:/a: no list allows a handler"
            ),
        );
    }

    /// An atom that cannot be probed is off every list: the run's whole
    /// change set answers unknown for it, and a list that holds every
    /// change at its key refuses the run, naming what the atom waits on.
    #[test]
    fn an_atom_that_cannot_be_probed_refuses_the_run_whatever_the_list_holds() {
        let list = List::of(&[
            ("file:/a", ADDED),
            ("file:/c", ADDED),
            ("file:/c", ChangeKind::Modified),
            ("file:/c", ChangeKind::Removed),
        ]);
        let preview = two_epochs_listed(Writes::Off, list, None);
        let effects = stepped_to_its_end(preview, |atom| match atom {
            2 => probed(2, absent()),
            6 => cannot_probe_yet(6),
            atom => probed(atom, present()),
        });
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some(
                "-> end: off the list, by the whole change set: file:/c cannot be probed until \
                 file:/a is applied: no list allows what cannot be probed"
            ),
        );
    }

    /// A plan of one item, `list`, whose file is the machine's list.
    fn the_list_s_own_file(writes: Writes, list: List) -> (Run, Vec<Effect<Failure>>) {
        let tree = atoms(plain_branch(vec![item(
            "list",
            vec![],
            &[crate::LIST_PATH],
        )]));
        let (mut run, mut effects) = Run::start(
            Planned {
                tree,
                epochs: vec![vec![(2, file(crate::LIST_PATH))]],
                requires: HashMap::new(),
                forget: BTreeSet::new(),
            },
            None,
            None,
            writes,
            Vec::new(),
            Redactor::empty(),
            Machine::Live,
        );
        effects.extend(run.listed(list, None));
        effects.extend(run.begin(Some(Vec::new()), &Others::default()));
        (run, effects)
    }

    /// A change to the list's own file refuses the run, though the list
    /// holds that very change: a list never allows its own writing.
    #[test]
    fn a_change_to_the_list_s_own_file_refuses_the_run_whatever_the_list_holds() {
        let key = format!("file:{}", crate::LIST_PATH);
        let list = List::of(&[
            (&key, ADDED),
            (&key, ChangeKind::Modified),
            (&key, ChangeKind::Removed),
        ]);
        let preview = the_list_s_own_file(Writes::Off, list.clone());
        let effects = stepped_to_its_end(preview, |atom| probed(atom, absent()));
        let refused = format!(
            "-> end: off the list, by the whole change set: {key} is the list's own file or a \
             directory above it: no list allows a change there"
        );
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some(refused.as_str())
        );
        // The file as the plan wants it is no change, and refuses nothing.
        let preview = the_list_s_own_file(Writes::Off, list);
        let effects = stepped_to_its_end(preview, |atom| probed(atom, present()));
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some("-> end: succeeded, with no change")
        );
    }

    /// A removal is held to the list as a change is, by its kind: a
    /// thing the plan stopped naming is removed only where the list
    /// holds its key as removed. Held with the whole change set, and
    /// again by an apply as it reads its removals, ahead of their ask.
    #[test]
    fn a_removed_change_is_checked_as_an_added_one_is() {
        let set = vec![held("file:/a", "a", MADE), held("file:/gone", "old", MADE)];
        let previewed = |list: List| {
            let mut preview = two_epochs_started(Writes::Off, &[]);
            let mut effects: Vec<Effect<Failure>> = preview.listed(list, None);
            effects.extend(preview.begin(Some(set.clone()), &Others::default()));
            stepped_to_its_end((preview, effects), |atom| probed(atom, present()))
        };
        let effects = previewed(List::of(&[("file:/gone", ADDED)]));
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some(
                "-> end: off the list, by the whole change set: file:/gone, which the plan \
                 stopped naming, would be removed"
            ),
        );
        let effects = previewed(List::of(&[("file:/gone", ChangeKind::Removed)]));
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some("-> end: succeeded, with no change")
        );

        // An apply with no change set, whose first pass held none: the
        // removal it reads again is off the list, and nobody is asked.
        let mut apply = two_epochs_started(asks(), &[]);
        let mut effects: Vec<Effect<Failure>> = apply.listed(List::of(&[]), None);
        effects.extend(apply.begin(Some(set.clone()), &Others::default()));
        let effects = stepped_to_its_end((apply, effects), |atom| probed(atom, present()));
        assert_eq!(operated_for(&effects), Vec::<Vec<String>>::new());
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some(
                "-> end: off the list, by the removals: file:/gone, which the plan stopped \
                 naming, would be removed"
            ),
        );
    }

    /// An epoch an apply finds with a change off the list, where the
    /// whole change set held none, ends the run before that epoch's ask
    /// and its first operation, and names the change. It comes ahead of
    /// the stop of an epoch that is not as approved. What the run did
    /// before stays done.
    #[test]
    fn an_epoch_found_with_a_change_off_the_list_where_the_whole_change_set_held_none_refuses_the_run_before_that_epoch_s_first_operation_and_names_the_change()
     {
        // The preview found `/c` there, so its change set holds one
        // change, on the list. The apply finds `/c` absent.
        let list = List::of(&[("file:/a", ADDED)]);
        let found = |atom| probed(atom, if atom == 2 { absent() } else { present() });
        let change_set = change_set_of(&stepped_to_its_end(two_epochs_with(Writes::Off), found));
        let tree = atoms(plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![], &["/c"]),
        ]));
        let approved = Approved::of(&change_set, &tree, None, None).expect("of this plan");
        let apply = two_epochs_listed(held_to(approved), list.clone(), Some(&change_set));
        let effects = stepped_to_its_end(apply, a_and_c_absent);
        assert_eq!(operated_for(&effects), [["file:/a"]]);
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some("-> end: off the list, by epoch 1: file:/c would be added"),
            "ahead of the stop of an epoch that is not as approved",
        );

        // An apply with no change set: the first epoch is asked about
        // and made, and the second is refused with nobody asked.
        let apply = two_epochs_listed(asks(), list, None);
        let effects = stepped(apply, a_and_c_absent, There::Yes);
        assert_eq!(operated_for(&effects), [["file:/a"]]);
        let asks = effects
            .iter()
            .filter(|effect| matches!(effect, Effect::AskApproval { .. }));
        assert_eq!(asks.count(), 1, "the refused epoch is not asked about");
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some("-> end: off the list, by epoch 1: file:/c would be added"),
        );
    }

    /// The first pass of a listed machine's apply is a preview that
    /// ends at its first failed probe, as the apply would, where a
    /// preview goes on: so that ending wins over a change off the list.
    /// An atom that cannot be probed yet is no failure there, and is
    /// off the list.
    #[test]
    fn the_first_pass_of_a_listed_apply_ends_at_a_failed_probe_as_the_apply_would_and_holds_an_unknown_as_off_the_list()
     {
        let first_pass = || {
            let mut pass = two_epochs_started(Writes::Off, &[]);
            let mut effects: Vec<Effect<Failure>> = pass.listed(List::of(&[]), None);
            pass.first_pass();
            effects.extend(pass.begin(Some(Vec::new()), &Others::default()));
            (pass, effects)
        };
        let effects = stepped_to_its_end(first_pass(), |atom| match atom {
            4 => failed_probe(4, "token"),
            atom => probed(atom, absent()),
        });
        assert_eq!(
            told(&effects).last().map(String::as_str),
            Some("-> end: the probe of file:/b failed"),
        );

        let effects = stepped_to_its_end(first_pass(), |atom| match atom {
            6 => cannot_probe_yet(6),
            atom => probed(atom, absent()),
        });
        let ended = told(&effects).pop().expect("the run ended");
        assert!(
            ended.starts_with("-> end: off the list, by the whole change set: ")
                && ended.contains("file:/c cannot be probed until file:/a is applied"),
            "{ended}"
        );
    }
}
