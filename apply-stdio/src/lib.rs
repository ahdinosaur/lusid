//! Wire protocol between `lusid-apply` (producer) and the `lusid` TUI (consumer).
//!
//! `lusid-apply` emits newline-delimited JSON [`AppUpdate`]s on stdout as the
//! pipeline progresses. The TUI deserializes each update and folds it into an
//! [`AppView`]: a per-leaf state machine over the atoms tree, plus the
//! operations apply pane.
//!
//! ## Wire shape
//!
//! Each line is a [`Sequenced`]: an event, the sequence number that
//! counts the lines of the run's stream, and when the line was written.
//! The first line is the stream's version, [`AppUpdate::StreamVersion`],
//! which holds [`STREAM_VERSION`]. The second says what the run is,
//! [`AppUpdate::RunStarted`].
//! A consumer reads the lines through a [`StreamReader`], which refuses a
//! version it does not know.
//!
//! Variants carry serde-derived domain types from `lusid-plan`,
//! `lusid-resource`, and `lusid-operation`. The consumer renders these to
//! display text on demand; the producer ships structured data only.
//!
//! ## Pipeline shape
//!
//! 0. [`AppUpdate::StreamVersion`], the first event of every run, then
//!    [`AppUpdate::RunStarted`]: the run's name, what it does with the plan,
//!    the plan file and the selection.
//! 1. Plan source -> [`AppUpdate::ResourceParams`] (full tree, one event).
//! 2. Resource expansion -> [`AppUpdate::ResourcesNode`] carrying the full
//!    atoms tree (one event, bracketed by `ResourcesStart` and
//!    `ResourcesComplete`). One leaf per resource atom, an [`Atom`]: its
//!    key, its paths and its resource. A key names one leaf: an atom that
//!    several items declare is sent once, under the first of them, with
//!    the path of each. No synthetic nodes for `on_change`
//!    handlers (those fire in the `OnChange` phase and appear only in the
//!    apply pane).
//!    A run of a part of the plan then says which atoms it covers,
//!    [`AppUpdate::RunCovers`], before its first probe. It sends no event
//!    more for an atom it leaves out.
//!    A run told a side then says which atoms it leaves to the other,
//!    [`AppUpdate::RunLeaves`], before its first probe too.
//!    An apply with no change set whose managed set gives removals makes
//!    them here, ahead of the first epoch: one ask,
//!    [`AppUpdate::EpochReady`] with [`EpochAsk::Removals`], then for
//!    each removal its operations, of the phase [`Phase::Removal`], and
//!    [`AppUpdate::Removal`], which says what came of it. A removed key
//!    is of no atom of the tree.
//! 3. Per resource epoch (in causality order):
//!    - state probe events for atoms in this epoch,
//!    - change events,
//!    - operations sub-tree events,
//!    - `Change` phase: per-internal-operation-epoch
//!      [`AppUpdate::OperationsApplyEpochAdded`] with merged change ops,
//!      then per-op apply events,
//!    - `OnChange` phase: handler ops for any plan item whose latest atom was
//!      in this epoch and which had at least one atom change. Same lifecycle
//!      events as the `Change` phase, advancing the same `op_epoch_index`
//!      counter.
//! 4. [`AppUpdate::RunEnded`], the last event of every run, which says how
//!    it ended. A run that fails before or between the steps above ends with
//!    it too. A probe that fails has no event of its own: this event's error
//!    names its atom.
//!
//! A preview is the same run with the writes off. Step 3 probes and diffs
//! every epoch and sends no confirm and no operation, and before step 4
//! comes [`AppUpdate::ChangeSet`], the [`ChangeSet`] of the whole plan.
//!
//! ## How an event names an atom
//!
//! Every event after the tree names an atom by its key, as `"apt:curl"`:
//! under `atom`, under `atoms` for a list, as a key of the map of
//! [`AppUpdate::PipelineInfo`], and as the scope of an operation's id
//! ([`lusid_plan::SubItemScope::Operations`]). The tree is the one event that holds an atom's paths, so
//! a reader that wants the path of an atom an event names looks the key up
//! in the tree. A key and a path hold from run to run of one plan. No
//! event holds an atom's place in the tree, which moves when an item is
//! added or dropped.
//!
//! An operation is no atom. It is named by the pair of numbers that counts
//! it within the run: its operation epoch, and its place in that epoch.
//!
//! Events for different leaves interleave: state events for atoms in epoch 1
//! arrive after apply events for epoch 0's ops, and per-epoch atoms probe in
//! parallel. Each per-leaf event drives one leaf's state machine; invalid
//! (prior-state, event) pairs return [`AppViewError::InvalidLeafTransition`].
//! The final event drives every leaf whose probe is still out.
//!
//! ## State model
//!
//! [`LeafState`] captures each atom's lifecycle, carrying structured domain
//! payloads (no rendering at this layer). The four per-stage projections the
//! TUI navigates (resources / states / changes / operations) are built on
//! demand via [`AppView::resources_view`] and friends; each returns a
//! [`ProjectedTree`] whose leaves carry [`Lifecycle<T>`] over the relevant
//! domain type. [`PipelineProgress`] is a coarse classification of the whole
//! apply derived from one leaf walk.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use jiff::Timestamp;
use lusid_operation::{Left, Operation};
use lusid_plan::{Atom, PlanMeta, PlanPath, PlanTree, SelectionName};
pub use lusid_resource::ChangeKind;
pub use lusid_resource::WhyLeft;
use lusid_resource::{
    AtomKey, Resource, ResourceChange, ResourceParams, ResourceState, ResourceType,
    apt_repo::{self, AptRepo},
};
use lusid_tree::Tree;
use secrecy::{SecretBox, zeroize::Zeroizing};
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

mod change_set;
mod off_the_list;
mod reader;
mod runs;
mod side;
mod started;
mod unapproved;
mod versions;

pub use change_set::{
    Answer, AtomAnswer, AtomDiff, ChangeSet, ChangeSetDiff, ChangeSetError, Differs, FiredHandler,
    HandlerDiff, RemovalDiff, RemovedChange, written_alike,
};
pub use off_the_list::{ListCheck, OffTheList};
pub use reader::{StreamError, StreamReader};
pub use runs::{Ended, ListedRun, Runs};
pub use side::{Side, SideError};
pub use started::{NoLaterName, RunKind, RunName, RunNameError, RunStart, RunStartError};
pub use unapproved::{Difference, PackageDifference, Unapproved};
pub use versions::{PackageManager, Taken, VersionList, VersionLists, VersionMoved, Versions};

/// The version of the stream this crate writes and reads. Every stream
/// opens with it, as [`AppUpdate::StreamVersion`], and a [`StreamReader`]
/// refuses any other.
///
/// Raise it by one with any change to the wire that a reader of the version
/// before would misread or refuse: an event added, or an event or a field
/// renamed, removed or given another meaning, or a kind of a failed run's
/// error added. A [`StreamReader`] refuses an event it does not know, and
/// so a kind of error it does not know, and skips a field it does not know.
/// A new field of a change or of a handler's operation raises it too: a
/// reader that skips the field works out another digest for the change set
/// than the one it states, and refuses it.
///
/// Raise it too with a line back to the worker that a worker of the version
/// before would misread, and with one that a worker of this version
/// misreads from a front end of the version before, as a worker from 53 on
/// reads a beat as a no. The version is the one word the two ends exchange before a front end writes anything: a
/// front end refuses a stream of another version at its first line, and so
/// writes no line its run cannot read.
///
/// A variant of a probed state that goes from a bare name to one with
/// fields, or back, raises it too: a reader refuses the other form.
///
/// The version says what a record holds of a secret file's content too:
/// from 35 on, its length and nothing worked out from its bytes.
///
/// From 50 on a run says which things lusid made it leaves on the
/// machine and tracks no longer ([`Unnamed::left`]).
///
/// From 51 on a run says which keys its plan names to forget
/// ([`Unnamed::named_to_forget`]).
///
/// From 52 on a removal may say that it left its thing
/// ([`RemovalCame::Left`]), and a preview sends such a removal too.
///
/// From 53 on an ask gives up [`ASK_LIMIT`] after it is written, whoever
/// is watching, and no front end writes a line to keep it: the beat of
/// the versions before, `{"token":"…","action":"here"}`, is no line of the
/// wire, and a worker reads it as a no.
///
/// From 54 on a git clone's change holds the item's `version`, which the
/// clone is checked out at in the same change.
///
/// From 55 on a preview goes on past a probe that fails. Its change set
/// answers `Failed` for that atom, with the failure's message, and the
/// run ends as failed with the kind `Probes`. An `Unknown` answer names
/// the atoms it waits on, as `waits_on`.
///
/// From 56 on the change that removes a user holds `ends_processes`: the
/// account runs a process, and its processes are ended before it is
/// removed, by the user operation `EndProcesses`.
///
/// From 57 on a removal may leave a directory lusid made: a
/// `Removal` that came as `Left` says why as `NotEmpty`, of a directory
/// that holds something, or as `NotADirectory`, where what is at its
/// path is none. A removal's change may be a directory's `RemoveEmpty`,
/// and so may a directory operation.
///
/// From 58 on an apt atom says whether it wants its package installed
/// or gone, as `Present` or `Absent`, and one that wants it gone holds
/// the packages to take with it. An apt state that is not installed
/// holds the packages an install would add, and one that is installed
/// and wanted gone the packages a removal names and those apt takes. A
/// change and an operation of apt may each be a `Remove`.
///
/// From 59 on an apt-repo atom says whether it wants its repository there,
/// as `Present`, or gone, as `Absent` or, for the undo of one lusid made,
/// `Unmade`. Its state may be `There`, `NotAsWritten` or
/// `NothingRecorded`, and its change and its operation may each be a
/// `Remove`. A unit's atom may want nothing of an aspect, as `null`.
///
/// From 60 on a flatpak-remote atom may be `Unmade`, the undo of a remote
/// lusid made, and its state `Shipped`, `ShippedThere` or `InUse`. A
/// removal may come as `InUse`, its thing kept in the set while something
/// installed comes from it, and a `Removal` that came as `Left` may say
/// why as `Shipped`.
///
/// From 61 on a pacman atom and an aur atom each say whether it wants its
/// package there, as `Present`, or gone, as `Absent`. A pacman state that
/// is not installed holds the packages an install would add. A state of
/// either that is installed and wanted gone is `Removable`, and a change
/// of either may be a `Remove`: each holds the packages the removal names
/// and those pacman takes. A pacman operation may be a `Remove`.
///
/// From 62 on a locked machine's apt atom may be `PresentAt`, a package
/// at the version its lock holds, or `Held`, the packages of the lock
/// that no item names: that atom's key is `apt.lock:packages` and its
/// `paths` are empty, in the tree, in a change set's answer and in a
/// set's entry. An apt state may be `Behind`, and an apt change an
/// `Upgrade`.
///
/// From 63 on a locked machine's install is the apt change `InstallAt`,
/// and a locked machine's apt change lowers to three operations of
/// their own: `Download`, `Compare` and `InstallCompared`.
///
/// From 64 on a preview that writes its machine's lock sends
/// `LockWritten`, the lock it read off the machine, and sends no change
/// set.
///
/// From 65 on a run on a machine that holds a list may end as failed with
/// the kind `OffTheList`, for which the worker exits 5.
///
/// From 66 on a worker started with `--session` takes each start whole on
/// its stdin, and a session it refuses in its opening ends as failed with
/// the kind `Session`, for which the worker exits 2. The number rises with
/// any change to a session too: a part of its opening, a key of its
/// request, or what either means.
///
/// From 67 on a run told a side says which atoms it leaves to the other,
/// `RunLeaves`, a leaf that is left out says the side it is left to, and
/// a change set of such a run holds its `side`.
///
/// From 68 on an atom, a state, a change and an operation may each be a
/// `Brew`: a Homebrew formula or cask, of a machine whose entry declares
/// macOS.
///
/// From 69 on an atom, a state, a change and an operation may each be a
/// `Defaults`: one key of one domain of macOS's defaults system.
///
/// From 70 on an atom, a state, a change and an operation may each be a
/// `Launchd`: one launchd job of macOS, the user's or the machine's.
///
/// From 71 on a removal may leave an apt repository as
/// `KeyFileNotAsWritten`: its key file is not as lusid last wrote it. The
/// state of such a removal's probe may be `KeyNotAsWritten` or
/// `KeyNothingRecorded`.
///
/// From 72 on an atom, a state, a change and an operation may each be a
/// `Registry`: one value of the Windows registry, the user's or the
/// machine's.
///
/// From 73 on an atom, a state, a change and an operation may each be a
/// `Winget`: one package of the Windows Package Manager's, the user's or
/// the machine's.
///
/// From 74 on an atom, a state, a change and an operation may each be a
/// `WindowsService`: one service of a Windows machine.
///
/// From 75 on an atom, a state, a change and an operation may each be a
/// `ScheduledTask`: one task of a Windows machine's Task Scheduler.
///
/// From 76 on an apply that comes to an operation of a package manager's
/// sends that manager's version list before it and once more as the run
/// ends, `VersionList`.
///
/// From 77 on an atom, a state and a change may each be an `AptUpgrade`,
/// an upgrade of every package apt holds, and an apt operation may be an
/// `Upgrade`.
///
/// From 78 on a difference of a run that is not as approved may be an
/// `OtherUpgrade`: an upgrade, with each package that is not as approved.
///
/// From 79 on an atom, a state and a change may each be an `AptRefresh`,
/// a refresh of apt's lists, and an apt operation may be a `Refresh`.
///
/// From 80 on what a run leaves of an atom may be `Packages`, those an
/// upgrade leaves where they are, on a live machine too; a package of an
/// `OtherUpgrade` says whether it is `left`; and an `AptUpgrade` state
/// holds the packages left.
///
/// From 81 on a version list may be Homebrew's: the `manager` of a
/// `VersionList` may be `Brew`.
///
/// From 82 on a version list may be winget's: the `manager` of a
/// `VersionList` may be `Winget`.
///
/// From 83 on an atom, a state and a change may each be a `BrewUpgrade`,
/// an upgrade of every package Homebrew holds, and a brew operation may
/// be an `Upgrade`.
///
/// From 84 on an atom, a state and a change may each be a `BrewRefresh`,
/// a refresh of Homebrew, and a brew operation may be a `Refresh`.
///
/// From 85 on an atom, a state and a change may each be a
/// `PacmanUpgrade`, an upgrade of every package pacman holds. A pacman
/// operation may be an `Upgrade` that holds its packages, and the
/// `pacman -Syu` an install starts with is `RefreshAndUpgrade`, which
/// was the bare `Upgrade` before. A package an upgrade leaves may hold
/// a `reason`.
///
/// From 86 on an atom, a state and a change may each be a
/// `WingetUpgrade`, an upgrade of every package winget holds in one
/// scope, and a winget operation may be an `Upgrade` that holds its
/// scope and its packages.
///
/// From 87 on the `refreshed` of an upgrade's state may be
/// `ByTheReading`: the probe fetched its lists itself, as a
/// `PacmanUpgrade`'s does.
pub const STREAM_VERSION: u32 = 87;

/// One line of the stream: an event, its place in the run's stream, and
/// when it was written.
///
/// On the wire:
/// `{"seq":3,"at":"2026-12-06T02:36:43.123Z","event":{"ResourcesStart":{}}}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sequenced {
    /// The event's sequence number: 0 for the first event of a run, the
    /// version, and one more for each event after it, in the order the
    /// lines are written, with none missing. The final event carries the
    /// highest.
    pub seq: u64,
    /// When the line was written, by the clock of the worker's machine, in
    /// UTC and to the millisecond. So the first line's time is when the
    /// run began, and the final event's is when it ended. No event holds a
    /// time of its own. It is written with three digits after the second,
    /// always, and read with any number.
    #[serde(serialize_with = "to_the_millisecond_always")]
    pub at: Timestamp,
    /// The event the line holds.
    pub event: AppUpdate,
}

impl Sequenced {
    /// The line of `event`, the `seq`th of its stream, written at `now`,
    /// which is cut to the millisecond. The writer hands in the clock it
    /// read: nothing here reads one.
    pub fn at(seq: u64, now: Timestamp, event: AppUpdate) -> Self {
        Self {
            seq,
            at: started::to_the_millisecond(now),
            event,
        }
    }

    /// When the ask this line holds gives up, where it holds one
    /// ([`AppUpdate::EpochReady`] or [`AppUpdate::SudoAsks`]):
    /// [`ASK_LIMIT`] after the line was written, by the clock of the
    /// worker's machine. The worker counts the same time on a clock that
    /// does not jump, so this is when the ask gives up as near as the two
    /// machines' clocks agree. That clock does not count the time the
    /// worker's machine is suspended, so after such a sleep the ask stands
    /// for that much longer than this says. `None` too for a line whose time is so
    /// late that no time is ten minutes after it.
    pub fn gives_up_at(&self) -> Option<Timestamp> {
        match self.event {
            AppUpdate::EpochReady { .. } | AppUpdate::SudoAsks { .. } => {
                self.at.checked_add(ASK_LIMIT).ok()
            }
            _ => None,
        }
    }
}

/// Write `at` with three digits after the second, as `…:43.000Z` on a
/// whole second, so every line's time has one width, as a run's name's has.
fn to_the_millisecond_always<S: Serializer>(
    at: &Timestamp,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!("{at:.3}"))
}

/// Base64 codec for raw operation-output bytes on the JSON wire.
///
/// Stdout/stderr from arbitrary programs is not guaranteed UTF-8 (ANSI
/// escapes survive, but a `\xff` from an unlucky encoding does not), so the
/// payload travels as bytes. Base64 over the NDJSON line keeps the wire
/// printable and small (~1.33x) compared to a JSON array of integers (~4x).
/// `NO_PAD` shaves the trailing `=`s; the decoder accepts both forms.
mod bytes_base64 {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD_NO_PAD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(deserializer)?;
        STANDARD_NO_PAD
            .decode(s.as_bytes())
            .or_else(|_| base64::engine::general_purpose::STANDARD.decode(s.as_bytes()))
            .map_err(serde::de::Error::custom)
    }
}

/// Protocol message from `lusid-apply` to its reader: the `lusid` renderers,
/// or a program that reads the stream `lusid --json` passes through.
///
/// On the wire every event is one JSON object with one key, the event's
/// name, whose value holds the event's fields. An event with no fields is
/// declared with empty braces, so that it is an object too and not a bare
/// string. Each travels in a [`Sequenced`], which is the line.
///
/// Events from per-epoch processing arrive interleaved: state events for
/// atoms in epoch N can arrive after apply events for ops in epoch N-1, and
/// per-epoch atoms probe in parallel. The TUI does not enforce a global
/// phase order, but per-leaf transitions are strict - see [`LeafState`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AppUpdate {
    /// The version of the stream, [`STREAM_VERSION`] as the producer was
    /// built with it: the first event of every run, before anything of the
    /// plan is read. A consumer checks it before it trusts a line more.
    StreamVersion {
        version: u32,
    },

    /// What the run is: its name, what it does with the plan, the plan
    /// file and the selection. The second event of every run, written
    /// before anything of the plan is read. A run whose record could not
    /// be opened has no name, and sends none: its final event follows the
    /// version.
    RunStarted(RunStart),

    /// Full resource-params tree, one event up front. Carries the planner's
    /// [`PlanMeta`] per branch (id / requires / required_by / on_change
    /// handlers) so consumers can render labels, dependency annotations, and
    /// handler counts without re-rendering at the producer.
    ResourceParams {
        resource_params: PlanTree<ResourceParams>,
    },

    /// Once-per-apply summary emitted after `ResourcesComplete` and before any
    /// per-epoch event (including under `--parse-only`): the total number of
    /// resource epochs, and for each atom of the tree, by its key, the
    /// resource epoch it runs in. A branch has no entry; consumers should
    /// fall back to walking the tree for branch-level epoch annotations.
    /// Consumers use it to size the epoch header strip and to render
    /// per-atom epoch tags without re-running `compute_epochs`. The keys are
    /// written in their own order, so two runs of one plan write the same
    /// line.
    PipelineInfo {
        resource_epochs_total: usize,
        atom_epoch: BTreeMap<AtomKey, usize>,
    },

    /// Begin filling in the atoms tree - the resource atoms produced by
    /// expanding each plan item's `ResourceParams`. One leaf per atom; no
    /// synthetic nodes for `on_change` handlers (those fire in the `OnChange`
    /// phase and appear only in the apply pane).
    ResourcesStart {},
    /// The whole atoms tree, sent once. Each leaf is an [`Atom`]: the
    /// atom's key and its paths, which name it from run to run, and its
    /// resource. A key names one leaf. An atom that several items declare
    /// stands under the first of them, and lists the path of each, so an
    /// item's branch may hold fewer atoms than the item declares, or none.
    ///
    /// Every event after this one names an atom by its key, under `atom`,
    /// and this tree alone holds the atom's paths.
    ResourcesNode {
        tree: PlanTree<Atom>,
    },
    ResourcesComplete {},

    /// The part of the plan the run covers: each atom its selection
    /// names, and each atom pulled in because one of those requires it,
    /// in the order of the keys. Every other atom of the tree is left out,
    /// and no later event names one.
    ///
    /// A run that covers a part alone sends it once, after `PipelineInfo`
    /// and before its first probe: an apply or a preview that was given a
    /// selection, and an apply held to a change set that holds one. A run
    /// of the whole plan sends none, and neither does a run that ends
    /// before it has worked the part out.
    /// [`AppUpdate::RunStarted`] holds the selection's names.
    RunCovers {
        covered: Vec<Covered>,
    },

    /// The run was told a side of the description, `side`, and leaves
    /// each atom of the other: `atoms`, each by its key, in the order of
    /// the keys. An atom is the machine's where it is probed or changed
    /// under `sudo`, and the user's where it is neither. The run neither
    /// probes nor changes an atom it leaves, and no later event names
    /// one.
    ///
    /// A run told a side sends it once, after `RunCovers` where it sends
    /// one and before its first probe, an apply and a preview alike, and
    /// where it leaves nothing too, with `atoms` empty. A run of a part
    /// lists only the atoms its selection covers. A run told no side
    /// applies both and sends none.
    RunLeaves {
        side: Side,
        atoms: Vec<AtomKey>,
    },

    /// Per-leaf state-probe lifecycle events. `Start` fires when the probe
    /// future is dispatched; `Complete` fires when it resolves. `atom` is
    /// the atom's key.
    ResourceStatesNodeStart {
        atom: AtomKey,
    },
    ResourceStatesNodeComplete {
        atom: AtomKey,
        state: ResourceState,
    },

    /// Per-leaf computed change, of the atom whose key `atom` is. `change`
    /// is `None` when the diff is empty (no-op); the TUI prunes the leaf in
    /// that case.
    ResourceChangesNode {
        atom: AtomKey,
        change: Option<ResourceChange>,
    },

    /// What the atom whose key `atom` is wants that the run leaves: on
    /// a machine that is not booted, a unit wanted running, which
    /// nothing can start there, and on any machine the packages an
    /// upgrade item leaves where they are. Sent after the atom's probe
    /// and before its `ResourceChangesNode`, whose change holds nothing
    /// of that part, by an apply and a preview alike. An atom with this
    /// event and no change is not as the plan wants it.
    ///
    /// Note(cc): the name says offline, and an upgrade's packages are
    /// left on a live machine too, apt's, Homebrew's, pacman's and
    /// winget's. A rename, with `left_offline` of an answer and of a
    /// leaf, touches every reader and raises the stream's version. The
    /// trigger is the operator's word.
    ResourceLeftOffline {
        atom: AtomKey,
        left: Left,
    },

    /// Per-leaf operations subtree (one or more concrete operations to
    /// execute). Replaces the leaf of the atom whose key `atom` is in the
    /// operations tree.
    OperationsNode {
        atom: AtomKey,
        operations: PlanTree<Operation>,
    },

    /// One internal operation epoch's merged op list, appended to the apply
    /// pane. The TUI grows `operations_epochs` as these arrive.
    ///
    /// `resource_epoch` identifies which outer resource epoch this internal
    /// op epoch belongs to; `phase` distinguishes `Change` (atom change ops)
    /// from `OnChange` (`on_change` handlers). Multiple
    /// `OperationsApplyEpochAdded` events can share a `resource_epoch` value.
    /// `epoch_index` is strictly contiguous from 0 across the apply
    /// (incremented per emitted event; empty resource epochs / empty phases
    /// produce no event and so do not consume an index).
    OperationsApplyEpochAdded {
        epoch_index: usize,
        resource_epoch: usize,
        phase: Phase,
        operations: Vec<Operation>,
    },

    /// The `on_change` operations due in `resource_epoch` that are nothing
    /// to do, since the machine is not booted: each acts on what is
    /// running, as a unit's restart does, and nothing runs there. None of
    /// them is started, and none is in an `OperationsApplyEpochAdded`.
    /// Sent once for an epoch that has one, as its on-change phase begins,
    /// each operation once, in the order the handlers fire.
    OperationsLeftOffline {
        resource_epoch: usize,
        operations: Vec<Operation>,
    },

    /// The plan items whose `on_change` handlers have come to be owed,
    /// each by its path: a change of the epoch whose change phase begins
    /// here fires them, which the run is now to make. Sent as that phase begins, ahead of
    /// its first operation, so the handlers of a run that stops at any
    /// point after it are owed, those of a worker killed while the change
    /// is out among them. An item is named once, in the first epoch that
    /// holds a change of it, and an epoch that newly owes none sends
    /// nothing.
    ///
    /// The event names an item and no atom: what is owed is the item's
    /// handlers, whichever of its atoms changed.
    ///
    /// On a machine that is not booted, an item whose every `on_change`
    /// operation is nothing to do there is never named: the run starts
    /// none of them, and nothing of them is owed.
    HandlersOwed {
        items: Vec<PlanPath>,
    },

    /// The plan items whose `on_change` handlers are settled, each by its
    /// path: every operation that ran for the item has ended well. Sent
    /// after the `OperationApplyComplete` of the last of them. An
    /// operation merged across items counts for each of them, so one
    /// operation's end may settle several.
    ///
    /// An item that [`HandlersOwed`](Self::HandlersOwed) or
    /// [`HandlersCarriedIn`](Self::HandlersCarriedIn) named, and that
    /// neither this event nor [`HandlersDropped`](Self::HandlersDropped)
    /// ever names, is what the run leaves owed ([`AppView::owed`]).
    HandlersSettled {
        items: Vec<PlanPath>,
    },

    /// What an apply carries in: every handler the apply before it left
    /// owed on this machine, by this worker's user. Sent once, by an
    /// apply on a machine that is booted, ahead of anything it reads of
    /// the plan, and by it alone. A preview on such a machine reads the
    /// same and sends none: it carries nothing, and its change set holds
    /// what an apply would fire of it ([`FiredHandler::owed`]). A parse
    /// and a run told its machine is not booted read no record.
    ///
    /// `items` are those of the run's own plan file, and
    /// `of_other_plans` those another plan file's run left, which this
    /// run carries on as they are. Each names the run that left it.
    /// What a run carried in is owed until the run says otherwise, so an
    /// apply that stops before its plan is read leaves each owed still.
    ///
    /// `not_read` names the record the apply could not read for what it
    /// left owed, as one of another stream version, and why. Nothing was
    /// carried in from it, and what it left owed is forgotten.
    HandlersCarriedIn {
        items: Vec<Carried>,
        of_other_plans: Vec<CarriedOn>,
        not_read: Option<RecordNotRead>,
    },

    /// The run's managed set names another plan file than the run's own
    /// as the last that wrote it. Sent once, by a preview and by an
    /// apply, once the plan is read and before the run's first probe. A
    /// run with no set, and one whose set names its own plan file, sends
    /// none. It refuses nothing: an apply goes on, and its set names the
    /// run's plan file from then on.
    SetNamesAnotherPlan(AnotherPlan),

    /// The lock a preview that writes its machine's lock read off the
    /// machine. Sent once, by such a preview alone, once the plan is
    /// read and apt's lists are fetched, and before the final event. The
    /// run probes no atom and sends no [`AppUpdate::ChangeSet`]. The
    /// worker writes no file: whoever started it writes the lock where
    /// the machine's entry names it.
    LockWritten(WrittenLock),

    /// What the run's managed set holds that no part of the plan names
    /// any more, and what becomes of each such key. Sent once, by a
    /// preview and by an apply, before the run's first probe: by a run
    /// on a machine with no set of its name, and by one whose set holds
    /// such a key that the run reads, which for a run of a part is one
    /// recorded under its selection. A run that reads none sends nothing. An apply
    /// has forgotten what it lists as forgotten by the time it sends
    /// this, and a preview has written nothing.
    SetHoldsUnnamed(Unnamed),

    /// What came of the removal of one thing lusid made that the plan
    /// stopped naming. An apply sends one for each key the
    /// [`AppUpdate::SetHoldsUnnamed`] before it lists as `removing`,
    /// before the run's first probe of the plan, and once the run's set
    /// holds the key no longer, or keeps it for a later run
    /// ([`RemovalCame::InUse`]). A preview sends one only of a thing an
    /// apply would leave ([`RemovalCame::Left`], with `dropped` false) or
    /// keep, and drops no key. The key is of no atom of the tree.
    ///
    /// A removal that deletes is asked about first: an
    /// [`AppUpdate::EpochReady`] whose `ask` is [`EpochAsk::Removals`].
    /// Its operations are sent as an operation epoch of the phase
    /// [`Phase::Removal`]. A run that stops before a removal sends
    /// nothing for it, and its key stays in the set.
    Removal(Removal),

    /// The plan items a run carried in whose `on_change` handlers it
    /// drops, each with why: the plan, read whole, gives the item's path
    /// no handlers to fire. Sent once the plan is read, before the run's
    /// first probe. A dropped item is owed no longer.
    HandlersDropped {
        items: Vec<Dropped>,
    },

    /// Per-operation lifecycle during apply. `index = (op_epoch_index, op_index)`,
    /// where `op_epoch_index` is the running counter across all
    /// `OperationsApplyEpochAdded` events. An operation is no atom, and
    /// this pair of numbers is its name within the run.
    OperationApplyStart {
        index: (usize, usize),
    },
    /// One chunk of stdout bytes from the operation. A chunk ends at a
    /// `\r` or a `\n`, whichever comes first, or where a line has neither
    /// within the most bytes the worker reads into one chunk. So a chunk
    /// holds a line end only as its last byte, and a line is one chunk
    /// unless it is cut by length. The
    /// terminator is retained so the consumer can render bare-`\r`
    /// progress redraws in place. Carries raw bytes so ANSI escape
    /// sequences survive the wire and the consumer can render them via a
    /// terminal emulator.
    OperationApplyStdout {
        index: (usize, usize),
        #[serde(with = "bytes_base64")]
        stdout: Vec<u8>,
    },
    /// One chunk of stderr bytes from the operation. Same shape and
    /// delimiter semantics as `OperationApplyStdout`.
    OperationApplyStderr {
        index: (usize, usize),
        #[serde(with = "bytes_base64")]
        stderr: Vec<u8>,
    },
    /// The stream takes no more of one of the operation's two outputs as
    /// it comes: the chunks before this one are that output's start, and
    /// what they count has reached the bound. The worker reads the output
    /// on to its end and keeps the last of it. Written once for an output,
    /// at the first chunk past the bound, so that a watcher is told why
    /// the output stops.
    OperationApplyOutputCut {
        index: (usize, usize),
        stream: OutputStream,
    },
    /// How much of an output the stream does not hold, between the chunks
    /// before [`OperationApplyOutputCut`](Self::OperationApplyOutputCut)
    /// and the chunks after this event, which are the output's end.
    /// Written once the output has ended, after every cut. Both counts are
    /// zero where the worker kept everything past the cut.
    OperationApplyOutputLeftOut {
        index: (usize, usize),
        stream: OutputStream,
        /// How many chunks were left out.
        chunks: u64,
        /// How many bytes they held, as the stream would have written
        /// them: after redaction.
        bytes: u64,
    },
    OperationApplyComplete {
        index: (usize, usize),
        error: Option<String>,
    },

    /// One atom whose change-phase or on-change-phase op failed, by its
    /// key. Emitted once per affected atom, after
    /// `OperationApplyComplete { error: Some(..) }` and before the
    /// producer halts. Transition is
    /// `Changed { ops: Some } -> Failed`; any other prior state is rejected.
    /// So an atom that a handler the run carried in ran for, and that did
    /// not change, gets none: the final event alone names it.
    ///
    /// Per-atom rather than per-op because op merging coalesces a family
    /// across atoms (one merged apt-install can cover N atoms' installs).
    ResourceApplyFailed {
        atom: AtomKey,
        error: String,
    },

    /// An ask: emitted between the `Change` phase's probe/change-computation
    /// and the first op for a resource epoch, but only when the epoch has at
    /// least one atom change or one handler queued (empty epochs skip
    /// emission to avoid prompt fatigue). The producer runs no op of the
    /// epoch until the ask is answered, by a front end that is attached as
    /// one that answers: it writes one [`AskAnswer`] that holds this ask's
    /// `token`, which the producer made up at random as it asked. So an
    /// answer is written only by what has read the ask.
    /// Where none is attached once this event is written, or each that was
    /// leaves before it answers, the run ends as
    /// [`RunEnding::NeedsApproval`]. With `--yes` the producer still writes
    /// the event, and answers it itself.
    ///
    /// A run that applies a change set asks nothing about an epoch that
    /// is as approved: the change set approved its epochs before it began.
    /// It sends this event for one thing alone: an epoch in which an atom
    /// that the preview could not probe turns out to change. The summary's
    /// `ask` is then [`EpochAsk::Unknown`], and it holds what the ask is
    /// about and no other change of the epoch: `atoms_changed` and
    /// `change_labels` are those atoms, and `handlers` the handlers their
    /// changes fire, in this epoch or a later one. `atoms_total` counts the
    /// epoch's atoms, as ever. A yes approves both.
    EpochReady {
        resource_epoch: usize,
        token: AskToken,
        summary: EpochSummary,
    },

    /// The password's ask: `sudo` wants a password of this run, and the run
    /// asks a front end that answers for it. An apply or a preview that
    /// has a privileged step authenticates to `sudo` before its first
    /// probe, so before any change and before any
    /// [`AppUpdate::EpochReady`], and sends this where `sudo` then asks.
    /// On a machine whose `sudo` asks nothing, and in a run with no
    /// privileged step, it is never sent.
    ///
    /// `sudo` asks again where the password it was given is wrong, as
    /// often as the machine's sudoers allows, three times unless it says
    /// otherwise. Each time is an ask of its own, with a `token` of its
    /// own, and `after_wrong_password` is true in each but the first: the
    /// password given at the ask before it was wrong. Once `sudo` has had
    /// enough the run ends as [`RunEnding::Failed`], with the kind
    /// [`RunErrorKind::Environment`] and how many passwords `sudo` was
    /// given in its message, before anything is probed or changed.
    ///
    /// `prompt` is what `sudo` asked with, as `[sudo] password for me:`,
    /// for a front end to show. No event holds a password, a wrong one
    /// neither.
    ///
    /// It is answered by one [`SudoPassword`] line that holds `token`, or
    /// refused by an [`AskAnswer`] that holds it and says `abort`, which
    /// ends the run as [`RunEnding::Aborted`] at [`AbortedAt::SudoAsk`].
    /// `--yes` answers it not: under it too the run reads the line. Where
    /// nobody is there to answer, the run ends as
    /// [`RunEnding::NeedsApproval`], with [`EpochAsk::Sudo`], before
    /// anything is probed or changed.
    SudoAsks {
        token: AskToken,
        prompt: String,
        after_wrong_password: bool,
    },

    /// A run held to a change set, on a machine that is not booted, found
    /// in `resource_epoch` a change its preview could not know, and
    /// applies it with no approval. On a live machine the run would ask
    /// here ([`AppUpdate::EpochReady`], with the `ask` as
    /// [`EpochAsk::Unknown`]). A run into a root is a rehearsal, which
    /// runs to its end and asks nobody: no approval covers these changes,
    /// and this event is what says so.
    ///
    /// `summary` is what that ask would have shown, with its `ask` as
    /// [`EpochAsk::Unknown`]: `atoms_changed` and `change_labels` are the
    /// atoms the preview could not probe, and `handlers` the handlers
    /// their changes fire, in this epoch or a later one. Sent once for
    /// such an epoch, after its last atom's change and before its first
    /// operation.
    UnknownsAppliedOffline {
        resource_epoch: usize,
        summary: EpochSummary,
    },

    /// What the plan would change, as a preview found it: the answer for
    /// every atom the preview covers, the handlers that would fire, the
    /// things lusid made that an apply would remove, the names of the
    /// selection where the preview was given one, and the digest of the
    /// four. A preview sends it once, after its last epoch
    /// is probed and before the final event, and no other run sends one.
    /// A preview that fails sends none.
    ChangeSet(ChangeSet),

    /// Every package one package manager holds as installed, each with
    /// its version, as the machine gave it: a version list. An apply
    /// sends two of a manager, and only where it comes to an operation of
    /// that manager's, as an install, an upgrade or a removal of a
    /// package of apt's, of pacman's, of Homebrew's or of winget's:
    ///
    /// - one taken [`Taken::Before`], just ahead of the start event of
    ///   the first such operation, so before the run's first package
    ///   change;
    /// - one taken [`Taken::After`], once the run starts nothing more
    ///   and ahead of its final event, so after its last package
    ///   change, however the run ends: succeeded, failed, aborted or
    ///   left with an ask nobody answered.
    ///
    /// So an apply that finds every package as wanted sends none, a
    /// preview never sends one, and a run that removes a package sends
    /// both. A run whose first such operation changes no package, as one
    /// that fails, sends two lists that are equal. A list
    /// that cannot be read before the operation ends the run as
    /// [`RunEnding::Failed`] with nothing of the operation started. One
    /// that cannot be read after ends a run that had succeeded the same
    /// way, and leaves any other ending as it is: that record holds the
    /// list before alone, and the worker's log says why.
    ///
    /// Nothing here is read from what an operation printed: each list
    /// is the manager's own query of its database. A reader shows a
    /// person the packages that differ between the two, never a whole
    /// list ([`VersionLists::words`]).
    VersionList(VersionList),

    /// The run was told to stop, by a cancel or by a signal: `by` says
    /// which. Written once, for the first of them, as the run takes it,
    /// wherever the run stands: while probes or an operation are out, at
    /// an ask, or between two things it does. So it stands before the end
    /// of what the run had out then.
    ///
    /// It says nothing of how the run ends. A run that was told to stop
    /// ends as [`RunEnding::Aborted`] where it had something more to
    /// start once what it had out ended well. Any other ends as it would
    /// have, succeeded or failed: the cancel came too late, and this
    /// event is what says that it came. So it may be the
    /// last line before the final event, after a preview's
    /// [`AppUpdate::ChangeSet`].
    RunToldToStop {
        by: ToldBy,
    },

    /// The final event: the last line of every run's stream, written once,
    /// which says how the run ended. A run that only parses ends with it
    /// too. A stream that ends with no final event is a run whose worker
    /// could not write one, as when it is killed, and a consumer reads that
    /// as a failed run.
    RunEnded(RunEnding),
}

/// How a run ended, the payload of [`AppUpdate::RunEnded`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunEnding {
    /// Every epoch was processed, or the plan parsed under `--parse-only`.
    /// `had_changes` says whether the run changed anything on the target.
    /// A preview changes nothing, so its `had_changes` is `false` whatever
    /// its change set holds.
    Succeeded { had_changes: bool },

    /// The run stopped on an error. Epochs applied before it stay applied.
    Failed { error: RunError },

    /// The run was stopped in `resource_epoch`, zero-based: `at` says
    /// where in the epoch it stood, and `by` what stopped it. Nothing was
    /// cut in the middle: every probe and every operation the stream says
    /// started has its end in the stream too. Epochs applied before it
    /// stay applied, and so do the operations of this epoch that ran.
    Aborted {
        resource_epoch: usize,
        at: AbortedAt,
        by: AbortedBy,
    },

    /// The run asked at `resource_epoch`, zero-based, and nobody was there
    /// to answer: no front end that answers was attached once the ask was
    /// written, or each that was left before it answered. The run stopped
    /// before the first operation of that epoch. It is no failure and no
    /// abort. Epochs applied before it stay applied.
    ///
    /// `ask` is which ask it was, and the last [`AppUpdate::EpochReady`]
    /// before this event shows what it asked.
    ///
    /// - [`EpochAsk::Unknown`], in a run that applies a change set: an
    ///   atom of the epoch that the preview could not probe turns out to
    ///   change, and everything else the run found is as approved.
    ///   `differences` holds each such atom as `WasUnknown`, in the
    ///   epoch's order, and after them the handlers their changes fire, as
    ///   `Handlers`, item by item in the tree's order and by key within an
    ///   item. A fresh preview and an apply of its change set carry on
    ///   from there.
    /// - [`EpochAsk::Epoch`], in an apply with no change set: the epoch's
    ///   own ask. `differences` is empty, since the run was held to no
    ///   change set that anything could differ from.
    NeedsApproval {
        resource_epoch: usize,
        ask: EpochAsk,
        differences: Vec<Unapproved>,
    },
}

impl RunEnding {
    /// The code the worker exits with for a run that ended so, which is
    /// what a front end exits with for a run it did not start: it has the
    /// run's record, and no worker's exit to read.
    ///
    /// `0` for a run that succeeded, `130` for one that was aborted,
    /// `4` for one that needs approval, and for a failed run the code of
    /// its error's kind: `1` where the plan or what it targets is wrong,
    /// `2` where the environment is, a selection names nothing, an
    /// apply is in flight, or a session was refused in its opening, `3`
    /// where the run's change set was not applied in full, and `5` where
    /// the machine's list does not allow the run.
    ///
    /// This is the one table of a run's code: the worker reads its own
    /// exit code off the ending it made for the final event, here. An
    /// exhaustive `match`, so that a new ending or a new kind is given its
    /// code on purpose.
    pub fn exit_code(&self) -> i32 {
        match self {
            RunEnding::Succeeded { .. } => 0,
            RunEnding::Aborted { .. } => 130,
            RunEnding::NeedsApproval { .. } => 4,
            RunEnding::Failed { error } => match error.kind {
                RunErrorKind::Plan { .. }
                | RunErrorKind::KeyConflict { .. }
                | RunErrorKind::Dependencies
                | RunErrorKind::Secrets
                | RunErrorKind::HostPath { .. }
                | RunErrorKind::Probe { .. }
                | RunErrorKind::Probes { .. }
                | RunErrorKind::Operation { .. }
                | RunErrorKind::Removal { .. } => 1,

                RunErrorKind::Selection { .. }
                | RunErrorKind::Environment
                | RunErrorKind::ApplyInFlight { .. }
                | RunErrorKind::Session { .. } => 2,

                RunErrorKind::ChangeSet | RunErrorKind::NotAsApproved { .. } => 3,

                RunErrorKind::OffTheList { .. } => 5,
            },
        }
    }
}

/// The error a failed run ended on: what kind it is, and its message. On
/// the wire the kind's tag and fields sit beside `message`, e.g.
/// `{"kind":"Operation","atoms":["apt:curl"],"message":"..."}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunError {
    #[serde(flatten)]
    pub kind: RunErrorKind,
    pub message: String,
}

/// What kind of error ended a run, with what that kind alone can say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum RunErrorKind {
    /// The plan did not load, evaluate or validate. `span` is where in
    /// `file` the error points, and `None` for an error that points nowhere
    /// in a file, as when the file cannot be read. `file` is the plan file
    /// the span is in, or with no span the plan the error arose in, a
    /// nested plan's own file for an error in one. It is the file's name:
    /// its location within the project, as `plans/web.lusid`, the same on
    /// every machine and by every way in.
    ///
    /// A plan that names none of the keys the run's managed set records
    /// as made ends a run so too, with the run's plan file and no span.
    Plan {
        file: String,
        span: Option<SourceSpan>,
    },

    /// Two or more items declare one thing and want different things for
    /// it. `key` is the key their atoms share, and `places` holds every
    /// item that declares an atom of that key, in the plan's order, those
    /// that agree with another among them. Two items of one path are two
    /// places, so a duplicate id whose items differ on a key ends as this
    /// kind, ahead of [`Self::Dependencies`]. Nothing was probed.
    KeyConflict {
        key: AtomKey,
        places: Vec<ConflictPlace>,
    },

    /// The plan's `requires` and `required_by` do not make an order: a
    /// cycle, a duplicate id, or an entry that names an id no item beside
    /// it has, or a key no atom has.
    /// A cycle may come of items that agree on a key being one atom. The
    /// message then names each such key and its items, and nothing was
    /// probed.
    Dependencies,

    /// The secrets could not be loaded or decrypted.
    Secrets,

    /// A host-path source is missing or is not what its resource or its
    /// operation takes, or is one the run cannot link to: the source of
    /// a `linked` item, in a run that was staged a copy of the project.
    /// The message says which. `file` and `span` place the source where the plan
    /// writes it, as [`Self::Plan`] places a plan error: `file` is the
    /// plan file, by its name, and `span` where in it, `None` where the
    /// file cannot be read again. Both are `None` for a source written in
    /// no file, and for an error that reached no source, as a failure to
    /// read the disk. A value the plan reads by an expression, as
    /// `params.motd`, is written at that expression.
    HostPath {
        file: Option<String>,
        span: Option<SourceSpan>,
    },

    /// The state of an atom could not be probed. `atom` is the key of that
    /// atom, which was sent [`AppUpdate::ResourceStatesNodeStart`] and no
    /// event after it: this error is the only word of its failure.
    ///
    /// An apply ends so at its first failed probe. A preview never does:
    /// it goes on, and ends as [`Self::Probes`].
    Probe { atom: AtomKey },

    /// A preview went on past each probe that failed, and its report is
    /// not whole. `atoms` are the keys of the atoms whose probes failed,
    /// in the order of the keys, never empty. The run sent its change
    /// set before this event: it answers `Failed` for each of them, with
    /// that probe's message, `Unknown` for each atom that requires one,
    /// and for every other atom what its probe found. The message names
    /// the first eight with their messages. Nothing was changed.
    Probes { atoms: Vec<AtomKey> },

    /// An operation failed. `atoms` are the keys of the atoms it was run
    /// for, in the tree's order: the atom of a change operation, the atoms
    /// that triggered an `on_change` handler, and every atom whose
    /// operation the merge folded into one of the operation's family. Each
    /// got a [`AppUpdate::ResourceApplyFailed`] first.
    Operation { atoms: Vec<AtomKey> },

    /// The removal of a thing lusid made failed: the read of what is at
    /// the thing, or an operation that removes it. `key` is the thing's,
    /// which is of no atom of the tree. The thing's entry stays in the
    /// run's set, and removals that ended before it stay done. No epoch
    /// was probed.
    Removal { key: AtomKey },

    /// The change set the run was to apply cannot be applied: its file
    /// cannot be read, it does not read as a change set whose digest is
    /// its content's, or it is of another plan than the run's. Nothing was
    /// probed. The message says which.
    ChangeSet,

    /// What the run found at `resource_epoch`, zero-based, is not what its
    /// change set approved, so the run stopped before that epoch's first
    /// operation. The kind names no cause: the machine or the plan may have
    /// changed since the preview, or an earlier change of the run may have
    /// done other than the preview predicted, and the worker cannot always
    /// tell which. A change the preview could not know is among the
    /// differences only beside another: alone it is asked about, or ends
    /// the run as [`RunEnding::NeedsApproval`]. `differences` holds
    /// each atom that is not as approved, with how it differs and whether
    /// the difference is a prediction's. First, in the epoch's order,
    /// those of the epoch whose own change is not as approved. After them,
    /// the atoms whose changes fire an item's `on_change` that the change
    /// set does not hold for those atoms, item by item in the tree's order
    /// and by key within an item: such an atom's own change may be as
    /// approved, and may be of an earlier epoch, already applied. An atom
    /// may be there twice, for its own change and for a handler it fires.
    /// The message names the first eight and says what can have caused
    /// them. Epochs applied before it stay applied.
    ///
    /// The run's removals are held to the change set too, ahead of the
    /// first epoch, and one that is not as approved ends the run so,
    /// before any removal and any operation. `resource_epoch` is then 0,
    /// the epoch the run had not begun, and every difference is of a
    /// removal ([`Difference::of_a_removal`]): the thing's key, which is
    /// of no atom of the tree.
    NotAsApproved {
        resource_epoch: usize,
        differences: Vec<Unapproved>,
    },

    /// The run was given a selection, and `names` are the names of it
    /// that name no atom of the plan, the keys before the paths, each
    /// once: a key no atom has, or a path that no item and no plan call that
    /// declares an atom stands at. Nothing was probed.
    Selection { names: Vec<SelectionName> },

    /// The worker's own environment is wrong: its directories, the system
    /// it inspects, its parameters, or the pipes it reads and writes.
    Environment,

    /// An apply is in flight on this machine as this user, and `run` is
    /// its name, so this apply did not begin: two applies do not run at
    /// once. Nothing of the plan was read, and the refused apply keeps no
    /// record. The machine is busy and not broken: a caller waits for
    /// `run` to end, or follows it.
    ApplyInFlight { run: RunName },

    /// The machine holds a list of the kinds of change it takes, and the
    /// run holds what the list does not allow: `off`, each such thing,
    /// never empty and never cut. `check` is which check refused the
    /// run, and so what the run had done by then. The mend is the
    /// description or the list, and never a fresh preview.
    ///
    /// A preview of a listed machine ends so too, after it sent its
    /// change set. One that covers a `command` atom ends so before any
    /// probe, with no change set.
    OffTheList {
        check: ListCheck,
        off: Vec<OffTheList>,
    },

    /// The worker was started with `--session`, and refused the session
    /// in its opening: `part` is the part it refused. Nothing of the
    /// opening after that part was read, no run began and no record is
    /// kept, and the
    /// directory the session's files landed in is removed. The message
    /// names what was refused: for a sender of another version, both
    /// versions.
    Session { part: SessionPart },
}

/// A part of a session's opening, in the order a session sends them, with
/// the one thing the worker makes between two of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionPart {
    /// The first line: the sender's version of the stream, which is not
    /// the worker's, or a line that holds none.
    Version,

    /// The directory the session's files land in, which the worker makes
    /// once the version is read: it is not the worker's own alone, or
    /// cannot be made.
    Directory,

    /// The request, the first file: it is not first, does not read, holds
    /// a key the worker does not know, or names what the files do not
    /// hold.
    Request,

    /// A file after the request: its header does not read, its name is no
    /// place under the run's directory, or it cannot be written.
    Files,

    /// The line that begins: the session ended before it.
    Begin,
}

/// One item of a [`RunErrorKind::KeyConflict`]: its path, and the plan
/// file it is declared in, by the file's name, as a plan error names its
/// file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictPlace {
    /// The item's path.
    pub path: PlanPath,
    /// The plan file the item stands in, named as [`RunErrorKind::Plan`]
    /// names its file.
    pub file: String,
}

/// A stretch of a source file, from `start` up to `end`, which is the
/// position just past its last character. An empty stretch has both the
/// same and marks a point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSpan {
    pub start: SourcePosition,
    pub end: SourcePosition,
}

/// A position in a source file, as an editor shows it: `line` and `column`
/// both count from 1, and `column` counts characters, not bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePosition {
    pub line: usize,
    pub column: usize,
}

/// What a front end says to an ask: a yes approves what the ask showed,
/// and a no ends the run as aborted at that epoch. It goes to the worker
/// inside an [`AskAnswer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AckAction {
    Apply,
    Abort,
}

/// The name of one ask: what the run makes up as it asks, at random, and
/// writes in that ask's [`AppUpdate::EpochReady`]. Nothing holds it before
/// the ask is written, and no two asks hold the same one, in one run or in
/// two.
///
/// A front end copies it from the ask into its answer, and reads nothing
/// out of it. It is no secret from the run's user, who can read the run's
/// record, and it is no guard against another user: it keeps a line that
/// was written unseen from counting as an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AskToken(String);

impl AskToken {
    /// How many bytes of the system's randomness a token is made of.
    pub const BYTES: usize = 16;

    /// The token of `bytes`, which its maker took from the system's
    /// randomness: lowercase hex, two characters a byte.
    pub fn of(bytes: [u8; Self::BYTES]) -> Self {
        Self(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }
}

/// One answer to an ask: the one line a front end writes for an
/// [`AppUpdate::EpochReady`] it showed, on the stdin of a worker it started
/// with `--answers`. On the wire:
/// `{"token":"9f86d081884c7d659a2feaa0c55ad015","action":"apply"}`, or
/// `"abort"`.
///
/// It names the ask it answers by that ask's token, and by nothing else: it
/// holds no epoch. So nothing written before an ask answers it, since
/// nothing held its token then, and an answer that comes late, after
/// another front end has answered the same ask, approves nothing of a later
/// one. The worker drops an answer that does not hold the token of the ask
/// it stands at, and reads a line that holds no token as no answer.
///
/// A line with a key more than `token` and `action` is no answer either:
/// a key the worker does not read could narrow what its writer meant by a
/// yes, and the worker would read a whole yes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskAnswer {
    /// The `token` of the `EpochReady` this answers.
    pub token: AskToken,
    /// Yes or no to that ask.
    pub action: AckAction,
}

/// How long a run stands at an ask: from when the ask was written, and
/// from nothing else. Past it the ask has nobody to answer it, whoever
/// shows it and whatever door is open, and the run ends as
/// [`RunEnding::NeedsApproval`]. No line a front end writes lengthens it.
///
/// It is also how long a run waits at the password's ask,
/// [`AppUpdate::SudoAsks`], for a person to attach where nobody is there:
/// that ask stands with every door closed, and one time serves both.
///
/// Ten minutes is the operator's number, and no sum sets it. A run holds
/// its machine's one apply while it stands at an ask, so the time bounds
/// how long a screen left open at a question can refuse the next apply.
/// No question of a run shows a whole change set, which a person reads
/// before the run that applies it begins, so ten minutes is to read one
/// epoch's changes or to type a password.
pub const ASK_LIMIT: Duration = Duration::from_secs(600);

/// [`ASK_LIMIT`] as a person reads it: `10 minutes`. The one place its
/// words are made, for an ending's message and for a front end that says
/// how long a run waits.
pub fn ask_limit_words() -> String {
    const { assert!(ASK_LIMIT.as_secs().is_multiple_of(60)) };
    format!("{} minutes", ASK_LIMIT.as_secs() / 60)
}

/// The line that asks a run to stop: a cancel. On the wire:
/// `{"action":"cancel"}`.
///
/// It travels the way an answer does, on the run's road or on the stdin of
/// a worker started with `--answers`, and names no ask: the run takes it
/// wherever it stands, and ends as aborted ([`RunEnding::Aborted`], by
/// [`AbortedBy::Cancel`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRun {
    pub action: CancelAction,
}

/// The one thing a [`CancelRun`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CancelAction {
    Cancel,
}

impl CancelRun {
    /// The line as it is written, its newline at the end.
    pub const LINE: &'static str = "{\"action\":\"cancel\"}\n";
}

/// The most bytes a line back to the worker holds, its newline among them:
/// an answer, a cancel or a password's line. On Linux a write of no more
/// reaches the run's road whole (`PIPE_BUF`, pipe(7)). On macOS that holds
/// for 512 bytes, which is every answer and every cancel. The worker reads
/// a longer line as no answer, by either door.
pub const LINE_MAX: usize = 4096;

/// The line that answers the password's ask, [`AppUpdate::SudoAsks`]: the
/// password `sudo` asked for. On the wire:
/// `{"token":"9f86d081884c7d659a2feaa0c55ad015","action":"password","password":"<the password>"}`.
///
/// It travels the way an answer does, and names its ask by the ask's token,
/// so only what has read the ask writes one. The worker hands the password
/// to `sudo` and to nothing else: it is in no event, no record and no log,
/// and the run's redactor holds it from then on. The worker drops one that
/// holds another token than that of the ask it stands at, and one read
/// while no ask stands, unread and unlogged.
///
/// A front end that will give no password refuses with an [`AskAnswer`]
/// that holds the ask's token and says `abort`.
///
/// A line with a key more than these three is no password's line. It is
/// built with [`SudoPassword::line`], which refuses one too long to send:
/// this type is read, and never written as it is.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SudoPassword {
    /// The `token` of the `SudoAsks` this answers.
    pub token: AskToken,
    /// That this is a password.
    pub action: PasswordAction,
    /// The password, which is zeroed as this is dropped.
    pub password: SecretBox<String>,
}

/// The one thing a [`SudoPassword`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PasswordAction {
    /// The line holds the password `sudo` asked for.
    Password,
}

/// A password that makes a line longer than [`LINE_MAX`]: the worker would
/// read such a line as no answer, so it is not written.
#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "the password makes a line of {line} bytes, and a line to a run holds {LINE_MAX} at most: a password that long cannot be given to a run"
)]
pub struct PasswordTooLong {
    /// How long the line would be, its newline among it.
    pub line: usize,
}

impl SudoPassword {
    /// The line that gives `password` to the ask that holds `token`, as it
    /// is written, its newline at the end. It is zeroed as it is dropped.
    /// Refused where it would be longer than [`LINE_MAX`], which a password
    /// of more than some four thousand bytes makes it.
    pub fn line(token: &AskToken, password: &str) -> Result<Zeroizing<String>, PasswordTooLong> {
        #[derive(Serialize)]
        struct Line<'a> {
            token: &'a AskToken,
            action: PasswordAction,
            password: &'a str,
        }
        let line = Line {
            token,
            action: PasswordAction::Password,
            password,
        };
        let mut line = Zeroizing::new(
            serde_json::to_string(&line).expect("a token and two strings are written as JSON"),
        );
        line.push('\n');
        if line.len() > LINE_MAX {
            return Err(PasswordTooLong { line: line.len() });
        }
        Ok(line)
    }
}

/// Where in its epoch a run stood as it was stopped, in
/// [`RunEnding::Aborted`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AbortedAt {
    /// At the epoch's probes: nothing of the epoch was asked about or
    /// changed. The worker takes a cancel there only before it makes the
    /// probes, so none of them was made.
    Probes,

    /// At the epoch's ask, which the [`AppUpdate::EpochReady`] before the
    /// final event shows: no operation of the epoch ran.
    Ask,

    /// Before the operation at `index`, which did not start. Every
    /// operation of the epoch before it ran to its end, and none after it
    /// ran.
    Operation { index: (usize, usize) },

    /// At the password's ask, which the [`AppUpdate::SudoAsks`] before the
    /// final event shows, or just before `sudo` was started for it: ahead
    /// of the run's first probe, so nothing was probed and nothing
    /// changed. The ending's `resource_epoch` is then 0, the epoch the run
    /// had not begun.
    SudoAsk,

    /// In the run's removals, which come before its first epoch: at
    /// their probes, at their ask or before an operation of one. The
    /// ending's `resource_epoch` is then 0, the epoch the run had not
    /// begun. Each removal an [`AppUpdate::Removal`] before the final
    /// event says was made stays made, and no other was: the rest stay
    /// in the set. Nothing of the plan was probed.
    Removals,
}

/// What stopped a run that ended as [`RunEnding::Aborted`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AbortedBy {
    /// A front end said no to the ask.
    No,

    /// A front end wrote a line that is no answer while the ask stood,
    /// which is read as a no: nobody said no outright.
    NotAnAnswer,

    /// A cancel that named the run: a [`CancelRun`] on its road.
    Cancel,

    /// A signal to the run's own process, `SIGTERM` or `SIGINT`.
    Signal,
}

/// What told a run to stop, in [`AppUpdate::RunToldToStop`]: the two of
/// [`AbortedBy`] that reach a run wherever it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToldBy {
    /// A cancel that named the run: a [`CancelRun`] on its road.
    Cancel,

    /// A signal to the run's own process, `SIGTERM` or `SIGINT`.
    Signal,
}

impl ToldBy {
    /// What told the run to stop, in the words a reader puts after "told
    /// to stop by ".
    pub fn words(self) -> &'static str {
        match self {
            ToldBy::Cancel => "a cancel",
            ToldBy::Signal => "a signal to its worker",
        }
    }
}

impl AbortedAt {
    /// Where the run stood, in the words a reader puts after "aborted at
    /// epoch N, ".
    pub fn words(self) -> String {
        match self {
            AbortedAt::Probes => "before its probes".to_owned(),
            AbortedAt::Ask => "at its ask".to_owned(),
            AbortedAt::Operation {
                index: (epoch, nth),
            } => format!("before its operation {epoch}.{nth}"),
            AbortedAt::SudoAsk => "before its probes, at the ask for the sudo password".to_owned(),
            AbortedAt::Removals => {
                "before its probes, in the removals of what the description stopped naming"
                    .to_owned()
            }
        }
    }
}

impl AbortedBy {
    /// What stopped the run, in words.
    pub fn words(self) -> &'static str {
        match self {
            AbortedBy::No => "a front end said no",
            AbortedBy::NotAnAnswer => "a front end wrote a line that is no answer",
            AbortedBy::Cancel => "it was canceled",
            AbortedBy::Signal => "a signal told its worker to stop",
        }
    }
}

/// A plan item whose handlers an apply carried in, of the apply's own
/// plan file.
///
/// On the wire:
///
/// ```json
/// {"item":"web/conf","run":"20261206-023643-123-apply"}
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carried {
    /// The item, by its path.
    pub item: PlanPath,

    /// The run that left the item's handlers owed: the one whose change
    /// came to fire them.
    pub run: RunName,
}

/// A plan item of another plan file whose handlers an apply carries on,
/// as it read them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarriedOn {
    /// The plan file the item is of, by its name.
    pub plan: String,

    /// The item, by its path in that plan.
    pub item: PlanPath,

    /// The run that left the item's handlers owed.
    pub run: RunName,
}

/// A machine's lock as a preview read it off the machine: what
/// [`AppUpdate::LockWritten`] holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrittenLock {
    /// The lock, as the text of its file.
    pub lock: String,
    /// Each source of apt's the lock holds at no instant, as its archive
    /// and its suite with a space between: the source's own entry on the
    /// machine names none.
    pub no_instant: Vec<String>,
    /// Each package the machine would have that the lock does not hold,
    /// since no index of apt's gives a SHA-256 for its file, as
    /// `curl (amd64) at 8.14.1-2`.
    pub in_no_index: Vec<String>,
}

/// A managed set that names another plan file than its run's own: what
/// [`AppUpdate::SetNamesAnotherPlan`] holds. It is the one tell of a
/// set's name that two descriptions were given alike, and of a plan file
/// that moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnotherPlan {
    /// The set's name.
    pub set: String,

    /// The plan file the set names: the last that wrote it, by its name
    /// in its project.
    pub named: String,

    /// The run's own plan file, by its name in the project.
    pub plan: String,
}

impl AnotherPlan {
    /// What a reader shows a person of it, in one line.
    pub fn words(&self) -> String {
        let Self { set, named, plan } = self;
        format!(
            "the set {set} was last written by the plan file {named}, and this run's plan \
             file is {plan}: two descriptions were given one set's name, or the plan file moved"
        )
    }
}

/// What a run's managed set holds that the plan stopped naming: what
/// [`AppUpdate::SetHoldsUnnamed`] holds. A key is here where the set
/// holds it and no part of the whole plan names it, whatever part of the
/// plan the run covers. A run of a part lists only the keys the set
/// recorded at a path under its selection.
///
/// These keys are of no atom of the run's tree, so a reader keeps them
/// beside the tree, and looks none of them up in it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unnamed {
    /// Whether the machine holds no set of the run's name. Nothing is
    /// known of what the plan stopped naming then, and every list is
    /// empty.
    pub no_set: bool,

    /// The things lusid found or changed, in the set's order. An apply
    /// forgets each: it drops the key from the set, and what is on the
    /// machine stays as lusid last left it. A preview lists what an
    /// apply would forget.
    pub forgotten: Vec<UnnamedKey>,

    /// The things lusid made whose type's undo is not built, and on a
    /// machine that is not booted those whose undo cannot be made there,
    /// in the set's order. Each stays in the set and on the machine, and
    /// waits on an undo.
    pub waiting: Vec<UnnamedKey>,

    /// The things lusid made of a type that is never taken back
    /// ([`Undo::Leave`](lusid_resource::Undo::Leave)), in the set's
    /// order: a user, a group, a git checkout and a command. Each stays
    /// on the machine as it is, with no probe and no operation. An
    /// apply drops each key from the set, so lusid tracks the thing no
    /// longer, and a preview lists what an apply would leave so.
    pub left: Vec<UnnamedKey>,

    /// The things the plan names to forget, in its `forget`, in the
    /// set's order, whatever lusid did first to each: none of them is in
    /// any other list, and one that another set holds too is in
    /// `held_by_others`, with that set's name, and not here. Each stays on
    /// the machine as it is, with no probe and no operation. An apply
    /// drops each key from the set, so lusid tracks the thing no longer,
    /// and a preview lists what an apply would drop so. A key the plan
    /// names to forget that the set does not hold is not here.
    pub named_to_forget: Vec<UnnamedKey>,

    /// The things another set of the machine still holds, in the set's
    /// order, whatever lusid did first to each and whether the plan
    /// names one to forget: none of them is in the four lists above. An apply drops each key from the run's set, and
    /// the thing is never removed: it is the other description's still.
    /// A preview lists what an apply would drop.
    pub held_by_others: Vec<HeldByOthers>,

    /// The things lusid made that an apply removes, in the order it
    /// removes them: each is of a type that has an undo, and no other
    /// set of the machine holds it. An apply asks before it removes any
    /// ([`EpochAsk::Removals`]), and says what came of each
    /// ([`AppUpdate::Removal`]). An apply held to a change set asks
    /// nothing and removes each its change set holds. A preview lists
    /// them as it begins, read off the set alone, then probes each: its
    /// change set holds those whose thing is there, as lusid wrote it
    /// ([`ChangeSet::removals`]), and one already gone, one an apply
    /// would leave ([`RemovalCame::Left`]), or one it would keep while
    /// something comes from it ([`RemovalCame::InUse`]), is here and not
    /// there.
    pub removing: Vec<UnnamedKey>,
}

/// What came of the removal of one thing lusid made: what
/// [`AppUpdate::Removal`] holds. By the time an apply sends it the run's
/// set holds the key no longer, but of a thing kept while something
/// comes from it ([`RemovalCame::InUse`]). A preview sends it of a thing
/// it would leave alone ([`RemovalCame::Left`]) or keep, and drops
/// nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removal {
    /// What the thing is on the machine.
    pub key: AtomKey,

    /// The path of each plan item that declared it, as the apply that
    /// last applied it read the plan.
    pub paths: Vec<PlanPath>,

    /// What the removal did.
    pub came: RemovalCame,
}

/// What a removal did to its thing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemovalCame {
    /// The thing was removed, behind an approval that showed its
    /// removal: a yes to the removals' ask, or the run's change set.
    Removed {},

    /// Nothing was there to remove: the set named a thing that was never
    /// made, or that something else took away since. Nothing was done
    /// and nobody was asked.
    NothingThere {},

    /// Another set of the machine came to hold the key between the run's
    /// first read of the sets and its taking of their lock: `sets`, by
    /// name. The thing is that description's, and was left.
    HeldByOthers { sets: Vec<String> },

    /// The thing is there, and is not lusid's to remove, `why`: it is not
    /// what lusid wrote, or it is a directory that holds something. A
    /// removal never deletes data lusid did not write. It was left as it
    /// is, with no operation and nobody asked. `dropped` says whether the run
    /// dropped the key from its set: an apply did, and a preview, which
    /// writes nothing, says what an apply would leave.
    Left { why: WhyLeft, dropped: bool },

    /// The thing is there and is lusid's, and something installed still
    /// comes from it, as an application or a runtime from a Flatpak
    /// remote, so its removal would fail. It was left as it is, with no
    /// operation and nobody asked, and the run's set keeps the key: a
    /// later apply removes the thing once nothing comes from it. A
    /// preview sends it too.
    InUse {},
}

impl Removal {
    /// What a reader shows a person of it, in one line.
    pub fn words(&self) -> String {
        let paths: Vec<String> = self.paths.iter().map(PlanPath::to_string).collect();
        let thing = format!("{} ({})", self.key, paths.join(", "));
        match &self.came {
            RemovalCame::Removed {} => {
                format!("removed {thing}, which lusid made and the description stopped naming")
            }
            RemovalCame::NothingThere {} => format!(
                "nothing was there to remove at {thing}, which the set recorded as made by \
                 lusid: the set holds it no longer"
            ),
            RemovalCame::HeldByOthers { sets } => format!(
                "left {thing}, which {} came to hold before this run took the sets' lock: \
                 dropped from this run's set, and not removed",
                held_by(sets)
            ),
            RemovalCame::Left { why, dropped } => {
                // A file with nothing recorded may be of a secret's
                // content, the one a person most wants gone, so its line
                // says so and the two ways to take it off the machine. A
                // directory's line says the same two ways.
                // An apt repository is two files, so its line names the
                // one that is not as written.
                let of_a_repo = self.key.resource_type() == AptRepo::ID;
                let sources_file;
                let key_file;
                let both_stay = ". Both of its files stay on the machine: to take them off, \
                                 delete them by hand, or keep its item with `state: \"absent\"` \
                                 for one run";
                let (why, how) = match why {
                    WhyLeft::NotAsWritten if of_a_repo => {
                        sources_file = format!(
                            "its sources file, {}, is not as lusid last wrote it",
                            apt_repo::sources_path(self.key.name())
                        );
                        (sources_file.as_str(), both_stay)
                    }
                    WhyLeft::KeyFileNotAsWritten => {
                        key_file = format!(
                            "its key file, {}, is not as lusid last wrote it",
                            apt_repo::key_path(self.key.name())
                        );
                        (key_file.as_str(), both_stay)
                    }
                    WhyLeft::NothingRecorded if of_a_repo => (
                        "the set holds nothing of what lusid wrote of one of its two files \
                         that is there, so nothing says that it is as lusid wrote it: an \
                         older lusid recorded it, or lusid could not read the key it downloaded",
                        both_stay,
                    ),
                    WhyLeft::NotEmpty => (
                        "it is a directory that holds something, and a removal takes a \
                         directory only where it is empty",
                        ". It stays on the machine with all it holds: to take it off, remove \
                         it by hand, or name its path in a `@resource/directory` item with \
                         `state: \"absent\"` for one run",
                    ),
                    WhyLeft::NotADirectory => (
                        "what is at its path is no directory, as a link is not, so nothing \
                         says that lusid wrote it",
                        "",
                    ),
                    WhyLeft::NotAsWritten => ("it is not as lusid last wrote it", ""),
                    WhyLeft::Shipped => (
                        "a package ships it, as a file of flatpak's `remotes.d` names it, so it \
                         may be the package's",
                        "",
                    ),
                    WhyLeft::NothingRecorded => (
                        "the set holds nothing of what lusid wrote there, so nothing says that \
                         it is as lusid wrote it. It may hold a secret: an older lusid recorded \
                         it, or what lusid wrote of a secret there is beside the set no longer",
                        ". It stays on the machine, whatever it holds: to take it off, delete \
                         it by hand, or name its path in a `@resource/file` item with `state: \
                         \"absent\"` for one run",
                    ),
                };
                let (left, set) = match dropped {
                    true => ("left", "dropped from this run's set, and not removed"),
                    false => (
                        "would leave",
                        "an apply drops it from this run's set, and does not remove it",
                    ),
                };
                format!(
                    "{left} {thing}, which lusid made and the description stopped naming, as \
                     it is, since {why}: {set}{how}"
                )
            }
            RemovalCame::InUse {} => format!(
                "kept {thing}, which lusid made and the description stopped naming, since \
                 something installed still comes from it: it stays in this run's set, and an \
                 apply removes it once nothing does. `flatpak list --all --columns=ref,origin` shows \
                 what comes from a remote, and `flatpak uninstall --unused` takes a runtime \
                 that no application needs"
            ),
        }
    }
}

/// The sets that hold a key, as a line names them: `the set infra`.
fn held_by(sets: &[String]) -> String {
    match sets {
        [set] => format!("the set {set}"),
        sets => format!("the sets {}", sets.join(", ")),
    }
}

/// One key a managed set holds that the plan stopped naming, and that
/// another set of the machine holds too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldByOthers {
    /// What the thing is on the machine.
    pub key: AtomKey,

    /// The path of each plan item that declared it, as the apply of the
    /// run's own set that last applied it read the plan.
    pub paths: Vec<PlanPath>,

    /// Each other set that holds the key, one or more, by its name, in
    /// the names' order. In a user's own run the sets of that user come
    /// first, and after them the machine's, each said as
    /// `<name> (the machine's)`, which is no set's name. A set nothing
    /// writes any more holds its keys for good, and this is the one
    /// place that says which set keeps a thing.
    pub sets: Vec<String>,
}

/// One key a managed set holds that the plan stopped naming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnnamedKey {
    /// What the thing is on the machine.
    pub key: AtomKey,

    /// The path of each plan item that declared it, as the apply that
    /// last applied it read the plan.
    pub paths: Vec<PlanPath>,
}

impl Unnamed {
    /// What a reader shows a person of it: one line where the machine
    /// has no set, and else one for each lot that holds a key: what is
    /// forgotten, what waits, what is left, what the plan names to
    /// forget, what another set holds and what an apply removes.
    pub fn words(&self) -> Vec<String> {
        self.words_naming(self.removing.len())
    }

    /// [`Unnamed::words`], where the line of what an apply removes, the
    /// last, names only the first `most` things. The line still counts
    /// them all, so a reader short of room can say how many it leaves out.
    pub fn words_naming(&self, most: usize) -> Vec<String> {
        let Self {
            no_set,
            forgotten,
            waiting,
            left,
            named_to_forget,
            held_by_others,
            removing,
        } = self;
        let listed = |keys: &[UnnamedKey]| {
            let keys: Vec<String> = keys.iter().map(UnnamedKey::words).collect();
            keys.join(", ")
        };
        let mut words = Vec::new();
        if *no_set {
            words.push(
                "the machine holds no set of this run's name, so nothing the description \
                 stopped naming is known: nothing is forgotten, and nothing waits on an undo"
                    .to_owned(),
            );
        }
        if !forgotten.is_empty() {
            words.push(format!(
                "the description stopped naming {} thing(s) lusid found or changed, which an \
                 apply forgets and leaves on the machine as lusid last left them: {}",
                forgotten.len(),
                listed(forgotten)
            ));
        }
        if !waiting.is_empty() {
            words.push(format!(
                "the description stopped naming {} thing(s) lusid made, which stay on the \
                 machine and in the set, and wait on an undo their type has not built, or one \
                 a machine that is not booted cannot make: {}",
                waiting.len(),
                listed(waiting)
            ));
        }
        if !left.is_empty() {
            words.push(format!(
                "the description stopped naming {} thing(s) lusid made and leaves, \
                 which stay on the machine as they are, and which an apply drops from \
                 the set, so lusid tracks them no longer: {}",
                left.len(),
                listed(left)
            ));
        }
        if !named_to_forget.is_empty() {
            words.push(format!(
                "the plan names {} thing(s) to forget that its set holds, which stay on the \
                 machine as they are, and which an apply drops from the set, so lusid tracks \
                 them no longer: {}",
                named_to_forget.len(),
                listed(named_to_forget)
            ));
        }
        if !held_by_others.is_empty() {
            let keys: Vec<String> = held_by_others.iter().map(HeldByOthers::words).collect();
            words.push(format!(
                "the description stopped naming {} thing(s) another set of the machine still \
                 holds, which an apply drops from this run's set and never removes: {}",
                held_by_others.len(),
                keys.join("; ")
            ));
        }
        if !removing.is_empty() {
            words.push(format!(
                "the description stopped naming {} thing(s) lusid made, which an apply \
                 removes once that is approved, in this order: {}",
                removing.len(),
                listed(&removing[..most.min(removing.len())])
            ));
        }
        words
    }
}

impl UnnamedKey {
    /// The key, with where the plan last declared it: `file:/etc/motd
    /// (web/motd)`.
    fn words(&self) -> String {
        let paths: Vec<String> = self.paths.iter().map(PlanPath::to_string).collect();
        format!("{} ({})", self.key, paths.join(", "))
    }
}

impl HeldByOthers {
    /// The key, with where the plan last declared it and each set that
    /// holds it: `file:/etc/motd (web/motd), held by the set wormfarm-nas`.
    fn words(&self) -> String {
        let paths: Vec<String> = self.paths.iter().map(PlanPath::to_string).collect();
        let sets = held_by(&self.sets);
        format!("{} ({}), held by {sets}", self.key, paths.join(", "))
    }
}

/// A record an apply could not read for what its run left owed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordNotRead {
    /// The run whose record it is.
    pub run: RunName,

    /// Why it was not read, in words.
    pub why: String,
}

/// A plan item whose handlers a run carried in and drops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dropped {
    /// The item, by its path.
    pub item: PlanPath,

    /// Why the plan gives the item no handlers to fire.
    pub why: DroppedWhy,
}

/// Why a run drops the handlers it carried in for an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DroppedWhy {
    /// The plan holds no item of that path: it was removed, or its `id`
    /// or that of a plan call above it was renamed.
    ItemGone,

    /// The plan's item has no `on_change` now.
    NoOnChange,

    /// The plan's item has an `on_change` and no atom, so nothing can
    /// fire it.
    NoAtom,
}

impl DroppedWhy {
    /// Why, in the words a reader puts after the item's path.
    pub fn words(self) -> &'static str {
        match self {
            DroppedWhy::ItemGone => "the plan holds no such item now",
            DroppedWhy::NoOnChange => "the item has no on_change now",
            DroppedWhy::NoAtom => "the item has no atom now",
        }
    }
}

/// One row in [`EpochSummary::change_labels`]: a per-atom one-liner so the
/// consumer can list "what's about to apply" without re-rendering the full
/// `ResourceChange` tree itself. `atom` is the key of the atom that changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangeLabel {
    pub atom: AtomKey,
    pub kind: ChangeKind,
    pub summary: String,
}

/// Payload for [`AppUpdate::EpochReady`]: which ask it is, counts to size
/// the prompt header, a (possibly truncated) list of per-atom one-liners,
/// and each handler a yes approves. `truncated_count` is the number of
/// additional change labels not included in `change_labels` (zero when the
/// list is complete).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpochSummary {
    /// Which ask this is: an epoch's, or an unknown's in a run held to a
    /// change set.
    pub ask: EpochAsk,
    pub atoms_total: usize,
    pub atoms_changed: usize,
    /// Each handler a yes approves, as a change set holds one: in an
    /// epoch's ask those due in the epoch, and in an unknown's those its
    /// change fires, whichever epoch each is due in.
    pub handlers: Vec<FiredHandler>,
    pub change_labels: Vec<ChangeLabel>,
    pub truncated_count: usize,
}

/// Which ask an [`AppUpdate::EpochReady`] is. A reader that comes back to
/// a run knows only what the stream says, so the stream tells the two
/// apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EpochAsk {
    /// An epoch's, in an apply with no change set: what the epoch would
    /// change and the handlers due in it.
    Epoch,

    /// An unknown's, in a run held to a change set: the changes the
    /// preview could not know, which nothing approved, and the handlers
    /// they fire. The rest of the epoch is as approved.
    Unknown,

    /// The password's ask, [`AppUpdate::SudoAsks`], and no epoch's: `sudo`
    /// wants a password of the run. No [`EpochSummary`] holds it. It is in
    /// a [`RunEnding::NeedsApproval`] where nobody was there to give the
    /// password, whose `resource_epoch` is then 0, the epoch the run had
    /// not begun, and whose `differences` is empty.
    Sudo,

    /// The removals', in an apply with no change set, and no epoch's:
    /// the things lusid made that the plan stopped naming, which a yes
    /// has removed before the first epoch is probed. Its
    /// [`AppUpdate::EpochReady`] has `resource_epoch` 0, the epoch the
    /// run has not begun. Its summary's `change_labels` name each thing
    /// by its key, which is of no atom of the tree, `atoms_total` counts
    /// the removals the run read and `atoms_changed` those that delete
    /// something, and it holds no handler: a removal fires none.
    Removals,
}

impl EpochAsk {
    /// What a run that needed approval stopped on, where its ask was this
    /// one and its ending holds `differences`: the words a reader puts
    /// after "needs approval at epoch N: ". An unknown's ask names each
    /// difference, as [`Unapproved::named`] does. An epoch's has none to
    /// name, and says that nobody answered it.
    pub fn unanswered(self, differences: &[Unapproved]) -> String {
        match self {
            EpochAsk::Unknown => Unapproved::named(differences),
            EpochAsk::Epoch => "nobody was there to answer the epoch's ask".to_owned(),
            EpochAsk::Removals => {
                "nobody was there to answer the ask about what the run would remove: nothing \
                 was removed"
                    .to_owned()
            }
            EpochAsk::Sudo => format!(
                "sudo asked for a password, and nobody gave it: a run waits {} at that ask for a \
                 person to attach",
                ask_limit_words()
            ),
        }
    }
}

/// One atom that a run of a part of the plan covers: an entry of
/// [`AppUpdate::RunCovers`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Covered {
    /// The atom's key.
    pub atom: AtomKey,
    /// Whether the run covers the atom only because a selected atom
    /// requires it: no name of the selection names it.
    pub pulled_in: bool,
}

/// Which phase an [`AppUpdate::OperationsApplyEpochAdded`] belongs to, of
/// a resource epoch or ahead of the first. `Change` is the change ops produced by the epoch's atoms;
/// `OnChange` is the `on_change` handlers fired after `Change` completes for
/// any handler-bearing plan-item branch whose latest atom landed in this
/// epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Phase {
    Change,
    OnChange,
    /// The operations of one removal, of a thing lusid made that the
    /// plan stopped naming. They run before the first epoch is probed,
    /// and their `resource_epoch` is 0, the epoch the run has not begun.
    Removal,
}

/// Which of an operation's two outputs an event is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

/// Per-internal-op-epoch metadata stored on [`AppView`] in parallel to
/// [`AppView::operations_epochs`]. Indexed by `epoch_index` (the global,
/// monotonically increasing counter shipped on each
/// [`AppUpdate::OperationsApplyEpochAdded`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationEpochMeta {
    pub resource_epoch: usize,
    pub phase: Phase,
}

/// One operation's live state during the apply phase. Stdout/stderr bytes
/// are not kept here: consumers that want a terminal-style view (the TUI)
/// stream the wire events directly into a `vt100::Parser`, and the plain
/// renderer prints each event as it arrives. Accumulating the full byte
/// transcript here would double-buffer for no current consumer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationView {
    pub label: Operation,
    pub is_complete: bool,
    pub error: Option<String>,
}

impl OperationView {
    fn new(label: Operation) -> Self {
        Self {
            label,
            is_complete: false,
            error: None,
        }
    }
}

/// Per-leaf lifecycle. Each atom in the atoms tree transitions through these
/// states monotonically as `AppUpdate` events arrive. Transitions are
/// validated at runtime; an invalid (prior_state, event) pair returns
/// `AppViewError::InvalidLeafTransition`.
///
/// ```text
/// Planned -> Probing -> Probed -> NoChange   (terminal)
///       |          |         \-> Changed { ops: None } -> Changed { ops: Some } -> Failed   (terminal)
///       |          |-> Unknown       (terminal)
///       |          |-> ProbeFailed   (terminal)
///       |          \-> ProbeCut      (terminal)
///       |-> Unknown   (terminal)
///       \-> LeftOut   (terminal)
/// ```
///
/// An atom that a run of a part of the plan leaves out has no event of
/// its own. [`AppUpdate::RunCovers`] names the atoms the run covers, and
/// moves every other atom from `Planned` to `LeftOut`. It comes before any
/// probe, so it is refused where an atom is past `Planned`.
/// [`AppUpdate::RunLeaves`] names the atoms a run of one side leaves to
/// the other, and moves each from `Planned` to `LeftOut`, with the side
/// it is left to.
///
/// An atom that cannot be probed yet has no event of its own either. A
/// preview's [`AppUpdate::ChangeSet`] answers unknown for it, and that
/// event moves it from `Probing` to `Unknown`. An atom behind a probe
/// that failed is not probed, and the same answer moves it there from
/// `Planned`.
///
/// A probe has no event for its failure. In a preview the change set
/// answers failed for its atom, and moves it from `Probing` to
/// `ProbeFailed`. The final event, [`AppUpdate::RunEnded`], ends every
/// probe still out: the atom its error names, where the run failed on a
/// probe, goes to `ProbeFailed`, and every other atom in `Probing` goes to
/// `ProbeCut`. So no atom is `Probing` once the final event is folded.
///
/// The lifecycle is per-leaf; events for different leaves interleave because
/// the apply loop probes each epoch's atoms in parallel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum LeafState {
    Planned {
        resource: Resource,
    },
    Probing {
        resource: Resource,
    },
    Probed {
        resource: Resource,
        state: ResourceState,
    },
    NoChange {
        resource: Resource,
        state: ResourceState,
    },
    Changed {
        resource: Resource,
        state: ResourceState,
        change: ResourceChange,
        /// Populated when `OperationsNode` arrives. The `u64` is a monotonic
        /// arrival counter used to pin splice order during the operations
        /// projection so arena indices stay stable across renders.
        ops: Option<(PlanTree<Operation>, u64)>,
    },
    /// One of the atom's change-phase or on-change-phase ops failed during
    /// apply. The atom's change/ops payloads are preserved so the per-stage
    /// projections still show what was planned; the live op error lives on
    /// the corresponding [`OperationView`] in `operations_epochs`.
    Failed {
        resource: Resource,
        state: ResourceState,
        change: ResourceChange,
        ops: (PlanTree<Operation>, u64),
        error: String,
    },
    /// The atom's probe failed: `error` is its message, the final event's
    /// where the failure ended the run and the change set's answer's in a
    /// preview, which goes on. No state was read, so there is no change
    /// and no operation to show.
    ProbeFailed {
        resource: Resource,
        error: String,
    },
    /// The atom's probe was started and the run ended with no answer sent
    /// for it, most often because another atom's probe failed. Its state
    /// is not known, and nothing says how its own probe ended.
    ProbeCut {
        resource: Resource,
    },
    /// The atom cannot be probed until something it requires is there, or
    /// stands behind a probe that failed, and a preview's change set
    /// answers unknown for it. No state was read,
    /// so there is no change and no operation to show.
    Unknown {
        resource: Resource,
    },
    /// The run covers a part of the plan, and the atom is not of it: no
    /// name of the selection names it, and no selected atom requires it.
    /// Or the run was told a side, and the atom is of the other. The run
    /// neither probes nor changes it, so it waits for nothing.
    LeftOut {
        resource: Resource,
        /// The side the atom is left to, where the run's side left it
        /// ([`AppUpdate::RunLeaves`]), and `None` where its selection
        /// did.
        to: Option<Side>,
    },
}

impl LeafState {
    /// Stable name for error messages.
    fn name(&self) -> &'static str {
        match self {
            LeafState::Planned { .. } => "Planned",
            LeafState::Probing { .. } => "Probing",
            LeafState::Probed { .. } => "Probed",
            LeafState::NoChange { .. } => "NoChange",
            LeafState::Changed { ops: None, .. } => "Changed { ops: None }",
            LeafState::Changed { ops: Some(_), .. } => "Changed { ops: Some }",
            LeafState::Failed { .. } => "Failed",
            LeafState::ProbeFailed { .. } => "ProbeFailed",
            LeafState::ProbeCut { .. } => "ProbeCut",
            LeafState::Unknown { .. } => "Unknown",
            LeafState::LeftOut { .. } => "LeftOut",
        }
    }

    pub fn resource(&self) -> &Resource {
        match self {
            LeafState::Planned { resource }
            | LeafState::Probing { resource }
            | LeafState::Probed { resource, .. }
            | LeafState::NoChange { resource, .. }
            | LeafState::Changed { resource, .. }
            | LeafState::Failed { resource, .. }
            | LeafState::ProbeFailed { resource, .. }
            | LeafState::ProbeCut { resource }
            | LeafState::Unknown { resource }
            | LeafState::LeftOut { resource, .. } => resource,
        }
    }
}

/// Arena tree of resource atoms. Root index is 0. Branches carry the
/// planner's [`PlanMeta`] (id / requires / required_by / handlers); leaves
/// carry each atom's names and its state. The per-stage projections shown
/// in the TUI are derived from this tree.
///
/// An arena index is the fold's own address for a node, and that of the
/// renderers that read this tree. It is no name: no event holds one, and
/// nothing shown to a person does.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ResourcesTree {
    pub nodes: Vec<Option<ResourcesNode>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum ResourcesNode {
    Branch {
        meta: PlanMeta,
        children: Vec<usize>,
    },
    Leaf {
        /// The atom's key, which is how an event names it.
        key: AtomKey,
        /// The path of each plan item that declares the atom.
        paths: Vec<PlanPath>,
        state: LeafState,
        /// What the atom wants that the run leaves, since its machine is
        /// not booted or since its upgrade leaves a package: `Some`
        /// once an [`AppUpdate::ResourceLeftOffline`] names the atom. A
        /// leaf that is `NoChange` with something left is not as the
        /// plan wants it.
        left_offline: Option<Left>,
    },
}

impl ResourcesTree {
    /// The arena index of the leaf of the atom `key` names, or `None`
    /// where the tree holds no such atom.
    ///
    /// Note(cc): this walks the nodes, so the tree holds no index of its
    /// keys that could come apart from them. A plan of so many atoms that
    /// the fold's walk for each event shows is the trigger for one.
    pub fn index_of(&self, key: &AtomKey) -> Option<usize> {
        self.nodes.iter().position(
            |node| matches!(node, Some(ResourcesNode::Leaf { key: of_leaf, .. }) if of_leaf == key),
        )
    }

    /// Iterate over every live leaf's state, in arena order.
    pub fn leaves(&self) -> impl Iterator<Item = &LeafState> {
        self.nodes.iter().filter_map(|n| match n.as_ref()? {
            ResourcesNode::Leaf { state, .. } => Some(state),
            ResourcesNode::Branch { .. } => None,
        })
    }
}

/// Per-stage lifecycle marker for a [`ProjectedTree`] leaf. Tracks
/// pre-event / in-flight / completed phases parallel to [`LeafState`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Lifecycle<T> {
    NotStarted,
    Started,
    Complete(T),
}

impl<T> Lifecycle<T> {
    pub fn as_complete(&self) -> Option<&T> {
        match self {
            Lifecycle::Complete(value) => Some(value),
            _ => None,
        }
    }
}

/// Arena node in a [`ProjectedTree`]. Branches carry the source [`PlanMeta`];
/// leaves carry a [`Lifecycle`] over the relevant domain payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum ProjectedNode<T> {
    Branch {
        meta: PlanMeta,
        children: Vec<usize>,
    },
    Leaf {
        lifecycle: Lifecycle<T>,
    },
}

/// Arena-backed projection of the atoms tree, parameterised by the per-leaf
/// payload type (one of `ResourceParams`, `Resource`, `ResourceState`,
/// `ResourceChange`, `Operation`). Slots are `Vec<Option<Node>>`; missing
/// children / out-of-bounds indices are tolerated (lenient rendering).
/// Subtrees are appended; "replace subtree at index" recursively clears the
/// old children before writing the new.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectedTree<T> {
    nodes: Vec<Option<ProjectedNode<T>>>,
}

#[derive(Debug, Error)]
pub enum ProjectedTreeError {
    #[error("index {0} is out of bounds")]
    IndexOutOfBounds(usize),

    #[error("node at index {0} is None")]
    NodeMissing(usize),
}

impl<T> ProjectedTree<T> {
    pub const fn root_index() -> usize {
        0
    }

    pub fn nodes(&self) -> &[Option<ProjectedNode<T>>] {
        &self.nodes
    }

    pub fn get(&self, index: usize) -> Result<&ProjectedNode<T>, ProjectedTreeError> {
        let slot = self
            .nodes
            .get(index)
            .ok_or(ProjectedTreeError::IndexOutOfBounds(index))?;
        slot.as_ref().ok_or(ProjectedTreeError::NodeMissing(index))
    }
}

impl<T: Clone> ProjectedTree<T> {
    /// Replace the subtree at `root_index` with a [`PlanTree<T>`]; each leaf
    /// becomes `Lifecycle::Complete(node)` and each branch keeps its meta.
    /// Pre-existing descendants are recursively tombstoned.
    fn splice_plan_subtree(&mut self, root_index: usize, subtree: PlanTree<T>) {
        if let Some(Some(ProjectedNode::Branch { children, .. })) = self.nodes.get(root_index) {
            for child in children.clone() {
                tombstone_subtree(&mut self.nodes, child);
            }
        }
        replace_with_plan_subtree(&mut self.nodes, root_index, subtree);
    }
}

fn tombstone_subtree<T>(nodes: &mut Vec<Option<ProjectedNode<T>>>, root_index: usize) {
    if let Some(Some(ProjectedNode::Branch { children, .. })) = nodes.get(root_index) {
        for child in children.clone() {
            tombstone_subtree(nodes, child);
        }
    }
    if root_index < nodes.len() {
        nodes[root_index] = None;
    }
}

fn replace_with_plan_subtree<T>(
    nodes: &mut Vec<Option<ProjectedNode<T>>>,
    root_index: usize,
    subtree: PlanTree<T>,
) {
    match subtree {
        Tree::Leaf { meta: _, node } => {
            if root_index >= nodes.len() {
                nodes.resize_with(root_index + 1, || None);
            }
            nodes[root_index] = Some(ProjectedNode::Leaf {
                lifecycle: Lifecycle::Complete(node),
            });
        }
        Tree::Branch { meta, children } => {
            let mut child_indices = Vec::with_capacity(children.len());
            for child in children {
                let child_index = append_plan_subtree(nodes, child);
                child_indices.push(child_index);
            }
            if root_index >= nodes.len() {
                nodes.resize_with(root_index + 1, || None);
            }
            nodes[root_index] = Some(ProjectedNode::Branch {
                meta,
                children: child_indices,
            });
        }
    }
}

fn append_plan_subtree<T>(
    nodes: &mut Vec<Option<ProjectedNode<T>>>,
    subtree: PlanTree<T>,
) -> usize {
    match subtree {
        Tree::Leaf { meta: _, node } => {
            let index = nodes.len();
            nodes.push(Some(ProjectedNode::Leaf {
                lifecycle: Lifecycle::Complete(node),
            }));
            index
        }
        Tree::Branch { meta, children } => {
            let index = nodes.len();
            nodes.push(Some(ProjectedNode::Branch {
                meta,
                children: Vec::new(),
            }));
            let mut child_indices = Vec::with_capacity(children.len());
            for child in children {
                let child_index = append_plan_subtree(nodes, child);
                child_indices.push(child_index);
            }
            if let Some(ProjectedNode::Branch { children, .. }) = nodes[index].as_mut() {
                *children = child_indices;
            }
            index
        }
    }
}

/// Build a fully-Complete [`ProjectedTree<T>`] from a [`PlanTree<T>`]. Used
/// for inputs that arrive whole (resource_params).
fn project_plan_tree<T>(tree: PlanTree<T>) -> ProjectedTree<T> {
    let mut nodes = Vec::new();
    append_plan_subtree(&mut nodes, tree);
    ProjectedTree { nodes }
}

/// Coarse pipeline progress derived from the `AppView`'s data. One traversal
/// of the leaf set produces the variant; downstream consumers (follow-mode
/// stage selection, feedback-line text) read this instead of walking again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineProgress {
    AwaitingParams,
    AwaitingResources,
    AwaitingStates,
    Probing,
    SomeResolved,
    SomeOpsExpanded,
    Applying,
    Done,
}

/// A run's view, folded from its events, which every reader of a run
/// shares. It holds nothing of a screen. Per-leaf lifecycle lives in
/// `resources`; the four per-stage projections (resources /
/// resource_states / resource_changes / operations_tree) are produced from
/// it on demand. `operations_epochs` holds each op epoch's operations as
/// they are applied, untouched by the projection.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct AppView {
    pub resource_params: Option<ProjectedTree<ResourceParams>>,
    pub resources: Option<ResourcesTree>,
    pub operations_epochs: Vec<Vec<OperationView>>,
    /// Per-internal-op-epoch metadata (resource_epoch, phase) parallel to
    /// `operations_epochs`. Same length as that vec after each
    /// `OperationsApplyEpochAdded` is folded.
    pub operation_epoch_meta: Vec<OperationEpochMeta>,
    /// Total resource-epoch count, set by `PipelineInfo`. `None` until that
    /// event arrives; consumers should display `?` until then.
    pub resource_epochs_total: Option<usize>,
    /// The resource epoch of each atom, by the arena index of its leaf.
    /// Set by `PipelineInfo`, which names each atom by its key, and empty
    /// until that event arrives. A branch has no entry.
    pub atom_epoch: HashMap<usize, usize>,
    /// Whether any leaf has reached `Changed`. Also set by a succeeded
    /// [`AppUpdate::RunEnded`]'s payload (the producer's authoritative bit)
    /// so a dropped per-leaf event doesn't leave this false. Once true,
    /// stays true. A leaf reaches `Changed` when its change is found, not
    /// when it is made, so this is true after a preview that found one,
    /// whose final event says `had_changes: false`.
    pub had_changes: bool,
    /// What the whole plan would change: `Some` once a preview's
    /// [`AppUpdate::ChangeSet`] is folded, and `None` in every other run.
    pub change_set: Option<ChangeSet>,
    /// What the run said of itself as it began: `Some` once
    /// [`AppUpdate::RunStarted`] is folded.
    pub started: Option<RunStart>,
    /// The `on_change` operations that were nothing to do, since the
    /// machine is not booted, each list with its resource epoch: an entry
    /// for each [`AppUpdate::OperationsLeftOffline`] folded.
    pub operations_left_offline: Vec<(usize, Vec<Operation>)>,
    /// What the run applied with no approval, since the machine is not
    /// booted, each summary with its resource epoch: an entry for each
    /// [`AppUpdate::UnknownsAppliedOffline`] folded.
    pub unknowns_applied_offline: Vec<(usize, EpochSummary)>,
    /// The plan items whose `on_change` handlers the run leaves owed, each
    /// by its path, in the order they came to be owed: each item of the
    /// run's plan file that it carried in
    /// ([`AppUpdate::HandlersCarriedIn`]) or that a
    /// [`AppUpdate::HandlersOwed`] named, less each a later
    /// [`AppUpdate::HandlersSettled`] or [`AppUpdate::HandlersDropped`]
    /// named. It holds whether or not a final event is folded, so for a
    /// stream that a killed worker left with none. An item of another
    /// plan file that the run carries on is none of these: the event
    /// that carried it in names it.
    pub owed: Vec<PlanPath>,
    /// What told the run to stop: `Some` once
    /// [`AppUpdate::RunToldToStop`] is folded. A run that was told and has
    /// not ended is stopping: it starts nothing more once what it has out
    /// has ended. It stays `Some` however the run then ends.
    pub told_to_stop: Option<ToldBy>,
    /// The plan file the run's managed set names, where it is another
    /// than the run's own: `Some` once
    /// [`AppUpdate::SetNamesAnotherPlan`] is folded.
    pub set_names_another_plan: Option<AnotherPlan>,
    /// What the run's version lists say of each package manager, as far
    /// as they are folded: an entry for each manager a
    /// [`AppUpdate::VersionList`] named. No whole list is kept once the
    /// manager's list after is folded.
    pub version_lists: BTreeMap<PackageManager, VersionLists>,
    /// What the run's managed set holds that the plan stopped naming:
    /// `Some` once [`AppUpdate::SetHoldsUnnamed`] is folded. Its keys are
    /// of no atom of the tree, and are kept here, beside it.
    pub set_holds_unnamed: Option<Unnamed>,
    /// What came of each removal the run made or passed over, in the
    /// order they ended: an entry for each [`AppUpdate::Removal`] folded.
    /// Their keys are of no atom of the tree either.
    pub removals: Vec<Removal>,
    /// How the run ended, with the error of a failed run: `Some` once
    /// [`AppUpdate::RunEnded`] is folded. The view cannot see its stream
    /// end, so `None` is a run still going or one that ended with no final
    /// event, which the consumer tells apart.
    pub ending: Option<RunEnding>,
    /// Monotonic counter stamped on each successful `OperationsNode` event
    /// so the operations projection can splice in arrival order.
    ops_seq_counter: u64,
}

#[derive(Debug, Error)]
pub enum AppViewError {
    #[error("operation index out of bounds: epoch={0}, op={1}")]
    OperationIndexOutOfBounds(usize, usize),

    /// `OperationsApplyEpochAdded` is the only event that grows
    /// `operations_epochs`; the producer must emit them strictly in order
    /// (epoch 0, then 1, then 2, ...). Anything else means the protocol
    /// stream is corrupt or the producer has a bug.
    #[error("operations-apply epoch index {got} arrived but expected {expected}")]
    NonMonotonicEpochIndex { got: usize, expected: usize },

    /// An event names an atom before the tree that holds the atoms.
    #[error("event {event} names the atom {atom}, but no resources tree has been received yet")]
    NoResourcesTree { event: &'static str, atom: AtomKey },

    /// An event names an atom by a key that no leaf of the tree has.
    #[error(
        "event {event} names the atom {atom}, but the resources tree holds no atom of that key"
    )]
    NoSuchAtom { event: &'static str, atom: AtomKey },

    /// An event asks of an atom a step that its state does not allow. See
    /// [`LeafState`].
    #[error(
        "event {event} names the atom {atom}, which is in state {state}; transition not allowed"
    )]
    InvalidLeafTransition {
        event: &'static str,
        atom: AtomKey,
        state: &'static str,
    },

    /// What a run covers came after one of its probes had started, or
    /// after an earlier [`AppUpdate::RunCovers`] had left an atom out.
    /// `atom` is an atom that is past `Planned`, which the event may cover
    /// or leave out.
    #[error(
        "event RunCovers came with the atom {atom} in state {state}, and a run says what it covers before its first probe"
    )]
    CoveredTooLate { atom: AtomKey, state: &'static str },

    /// A key names one atom, so an event that names an atom by its key
    /// would name two.
    #[error("the resources tree holds two atoms of the key {atom}")]
    KeyNamesTwoAtoms { atom: AtomKey },
}

/// Fold `update` into `owed`, the items of a run's own plan file whose
/// handlers the run leaves owed so far, in the order they came to be owed:
/// an item the run carried in ([`AppUpdate::HandlersCarriedIn`]) or that
/// [`AppUpdate::HandlersOwed`] names is added once, and one
/// [`AppUpdate::HandlersSettled`] or [`AppUpdate::HandlersDropped`] names
/// is taken out. Every other event leaves it as it is. [`AppView::owed`]
/// is folded by it, and so is a reader that keeps nothing else of a run.
pub fn fold_owed(owed: &mut Vec<PlanPath>, update: &AppUpdate) {
    let mut add = |item: &PlanPath| {
        if !owed.contains(item) {
            owed.push(item.clone());
        }
    };
    match update {
        AppUpdate::HandlersCarriedIn { items, .. } => {
            items.iter().for_each(|carried| add(&carried.item));
        }
        AppUpdate::HandlersOwed { items } => items.iter().for_each(add),
        AppUpdate::HandlersSettled { items } => owed.retain(|item| !items.contains(item)),
        AppUpdate::HandlersDropped { items } => {
            owed.retain(|item| !items.iter().any(|dropped| dropped.item == *item));
        }
        _ => {}
    }
}

/// Whether `line`, one line of a stream, holds an event that how a run
/// ended is folded from: the four [`fold_owed`] reads,
/// [`AppUpdate::RunToldToStop`] and the final event,
/// [`AppUpdate::RunEnded`]. The line is read for its event's name alone,
/// so a line of any length costs no more than its reading, and a line that
/// is no event of this version is none of these.
///
/// A worker that writes a part of a record writes each such line of the
/// rest of it, so that its reader says how the run ended, and what it
/// leaves owed, without the whole record. An event that says more of a
/// run's end gets its name here as it is made.
pub fn says_how_a_run_ended(line: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Line {
        #[serde(rename = "event")]
        _event: Event,
    }

    #[derive(Deserialize)]
    enum Event {
        HandlersCarriedIn(IgnoredAny),
        HandlersOwed(IgnoredAny),
        HandlersSettled(IgnoredAny),
        HandlersDropped(IgnoredAny),
        RunToldToStop(IgnoredAny),
        RunEnded(IgnoredAny),
    }

    serde_json::from_slice::<Line>(line).is_ok()
}

impl AppView {
    /// Fold one [`AppUpdate`] into the view. See [`LeafState`] for the
    /// per-leaf transition diagram.
    pub fn update(mut self, update: AppUpdate) -> Result<Self, AppViewError> {
        use AppUpdate::*;
        match update {
            // The reader of the stream has checked the version by the time
            // it is folded ([`StreamReader`]), and the view shows none.
            StreamVersion { .. } => {}

            RunStarted(start) => {
                self.started = Some(start);
            }

            ResourceParams { resource_params } => {
                self.resource_params = Some(project_plan_tree(resource_params));
            }

            PipelineInfo {
                resource_epochs_total,
                atom_epoch,
            } => {
                self.resource_epochs_total = Some(resource_epochs_total);
                self.atom_epoch = atom_epoch
                    .into_iter()
                    .map(|(atom, epoch)| Ok((self.leaf_index("PipelineInfo", &atom)?, epoch)))
                    .collect::<Result<_, AppViewError>>()?;
            }

            // The full atoms tree arrives as one `ResourcesNode` event.
            // Start/Complete bracket it for the consumer.
            ResourcesStart {} => {}
            ResourcesNode { tree } => {
                self.resources = Some(build_resources_tree(tree)?);
            }
            ResourcesComplete {} => {}

            RunCovers { covered } => {
                let kept = covered
                    .iter()
                    .map(|entry| self.leaf_index("RunCovers", &entry.atom))
                    .collect::<Result<HashSet<usize>, AppViewError>>()?;
                self.leave_out_all_but(&kept)?;
            }

            RunLeaves { side, atoms } => {
                for atom in &atoms {
                    self.transition_leaf("RunLeaves", atom, |state| match state {
                        LeafState::Planned { resource } => Ok(LeafState::LeftOut {
                            resource: resource.clone(),
                            to: Some(side.other()),
                        }),
                        other => Err(other.name()),
                    })?;
                }
            }

            ResourceStatesNodeStart { atom } => {
                self.transition_leaf("ResourceStatesNodeStart", &atom, |state| match state {
                    LeafState::Planned { resource } => Ok(LeafState::Probing {
                        resource: resource.clone(),
                    }),
                    other => Err(other.name()),
                })?;
            }
            ResourceStatesNodeComplete { atom, state } => {
                self.transition_leaf("ResourceStatesNodeComplete", &atom, |prev| match prev {
                    LeafState::Probing { resource } => Ok(LeafState::Probed {
                        resource: resource.clone(),
                        state: state.clone(),
                    }),
                    other => Err(other.name()),
                })?;
            }
            ResourceChangesNode { atom, change } => {
                let is_change = change.is_some();
                self.transition_leaf("ResourceChangesNode", &atom, |prev| match prev {
                    LeafState::Probed {
                        resource,
                        state: probed_state,
                    } => match &change {
                        None => Ok(LeafState::NoChange {
                            resource: resource.clone(),
                            state: probed_state.clone(),
                        }),
                        Some(change) => Ok(LeafState::Changed {
                            resource: resource.clone(),
                            state: probed_state.clone(),
                            change: change.clone(),
                            ops: None,
                        }),
                    },
                    other => Err(other.name()),
                })?;
                if is_change {
                    self.had_changes = true;
                }
            }
            ResourceLeftOffline { atom, left } => {
                let index = self.leaf_index("ResourceLeftOffline", &atom)?;
                let Some(Some(crate::ResourcesNode::Leaf {
                    state,
                    left_offline,
                    ..
                })) = self
                    .resources
                    .as_mut()
                    .map(|resources| &mut resources.nodes[index])
                else {
                    unreachable!("`index_of` gives the arena index of a leaf");
                };
                // It comes between the atom's probe and its change, and
                // leaves the state where it is.
                if !matches!(state, LeafState::Probed { .. }) {
                    return Err(AppViewError::InvalidLeafTransition {
                        event: "ResourceLeftOffline",
                        atom,
                        state: state.name(),
                    });
                }
                *left_offline = Some(left);
            }
            OperationsNode { atom, operations } => {
                let seq = self.ops_seq_counter;
                self.transition_leaf("OperationsNode", &atom, |prev| match prev {
                    LeafState::Changed {
                        resource,
                        state: probed_state,
                        change,
                        ops: None,
                    } => Ok(LeafState::Changed {
                        resource: resource.clone(),
                        state: probed_state.clone(),
                        change: change.clone(),
                        ops: Some((operations.clone(), seq)),
                    }),
                    other => Err(other.name()),
                })?;
                // Bump only after a successful transition so rejected events
                // don't leave gaps in the splice ordering.
                self.ops_seq_counter += 1;
            }

            OperationsApplyEpochAdded {
                epoch_index,
                resource_epoch,
                phase,
                operations,
            } => {
                if self.operations_epochs.len() != epoch_index {
                    return Err(AppViewError::NonMonotonicEpochIndex {
                        got: epoch_index,
                        expected: self.operations_epochs.len(),
                    });
                }
                self.operations_epochs
                    .push(operations.into_iter().map(OperationView::new).collect());
                self.operation_epoch_meta.push(OperationEpochMeta {
                    resource_epoch,
                    phase,
                });
                debug_assert_eq!(
                    self.operations_epochs.len(),
                    self.operation_epoch_meta.len(),
                    "operations_epochs and operation_epoch_meta must stay parallel",
                );
            }

            // A reader that answers the ask keeps it, and the view holds
            // none.
            EpochReady { .. } => {}

            // As an epoch's ask: a reader that answers keeps it.
            SudoAsks { .. } => {}

            OperationsLeftOffline {
                resource_epoch,
                operations,
            } => {
                self.operations_left_offline
                    .push((resource_epoch, operations));
            }
            UnknownsAppliedOffline {
                resource_epoch,
                summary,
            } => {
                self.unknowns_applied_offline
                    .push((resource_epoch, summary));
            }
            HandlersCarriedIn { .. }
            | HandlersOwed { .. }
            | HandlersSettled { .. }
            | HandlersDropped { .. } => fold_owed(&mut self.owed, &update),
            OperationApplyStart { index: (e, o) } => {
                let op = self.op_mut(e, o)?;
                op.is_complete = false;
                op.error = None;
            }
            OperationApplyStdout {
                index: (e, o),
                stdout: _,
            } => {
                // Bytes are not retained on the view: they flow straight
                // through to consumers (the TUI's vt100 parser, the plain
                // renderer's per-event digest). Touch the slot to validate
                // the (e, o) index.
                self.op_mut(e, o)?;
            }
            OperationApplyStderr {
                index: (e, o),
                stderr: _,
            } => {
                self.op_mut(e, o)?;
            }
            // What the stream left out of an output is a consumer's to
            // show where it shows the output, and the view keeps none of
            // either.
            OperationApplyOutputCut { index: (e, o), .. }
            | OperationApplyOutputLeftOut { index: (e, o), .. } => {
                self.op_mut(e, o)?;
            }
            OperationApplyComplete {
                index: (e, o),
                error,
            } => {
                let op = self.op_mut(e, o)?;
                op.is_complete = true;
                op.error = error;
            }

            ResourceApplyFailed { atom, error } => {
                self.transition_leaf("ResourceApplyFailed", &atom, |prev| match prev {
                    LeafState::Changed {
                        resource,
                        state,
                        change,
                        ops: Some(ops),
                    } => Ok(LeafState::Failed {
                        resource: resource.clone(),
                        state: state.clone(),
                        change: change.clone(),
                        ops: ops.clone(),
                        error: error.clone(),
                    }),
                    other => Err(other.name()),
                })?;
            }

            ChangeSet(change_set) => {
                let fired_by = change_set.handlers().iter().flat_map(|fired| &fired.atoms);
                let answered = change_set.answers().iter().map(|answer| &answer.atom);
                for atom in answered.chain(fired_by) {
                    self.leaf_index("ChangeSet", atom)?;
                    // A change set holds the part of the plan its run
                    // covers, and nothing of an atom the run left out.
                    if let Some(state @ LeafState::LeftOut { .. }) = self.state_of_atom(atom) {
                        return Err(AppViewError::InvalidLeafTransition {
                            event: "ChangeSet",
                            atom: atom.clone(),
                            state: state.name(),
                        });
                    }
                }
                // An unknown answer is how the probe of its atom ended,
                // or stands for the probe that was not made, behind one
                // that failed. A failed answer is how its probe ended.
                // Only behind a failed probe is an atom not probed.
                let holds_a_failed_probe = change_set.count_failed() > 0;
                for answer in change_set.answers() {
                    match &answer.answer {
                        Answer::NoChange {} | Answer::Change { .. } => {}
                        Answer::Unknown { .. } => {
                            self.transition_leaf("ChangeSet", &answer.atom, |prev| match prev {
                                LeafState::Probing { resource } => Ok(LeafState::Unknown {
                                    resource: resource.clone(),
                                }),
                                LeafState::Planned { resource } if holds_a_failed_probe => {
                                    Ok(LeafState::Unknown {
                                        resource: resource.clone(),
                                    })
                                }
                                other => Err(other.name()),
                            })?;
                        }
                        Answer::Failed { error } => {
                            self.transition_leaf("ChangeSet", &answer.atom, |prev| match prev {
                                LeafState::Probing { resource } => Ok(LeafState::ProbeFailed {
                                    resource: resource.clone(),
                                    error: error.clone(),
                                }),
                                other => Err(other.name()),
                            })?;
                        }
                    }
                }
                // Its removals are of things the plan stopped naming, so
                // none is looked up in the tree: the view keeps them in
                // the change set, beside the tree.
                self.change_set = Some(change_set);
            }

            SetNamesAnotherPlan(another) => self.set_names_another_plan = Some(another),

            // The lock is its starter's to write, and no part of the view.
            LockWritten(_) => {}

            // Its keys are of things the plan stopped naming, so none is
            // looked up in the tree.
            SetHoldsUnnamed(unnamed) => self.set_holds_unnamed = Some(unnamed),

            // As what the set holds unnamed: a removed key is in no tree.
            Removal(removal) => self.removals.push(removal),

            VersionList(list) => {
                let held = self.version_lists.get(&list.manager);
                let folded = VersionLists::fold(held, &list);
                self.version_lists.insert(list.manager, folded);
            }

            // The first word counts: the worker writes one.
            RunToldToStop { by } => {
                self.told_to_stop.get_or_insert(by);
            }

            RunEnded(ending) => {
                match &ending {
                    RunEnding::Succeeded { had_changes } => {
                        self.had_changes = self.had_changes || *had_changes;
                    }
                    RunEnding::Failed {
                        error:
                            RunError {
                                kind: RunErrorKind::Probe { atom },
                                message,
                            },
                    } => {
                        self.transition_leaf("RunEnded", atom, |prev| match prev {
                            LeafState::Probing { resource } => Ok(LeafState::ProbeFailed {
                                resource: resource.clone(),
                                error: message.clone(),
                            }),
                            other => Err(other.name()),
                        })?;
                    }
                    RunEnding::Failed { .. }
                    | RunEnding::Aborted { .. }
                    | RunEnding::NeedsApproval { .. } => {}
                }
                self.cut_unanswered_probes();
                self.ending = Some(ending);
            }
        }
        Ok(self)
    }

    /// The arena index of the leaf of the atom that `event` names by its
    /// key, `atom`.
    fn leaf_index(&self, event: &'static str, atom: &AtomKey) -> Result<usize, AppViewError> {
        let resources = self
            .resources
            .as_ref()
            .ok_or_else(|| AppViewError::NoResourcesTree {
                event,
                atom: atom.clone(),
            })?;
        resources
            .index_of(atom)
            .ok_or_else(|| AppViewError::NoSuchAtom {
                event,
                atom: atom.clone(),
            })
    }

    /// Apply a per-leaf transition to the atom that `event` names by its
    /// key, `atom`. The closure receives the current state and returns
    /// either the next state or the rejection's state name.
    fn transition_leaf<F>(
        &mut self,
        event: &'static str,
        atom: &AtomKey,
        f: F,
    ) -> Result<(), AppViewError>
    where
        F: FnOnce(&LeafState) -> Result<LeafState, &'static str>,
    {
        let index = self.leaf_index(event, atom)?;
        let slot = self
            .resources
            .as_mut()
            .and_then(|resources| resources.nodes.get_mut(index))
            .and_then(Option::as_mut);
        let Some(ResourcesNode::Leaf { state, .. }) = slot else {
            unreachable!("`index_of` gives the arena index of a leaf");
        };
        let next = f(state).map_err(|name| AppViewError::InvalidLeafTransition {
            event,
            atom: atom.clone(),
            state: name,
        })?;
        *state = next;
        Ok(())
    }

    /// Move every leaf that is not at one of `kept`, the arena indices of
    /// the atoms the run covers, from `Planned` to `LeftOut`. The run says
    /// what it covers before its first probe, so every leaf is `Planned`
    /// by then, and one that is not is refused. With no tree there is no
    /// leaf to mark: an event that names an atom before the tree is
    /// refused where its atoms are looked up.
    fn leave_out_all_but(&mut self, kept: &HashSet<usize>) -> Result<(), AppViewError> {
        let Some(resources) = self.resources.as_mut() else {
            return Ok(());
        };
        for (index, node) in resources.nodes.iter_mut().enumerate() {
            let Some(ResourcesNode::Leaf { key, state, .. }) = node else {
                continue;
            };
            let LeafState::Planned { resource } = state else {
                return Err(AppViewError::CoveredTooLate {
                    atom: key.clone(),
                    state: state.name(),
                });
            };
            if !kept.contains(&index) {
                *state = LeafState::LeftOut {
                    resource: resource.clone(),
                    to: None,
                };
            }
        }
        Ok(())
    }

    /// Move every leaf still in `Probing` to `ProbeCut`: the run has ended,
    /// so no answer to its probe will come.
    fn cut_unanswered_probes(&mut self) {
        let Some(resources) = self.resources.as_mut() else {
            return;
        };
        for node in resources.nodes.iter_mut().flatten() {
            if let ResourcesNode::Leaf { state, .. } = node
                && let LeafState::Probing { resource } = state
            {
                *state = LeafState::ProbeCut {
                    resource: resource.clone(),
                };
            }
        }
    }

    fn op_mut(&mut self, e: usize, o: usize) -> Result<&mut OperationView, AppViewError> {
        let epoch = self
            .operations_epochs
            .get_mut(e)
            .ok_or(AppViewError::OperationIndexOutOfBounds(e, o))?;
        epoch
            .get_mut(o)
            .ok_or(AppViewError::OperationIndexOutOfBounds(e, o))
    }

    pub fn resource_params(&self) -> Option<&ProjectedTree<ResourceParams>> {
        self.resource_params.as_ref()
    }

    pub fn operations_epochs(&self) -> Option<&Vec<Vec<OperationView>>> {
        if self.operations_epochs.is_empty() {
            None
        } else {
            Some(&self.operations_epochs)
        }
    }

    /// Plan-item metadata for a branch in the atoms tree: id, requires,
    /// required_by, and on_change handlers.
    ///
    /// Returns `None` if no `ResourcesNode` has been folded yet, the index is
    /// out of range, the slot has been tombstoned, or the slot is a leaf.
    pub fn plan_item_meta(&self, branch_arena_index: usize) -> Option<&PlanMeta> {
        match self.resources.as_ref()?.nodes.get(branch_arena_index)? {
            Some(ResourcesNode::Branch { meta, .. }) => Some(meta),
            _ => None,
        }
    }

    /// Total resource-epoch count, set by `PipelineInfo`. `None` until the
    /// event arrives.
    pub fn resource_epochs_total(&self) -> Option<usize> {
        self.resource_epochs_total
    }

    /// Resource epoch the atom at `arena_index` runs in. `None` if
    /// `PipelineInfo` hasn't arrived yet or the index isn't a leaf in the
    /// shipped atoms tree.
    pub fn epoch_of_atom(&self, arena_index: usize) -> Option<usize> {
        self.atom_epoch.get(&arena_index).copied()
    }

    /// The arena index of the leaf of the atom `key` names. `None` before
    /// the tree arrives, and for a key the tree holds no atom of.
    pub fn index_of_atom(&self, key: &AtomKey) -> Option<usize> {
        self.resources.as_ref()?.index_of(key)
    }

    /// What the atom `key` names wants that the run leaves, and `None`
    /// for an atom with nothing left.
    pub fn left_offline_of_atom(&self, key: &AtomKey) -> Option<&Left> {
        let resources = self.resources.as_ref()?;
        match resources.nodes.get(resources.index_of(key)?)?.as_ref()? {
            ResourcesNode::Leaf { left_offline, .. } => left_offline.as_ref(),
            ResourcesNode::Branch { .. } => None,
        }
    }

    /// The state of the atom `key` names, under the same rule.
    pub fn state_of_atom(&self, key: &AtomKey) -> Option<&LeafState> {
        let resources = self.resources.as_ref()?;
        match resources.nodes.get(resources.index_of(key)?)?.as_ref()? {
            ResourcesNode::Leaf { state, .. } => Some(state),
            ResourcesNode::Branch { .. } => None,
        }
    }

    /// Per-internal-op-epoch metadata (`resource_epoch` + `phase`) for the
    /// given `epoch_index` (the counter shipped on each
    /// `OperationsApplyEpochAdded`). `None` if no such epoch has been folded
    /// yet.
    pub fn operation_epoch_meta(&self, epoch_index: usize) -> Option<&OperationEpochMeta> {
        self.operation_epoch_meta.get(epoch_index)
    }

    /// Whether the run said that it is a parse, which reads the plan and
    /// probes no machine. So its `had_changes` of `false` is no finding
    /// that nothing would change.
    pub fn is_parse(&self) -> bool {
        self.started
            .as_ref()
            .is_some_and(|start| start.kind == RunKind::Parse)
    }

    /// Count of leaves whose computed diff was non-empty: `LeafState::Changed`
    /// and `LeafState::Failed` (the latter had a change that the apply
    /// attempted but couldn't complete). Branches contribute nothing (the
    /// rollup is recomputed at draw time); other states don't count. Drives
    /// the header strip's `~N changes` indicator.
    pub fn changed_count(&self) -> usize {
        let Some(tree) = self.resources.as_ref() else {
            return 0;
        };
        tree.leaves()
            .filter(|s| matches!(s, LeafState::Changed { .. } | LeafState::Failed { .. }))
            .count()
    }

    /// Classify the pipeline's coarse stage from the leaf set in a single
    /// walk. Used by follow-mode advancement and the feedback line.
    pub fn progress(&self) -> PipelineProgress {
        if self.ending.is_some() {
            return PipelineProgress::Done;
        }
        if !self.operations_epochs.is_empty() {
            return PipelineProgress::Applying;
        }
        let Some(tree) = self.resources.as_ref() else {
            return if self.resource_params.is_some() {
                PipelineProgress::AwaitingResources
            } else {
                PipelineProgress::AwaitingParams
            };
        };
        let mut has_ops = false;
        let mut has_resolved = false;
        let mut has_probing = false;
        for state in tree.leaves() {
            match state {
                LeafState::Changed { ops: Some(_), .. } | LeafState::Failed { .. } => {
                    has_ops = true
                }
                LeafState::NoChange { .. }
                | LeafState::Changed { ops: None, .. }
                | LeafState::Unknown { .. } => {
                    has_resolved = true;
                }
                LeafState::Probing { .. } | LeafState::Probed { .. } => has_probing = true,
                // `ProbeFailed` and `ProbeCut` are set by the final event
                // alone, which returned `Done` above.
                LeafState::Planned { .. }
                | LeafState::ProbeFailed { .. }
                | LeafState::ProbeCut { .. }
                | LeafState::LeftOut { .. } => {}
            }
        }
        if has_ops {
            PipelineProgress::SomeOpsExpanded
        } else if has_resolved {
            PipelineProgress::SomeResolved
        } else if has_probing {
            PipelineProgress::Probing
        } else {
            PipelineProgress::AwaitingStates
        }
    }

    /// Project the atoms tree so every leaf is the atom's [`Resource`].
    /// Always-Complete: the whole tree arrives at once.
    pub fn resources_view(&self) -> Option<ProjectedTree<Resource>> {
        let tree = self.resources.as_ref()?;
        Some(project(tree, |state| {
            Some(Lifecycle::Complete(state.resource().clone()))
        }))
    }

    /// Project per-leaf probe progress: `NotStarted` -> `Started` -> the
    /// probed state value. A probe that failed, was left unanswered or
    /// cannot be made yet gave no state, and is `NotStarted` again. A leaf
    /// the run leaves out is pruned: no probe of it is to come.
    pub fn resource_states_view(&self) -> Option<ProjectedTree<ResourceState>> {
        let tree = self.resources.as_ref()?;
        Some(project(tree, |state| match state {
            LeafState::LeftOut { .. } => None,
            LeafState::Planned { .. }
            | LeafState::ProbeFailed { .. }
            | LeafState::ProbeCut { .. }
            | LeafState::Unknown { .. } => Some(Lifecycle::NotStarted),
            LeafState::Probing { .. } => Some(Lifecycle::Started),
            LeafState::Probed { state, .. }
            | LeafState::NoChange { state, .. }
            | LeafState::Changed { state, .. }
            | LeafState::Failed { state, .. } => Some(Lifecycle::Complete(state.clone())),
        }))
    }

    /// Project per-leaf computed changes. `NoChange` leaves are pruned, and
    /// so are those the run leaves out; pre-resolution leaves render
    /// `NotStarted`.
    pub fn resource_changes_view(&self) -> Option<ProjectedTree<ResourceChange>> {
        let tree = self.resources.as_ref()?;
        Some(project(tree, |state| match state {
            LeafState::Planned { .. }
            | LeafState::Probing { .. }
            | LeafState::Probed { .. }
            | LeafState::ProbeFailed { .. }
            | LeafState::ProbeCut { .. }
            | LeafState::Unknown { .. } => Some(Lifecycle::NotStarted),
            LeafState::NoChange { .. } | LeafState::LeftOut { .. } => None,
            LeafState::Changed { change, .. } | LeafState::Failed { change, .. } => {
                Some(Lifecycle::Complete(change.clone()))
            }
        }))
    }

    /// Project per-leaf operations subtrees. `NoChange` leaves are pruned,
    /// and so are those the run leaves out;
    /// leaves with `Changed { ops: Some(_) }` have their op subtrees spliced
    /// in. Splicing happens in `ops_seq` (arrival) order so the appended
    /// arena region stays stable across renders even when ops events arrive
    /// out of arena-index order.
    pub fn operations_tree_view(&self) -> Option<ProjectedTree<Operation>> {
        let resources = self.resources.as_ref()?;

        // Pass 1: build the base arena. Splice-target slots get a placeholder
        // `NotStarted` leaf that pass 2 overwrites; `NoChange` and `LeftOut`
        // slots are pruned outright.
        let mut tree: ProjectedTree<Operation> = project(resources, |state| match state {
            LeafState::NoChange { .. } | LeafState::LeftOut { .. } => None,
            _ => Some(Lifecycle::NotStarted),
        });

        // Pass 2: collect splice targets, sort by arrival order so appended
        // arena indices stay stable across renders, then splice.
        let mut splice_targets: Vec<(usize, &PlanTree<Operation>, u64)> = resources
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| match slot {
                Some(ResourcesNode::Leaf {
                    state:
                        LeafState::Changed {
                            ops: Some((subtree, seq)),
                            ..
                        },
                    ..
                })
                | Some(ResourcesNode::Leaf {
                    state:
                        LeafState::Failed {
                            ops: (subtree, seq),
                            ..
                        },
                    ..
                }) => Some((idx, subtree, *seq)),
                _ => None,
            })
            .collect();
        splice_targets.sort_by_key(|(_, _, seq)| *seq);
        for (idx, subtree, _) in splice_targets {
            tree.splice_plan_subtree(idx, subtree.clone());
        }
        Some(tree)
    }
}

/// Walk `resources` once, building a parallel [`ProjectedTree`] arena.
/// Branches always pass through their meta and child indices; leaves are
/// mapped via `leaf_to_lifecycle` (returning `None` prunes the slot).
fn project<T, F>(resources: &ResourcesTree, leaf_to_lifecycle: F) -> ProjectedTree<T>
where
    F: Fn(&LeafState) -> Option<Lifecycle<T>>,
{
    let nodes = resources
        .nodes
        .iter()
        .map(|slot| match slot {
            None => None,
            Some(ResourcesNode::Branch { meta, children }) => Some(ProjectedNode::Branch {
                meta: meta.clone(),
                children: children.clone(),
            }),
            Some(ResourcesNode::Leaf { state, .. }) => {
                leaf_to_lifecycle(state).map(|lifecycle| ProjectedNode::Leaf { lifecycle })
            }
        })
        .collect();
    ProjectedTree { nodes }
}

/// Build a `ResourcesTree` from the producer's nested `PlanTree<Atom>`.
/// Branches carry their `PlanMeta` through; every leaf holds the atom's
/// key and its paths, and starts in `LeafState::Planned`, with the atom's
/// resource. A tree in which one key names two leaves is refused.
fn build_resources_tree(tree: PlanTree<Atom>) -> Result<ResourcesTree, AppViewError> {
    let mut nodes = Vec::new();
    append_resources_tree_nodes(&mut nodes, tree);
    let mut keys = HashSet::new();
    for node in &nodes {
        if let Some(ResourcesNode::Leaf { key, .. }) = node
            && !keys.insert(key)
        {
            return Err(AppViewError::KeyNamesTwoAtoms { atom: key.clone() });
        }
    }
    Ok(ResourcesTree { nodes })
}

fn append_resources_tree_nodes(
    nodes: &mut Vec<Option<ResourcesNode>>,
    tree: PlanTree<Atom>,
) -> usize {
    match tree {
        Tree::Leaf { meta: _, node } => {
            let index = nodes.len();
            nodes.push(Some(ResourcesNode::Leaf {
                key: node.key,
                paths: node.paths,
                state: LeafState::Planned {
                    resource: node.resource,
                },
                left_offline: None,
            }));
            index
        }
        Tree::Branch { meta, children } => {
            let index = nodes.len();
            nodes.push(Some(ResourcesNode::Branch {
                meta,
                children: Vec::new(),
            }));
            let child_indices: Vec<usize> = children
                .into_iter()
                .map(|c| append_resources_tree_nodes(nodes, c))
                .collect();
            if let Some(ResourcesNode::Branch { children, .. }) = nodes[index].as_mut() {
                *children = child_indices;
            }
            index
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use lusid_operation::Operation;
    use lusid_operation::operations::command::{CommandExecutor, CommandOperation};
    use lusid_operation::operations::file::FilePath;
    use lusid_plan::{PlanId, PlanMeta, PlanNodeId, PlanTree};
    use lusid_resource::{
        Resource, ResourceChange, ResourceParams, ResourceState, Scope,
        apt::{AptChange, AptParams, AptState},
        file::{FileResource, FileState},
    };
    use std::path::PathBuf;

    /// The key of the atom [`resource_leaf`] makes for `path`.
    fn key(path: &str) -> AtomKey {
        AtomKey::new("file", path)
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

    fn file_state() -> ResourceState {
        ResourceState::File(FileState::Absent)
    }

    fn apt_change() -> ResourceChange {
        ResourceChange::Apt(AptChange::Install {
            package: "nginx".into(),
        })
    }

    fn command_op(label: &str) -> Operation {
        Operation::Command(CommandOperation {
            command: label.to_string(),
            executor: CommandExecutor::Shell,
            sudo: false,
        })
    }

    fn op_leaf(label: &str) -> PlanTree<Operation> {
        PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: command_op(label),
        }
    }

    fn op_branch(label: &str) -> PlanTree<Operation> {
        PlanTree::Branch {
            meta: PlanMeta {
                id: Some(PlanNodeId::PlanItem {
                    path: label.parse().expect("the test's id is one"),
                    plan_id: PlanId::Path(PathBuf::from("test.lusid")),
                }),
                ..PlanMeta::default()
            },
            children: vec![
                op_leaf(&format!("{label}-1")),
                op_leaf(&format!("{label}-2")),
            ],
        }
    }

    /// Build an `AppView` whose atoms tree has two sibling resource leaves under
    /// one branch. Used as the common starting shape for transition tests.
    fn app_view_with_two_leaves() -> AppView {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/a"), resource_leaf("/b")],
        };
        AppView::default()
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode { tree })
            .unwrap()
    }

    fn leaf_state(view: &AppView, idx: usize) -> &LeafState {
        match view
            .resources
            .as_ref()
            .unwrap()
            .nodes
            .get(idx)
            .and_then(Option::as_ref)
        {
            Some(ResourcesNode::Leaf { state, .. }) => state,
            other => panic!("expected leaf at {idx}, got {other:?}"),
        }
    }

    fn leaf_lifecycle<T>(tree: &ProjectedTree<T>, idx: usize) -> &Lifecycle<T> {
        match tree.nodes[idx].as_ref().unwrap() {
            ProjectedNode::Leaf { lifecycle } => lifecycle,
            _ => panic!("expected leaf at {idx}"),
        }
    }

    #[test]
    fn full_lifecycle_advances_each_state() {
        let v = app_view_with_two_leaves();
        let v = v
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap();
        assert!(matches!(leaf_state(&v, 1), LeafState::Probing { .. }));

        let v = v
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap();
        assert!(matches!(leaf_state(&v, 1), LeafState::Probed { .. }));

        let v = v
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: Some(apt_change()),
            })
            .unwrap();
        assert!(matches!(
            leaf_state(&v, 1),
            LeafState::Changed { ops: None, .. }
        ));
        assert!(v.had_changes);

        let v = v
            .update(AppUpdate::OperationsNode {
                atom: key("/a"),
                operations: op_leaf("op-a"),
            })
            .unwrap();
        assert!(matches!(
            leaf_state(&v, 1),
            LeafState::Changed { ops: Some(_), .. }
        ));
    }

    #[test]
    fn no_change_path_terminates_at_no_change() {
        let v = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: None,
            })
            .unwrap();
        assert!(matches!(leaf_state(&v, 1), LeafState::NoChange { .. }));
        assert!(!v.had_changes);
    }

    /// What a run leaves of an atom comes between the atom's probe and
    /// its change: the leaf holds it, and goes on to its change as ever.
    #[test]
    fn what_a_run_leaves_of_an_atom_offline_is_folded_after_its_probe_and_refused_before_one() {
        let left = || AppUpdate::ResourceLeftOffline {
            atom: key("/a"),
            left: Left::Start,
        };
        let probing = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap();
        let err = probing.clone().update(left()).unwrap_err();
        assert!(
            matches!(
                err,
                AppViewError::InvalidLeafTransition {
                    event: "ResourceLeftOffline",
                    state: "Probing",
                    ..
                }
            ),
            "got {err:?}"
        );
        let probed = probing
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap();
        assert_eq!(probed.left_offline_of_atom(&key("/a")), None);

        for change in [None, Some(apt_change())] {
            let is_change = change.is_some();
            let v = probed
                .clone()
                .update(left())
                .unwrap()
                .update(AppUpdate::ResourceChangesNode {
                    atom: key("/a"),
                    change,
                })
                .unwrap();
            assert_eq!(v.left_offline_of_atom(&key("/a")), Some(&Left::Start));
            assert_eq!(v.left_offline_of_atom(&key("/b")), None);
            assert_eq!(
                matches!(leaf_state(&v, 1), LeafState::Changed { .. }),
                is_change
            );
            assert_eq!(
                matches!(leaf_state(&v, 1), LeafState::NoChange { .. }),
                !is_change
            );
        }

        let err = app_view_with_two_leaves()
            .update(AppUpdate::ResourceLeftOffline {
                atom: key("/nowhere"),
                left: Left::Start,
            })
            .unwrap_err();
        assert!(matches!(err, AppViewError::NoSuchAtom { .. }), "{err:?}");
    }

    #[test]
    fn the_operations_a_run_leaves_offline_are_folded_with_their_epoch() {
        let v = AppView::default()
            .update(AppUpdate::OperationsLeftOffline {
                resource_epoch: 1,
                operations: vec![command_op("reload")],
            })
            .unwrap();
        assert_eq!(v.operations_left_offline.len(), 1);
        let (epoch, operations) = &v.operations_left_offline[0];
        assert_eq!((*epoch, operations.len()), (1, 1));
        assert!(v.operations_epochs.is_empty(), "none of them is run");
    }

    fn items(paths: &[&str]) -> Vec<PlanPath> {
        paths
            .iter()
            .map(|path| path.parse().expect("a path"))
            .collect()
    }

    /// What a run leaves owed is each item it said is owed, less each it
    /// said is settled, in the order they came to be owed. The view holds
    /// it with no final event folded, as for the stream of a killed
    /// worker, and the final event changes nothing of it. The events name
    /// no atom, so they fold with no tree.
    #[test]
    fn the_view_keeps_what_a_run_leaves_owed_which_is_owed_less_settled() {
        let v = AppView::default()
            .update(AppUpdate::HandlersOwed {
                items: items(&["web/conf", "db"]),
            })
            .unwrap();
        assert_eq!(v.owed, items(&["web/conf", "db"]));
        let v = v
            .update(AppUpdate::HandlersOwed {
                items: items(&["cache"]),
            })
            .unwrap()
            .update(AppUpdate::HandlersSettled {
                items: items(&["db"]),
            })
            .unwrap();
        assert_eq!(v.owed, items(&["web/conf", "cache"]));
        assert!(v.ending.is_none(), "no final event is folded");

        let ended = v
            .clone()
            .update(AppUpdate::RunEnded(RunEnding::Aborted {
                resource_epoch: 0,
                at: AbortedAt::Operation { index: (1, 0) },
                by: AbortedBy::Cancel,
            }))
            .unwrap();
        assert_eq!(ended.owed, v.owed);

        let v = v
            .update(AppUpdate::HandlersSettled {
                items: items(&["web/conf", "cache"]),
            })
            .unwrap();
        assert!(v.owed.is_empty());
    }

    fn carried_in() -> AppUpdate {
        let run: RunName = "20261206-023643-123-apply".parse().expect("a run's name");
        AppUpdate::HandlersCarriedIn {
            items: vec![Carried {
                item: "web/conf".parse().expect("a path"),
                run: run.clone(),
            }],
            of_other_plans: vec![CarriedOn {
                plan: "plans/db.lusid".to_owned(),
                item: "db".parse().expect("a path"),
                run,
            }],
            not_read: None,
        }
    }

    /// What a run carried in of its own plan file is owed from that line
    /// on, with no word of the plan read, and is owed no longer once the
    /// run says it is settled or dropped. An item of another plan file is
    /// carried on in the event alone, and is none of the run's own.
    #[test]
    fn what_a_run_carried_in_is_owed_until_it_is_settled_or_dropped() {
        let v = AppView::default().update(carried_in()).unwrap();
        assert_eq!(v.owed, items(&["web/conf"]));

        // Named again as owed, by a run that did not fire it as carried
        // in: it is owed once.
        let v = v
            .update(AppUpdate::HandlersOwed {
                items: items(&["web/conf", "cache"]),
            })
            .unwrap();
        assert_eq!(v.owed, items(&["web/conf", "cache"]));

        let dropped = v
            .clone()
            .update(AppUpdate::HandlersDropped {
                items: vec![Dropped {
                    item: "web/conf".parse().expect("a path"),
                    why: DroppedWhy::ItemGone,
                }],
            })
            .unwrap();
        assert_eq!(dropped.owed, items(&["cache"]));

        let settled = v
            .update(AppUpdate::HandlersSettled {
                items: items(&["web/conf"]),
            })
            .unwrap();
        assert_eq!(settled.owed, items(&["cache"]));
    }

    #[test]
    fn the_events_of_what_is_owed_name_each_item_by_its_path_on_the_wire() {
        let cases = [
            (
                carried_in(),
                r#"{"HandlersCarriedIn":{"items":[{"item":"web/conf","run":"20261206-023643-123-apply"}],"of_other_plans":[{"plan":"plans/db.lusid","item":"db","run":"20261206-023643-123-apply"}],"not_read":null}}"#,
            ),
            (
                AppUpdate::HandlersDropped {
                    items: vec![Dropped {
                        item: "db".parse().expect("a path"),
                        why: DroppedWhy::NoOnChange,
                    }],
                },
                r#"{"HandlersDropped":{"items":[{"item":"db","why":"NoOnChange"}]}}"#,
            ),
            (
                AppUpdate::HandlersOwed {
                    items: items(&["web/conf", "db"]),
                },
                r#"{"HandlersOwed":{"items":["web/conf","db"]}}"#,
            ),
            (
                AppUpdate::HandlersSettled {
                    items: items(&["db"]),
                },
                r#"{"HandlersSettled":{"items":["db"]}}"#,
            ),
        ];
        for (event, line) in cases {
            assert_eq!(serde_json::to_string(&event).unwrap(), line);
            let read: AppUpdate = serde_json::from_str(line).unwrap();
            assert_eq!(serde_json::to_string(&read).unwrap(), line);
        }
    }

    /// The view keeps what a run applied with no approval, under its
    /// epoch.
    #[test]
    fn what_a_run_applied_with_no_approval_offline_is_folded_with_its_epoch() {
        let v = AppView::default()
            .update(AppUpdate::UnknownsAppliedOffline {
                resource_epoch: 3,
                summary: EpochSummary {
                    ask: EpochAsk::Unknown,
                    atoms_total: 2,
                    atoms_changed: 1,
                    handlers: vec![],
                    change_labels: vec![change_label("/a")],
                    truncated_count: 0,
                },
            })
            .unwrap();
        assert_eq!(v.unknowns_applied_offline.len(), 1);
        let (epoch, summary) = &v.unknowns_applied_offline[0];
        assert_eq!((*epoch, summary.atoms_changed), (3, 1));
        assert_eq!(summary.change_labels[0].atom, key("/a"));
    }

    /// Each event that how a run ended is folded from is told by its
    /// line, and no other is: [`fold_owed`]'s four, the word that a run was
    /// told to stop, and the final event.
    #[test]
    fn a_line_says_how_a_run_ended_where_its_event_is_one_the_ending_is_folded_from() {
        let line = |event: AppUpdate| {
            let line = Sequenced {
                seq: 7,
                at: "2026-12-06T02:36:43Z".parse().unwrap(),
                event,
            };
            serde_json::to_vec(&line).unwrap()
        };
        for event in [
            AppUpdate::HandlersOwed {
                items: items(&["web/conf"]),
            },
            AppUpdate::HandlersSettled {
                items: items(&["web/conf"]),
            },
            carried_in(),
            AppUpdate::HandlersDropped { items: Vec::new() },
            AppUpdate::RunToldToStop { by: ToldBy::Cancel },
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: true }),
        ] {
            assert!(says_how_a_run_ended(&line(event.clone())), "{event:?}");
        }
        for event in [
            AppUpdate::ResourcesStart {},
            AppUpdate::StreamVersion {
                version: STREAM_VERSION,
            },
            AppUpdate::OperationApplyStdout {
                index: (0, 0),
                stdout: b"RunEnded".to_vec(),
            },
            // A version list is as long as the machine's packages are
            // many, and a part is bounded: it is in a part only where
            // the part's window holds it, or as the record's last line.
            version_list(Taken::After, &[("curl:amd64", "8.14.1-2")]),
        ] {
            assert!(!says_how_a_run_ended(&line(event.clone())), "{event:?}");
        }
        assert!(!says_how_a_run_ended(b"{\"seq\":7"), "a torn line");
    }

    fn version_list(taken: Taken, packages: &[(&str, &str)]) -> AppUpdate {
        AppUpdate::VersionList(VersionList {
            manager: PackageManager::Apt,
            taken,
            packages: packages
                .iter()
                .map(|(package, version)| ((*package).to_owned(), (*version).to_owned()))
                .collect(),
        })
    }

    /// The view keeps a manager's list before until its list after is
    /// folded, and from then on the packages that moved and no list.
    #[test]
    fn the_view_holds_what_moved_between_a_manager_s_two_version_lists_and_no_whole_list() {
        let before = version_list(Taken::Before, &[("curl:amd64", "8.1"), ("same:all", "2")]);
        let after = version_list(Taken::After, &[("curl:amd64", "8.2"), ("same:all", "2")]);

        let view = AppView::default().update(before).unwrap();
        assert!(matches!(
            view.version_lists.get(&PackageManager::Apt),
            Some(VersionLists::Before(before)) if before.len() == 2
        ));

        let view = view.update(after).unwrap();
        assert_eq!(
            view.version_lists.get(&PackageManager::Apt),
            Some(&VersionLists::Both {
                packages_total: 2,
                moved: vec![VersionMoved::Changed {
                    package: "curl:amd64".to_owned(),
                    from: "8.1".to_owned(),
                    to: "8.2".to_owned(),
                }],
            })
        );
    }

    /// The event on the wire: one object under the event's name, with
    /// the packages in the order of their names whatever order they
    /// were given in. A reader of the version before knows no such
    /// event.
    #[test]
    fn a_version_list_event_is_one_object_under_its_name_and_the_version_rose() {
        const { assert!(STREAM_VERSION >= 76) };
        let written = version_list(
            Taken::Before,
            &[("curl:amd64", "8.14.1-2"), ("adduser:all", "3.152")],
        );

        let line = serde_json::to_string(&written).unwrap();

        assert_eq!(
            line,
            r#"{"VersionList":{"manager":"Apt","taken":"Before","packages":{"adduser:all":"3.152","curl:amd64":"8.14.1-2"}}}"#
        );
        let read: AppUpdate = serde_json::from_str(&line).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), line);
        let pacman = r#"{"VersionList":{"manager":"Pacman","taken":"After","packages":{"vi":"1:070224-6"}}}"#;
        assert!(matches!(
            serde_json::from_str::<AppUpdate>(pacman).unwrap(),
            AppUpdate::VersionList(VersionList {
                manager: PackageManager::Pacman,
                taken: Taken::After,
                ..
            })
        ));
    }

    #[test]
    fn changes_before_probe_is_rejected() {
        let err = app_view_with_two_leaves()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: None,
            })
            .unwrap_err();
        assert!(
            matches!(
                err,
                AppViewError::InvalidLeafTransition {
                    state: "Planned",
                    ..
                }
            ),
            "got {err:?}"
        );
    }

    #[test]
    fn ops_before_change_is_rejected() {
        let err = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap()
            .update(AppUpdate::OperationsNode {
                atom: key("/a"),
                operations: op_leaf("op"),
            })
            .unwrap_err();
        assert!(
            matches!(
                err,
                AppViewError::InvalidLeafTransition {
                    state: "Probed",
                    ..
                }
            ),
            "got {err:?}"
        );
    }

    #[test]
    fn ops_re_emitted_is_rejected() {
        let v = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: Some(apt_change()),
            })
            .unwrap()
            .update(AppUpdate::OperationsNode {
                atom: key("/a"),
                operations: op_leaf("op"),
            })
            .unwrap();
        let err = v
            .update(AppUpdate::OperationsNode {
                atom: key("/a"),
                operations: op_leaf("op2"),
            })
            .unwrap_err();
        assert!(matches!(
            err,
            AppViewError::InvalidLeafTransition {
                state: "Changed { ops: Some }",
                ..
            }
        ));
    }

    #[test]
    fn an_event_that_names_an_atom_the_tree_does_not_hold_is_rejected_by_its_key() {
        let err = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart {
                atom: key("/nowhere"),
            })
            .unwrap_err();
        assert!(
            matches!(&err, AppViewError::NoSuchAtom { atom, .. } if *atom == key("/nowhere")),
            "got {err:?}"
        );
        assert_eq!(
            err.to_string(),
            "event ResourceStatesNodeStart names the atom file:/nowhere, \
             but the resources tree holds no atom of that key"
        );
    }

    /// An event names an atom by its key, so a tree in which a key names
    /// two leaves is one no event could address.
    #[test]
    fn a_tree_in_which_one_key_names_two_atoms_is_rejected() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/a"), resource_leaf("/a")],
        };
        let err = AppView::default()
            .update(AppUpdate::ResourcesNode { tree })
            .unwrap_err();
        assert!(
            matches!(&err, AppViewError::KeyNamesTwoAtoms { atom } if *atom == key("/a")),
            "got {err:?}"
        );
    }

    /// The fold keeps both names of an atom, beside its state.
    #[test]
    fn the_fold_keeps_each_atom_s_key_and_its_paths() {
        let v = app_view_with_two_leaves();
        assert_eq!(v.index_of_atom(&key("/b")), Some(2));
        assert_eq!(v.index_of_atom(&key("/nowhere")), None);
        assert!(matches!(
            v.state_of_atom(&key("/b")),
            Some(LeafState::Planned { .. })
        ));
        assert!(v.state_of_atom(&key("/nowhere")).is_none());
        match v.resources.as_ref().unwrap().nodes[2].as_ref().unwrap() {
            ResourcesNode::Leaf {
                key: held, paths, ..
            } => {
                assert_eq!(*held, key("/b"));
                assert_eq!(*paths, ["item".parse().expect("the test's path is one")]);
            }
            other => panic!("expected a leaf, got {other:?}"),
        }
    }

    #[test]
    fn leaf_event_before_resources_tree_is_rejected() {
        let err = AppView::default()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap_err();
        assert!(matches!(err, AppViewError::NoResourcesTree { .. }));
    }

    #[test]
    fn no_change_leaf_is_pruned_in_changes_and_ops_projections() {
        let v = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: None,
            })
            .unwrap();
        let changes = v.resource_changes_view().unwrap();
        assert!(changes.nodes[1].is_none(), "no-change leaf pruned");
        let ops = v.operations_tree_view().unwrap();
        assert!(ops.nodes[1].is_none(), "no-change leaf pruned");
    }

    #[test]
    fn changes_while_probing_is_rejected() {
        let err = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: None,
            })
            .unwrap_err();
        assert!(
            matches!(
                err,
                AppViewError::InvalidLeafTransition {
                    state: "Probing",
                    ..
                }
            ),
            "got {err:?}"
        );
    }

    #[test]
    fn ops_after_no_change_is_rejected() {
        let err = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: None,
            })
            .unwrap()
            .update(AppUpdate::OperationsNode {
                atom: key("/a"),
                operations: op_leaf("op"),
            })
            .unwrap_err();
        assert!(
            matches!(
                err,
                AppViewError::InvalidLeafTransition {
                    state: "NoChange",
                    ..
                }
            ),
            "got {err:?}"
        );
    }

    /// One leaf walks the whole lifecycle while we check every projection
    /// produces the right cell at each step.
    #[test]
    fn projection_table_matches_design() {
        let v = app_view_with_two_leaves();
        // Planned: resources=Complete, states/changes/ops=NotStarted.
        assert!(matches!(
            leaf_lifecycle(&v.resources_view().unwrap(), 1),
            Lifecycle::Complete(_)
        ));
        assert!(matches!(
            leaf_lifecycle(&v.resource_states_view().unwrap(), 1),
            Lifecycle::NotStarted
        ));
        assert!(matches!(
            leaf_lifecycle(&v.resource_changes_view().unwrap(), 1),
            Lifecycle::NotStarted
        ));
        assert!(matches!(
            leaf_lifecycle(&v.operations_tree_view().unwrap(), 1),
            Lifecycle::NotStarted
        ));

        let v = v
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap();
        // Probing: states=Started, others same.
        assert!(matches!(
            leaf_lifecycle(&v.resource_states_view().unwrap(), 1),
            Lifecycle::Started
        ));

        let v = v
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap();
        // Probed: states=Complete, changes/ops still NotStarted.
        assert!(matches!(
            leaf_lifecycle(&v.resource_states_view().unwrap(), 1),
            Lifecycle::Complete(_)
        ));
        assert!(matches!(
            leaf_lifecycle(&v.resource_changes_view().unwrap(), 1),
            Lifecycle::NotStarted
        ));
        assert!(matches!(
            leaf_lifecycle(&v.operations_tree_view().unwrap(), 1),
            Lifecycle::NotStarted
        ));

        let v = v
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: Some(apt_change()),
            })
            .unwrap();
        // Changed { ops: None }: changes=Complete, ops still NotStarted.
        assert!(matches!(
            leaf_lifecycle(&v.resource_changes_view().unwrap(), 1),
            Lifecycle::Complete(_)
        ));
        assert!(matches!(
            leaf_lifecycle(&v.operations_tree_view().unwrap(), 1),
            Lifecycle::NotStarted
        ));

        let v = v
            .update(AppUpdate::OperationsNode {
                atom: key("/a"),
                operations: op_leaf("op"),
            })
            .unwrap();
        // Changed { ops: Some }: ops slot is the spliced subtree's root.
        // The op subtree is a Leaf, so the slot becomes a Leaf with the
        // Complete(op) variant per splice_plan_subtree.
        assert!(matches!(
            leaf_lifecycle(&v.operations_tree_view().unwrap(), 1),
            Lifecycle::Complete(_)
        ));
    }

    /// Two leaves transition to `Changed { ops: Some }` with branch ops
    /// payloads (so splicing appends children to the arena tail). The second
    /// arrival is for the lower-arena-index leaf; the first arrival's child
    /// indices must stay stable because splice happens in `ops_seq` (arrival)
    /// order, not arena-index order.
    #[test]
    fn ops_splice_indices_are_stable_across_arrivals() {
        let advance_to_changed = |v: AppView, path: &str| -> AppView {
            v.update(AppUpdate::ResourceStatesNodeStart { atom: key(path) })
                .unwrap()
                .update(AppUpdate::ResourceStatesNodeComplete {
                    atom: key(path),
                    state: file_state(),
                })
                .unwrap()
                .update(AppUpdate::ResourceChangesNode {
                    atom: key(path),
                    change: Some(apt_change()),
                })
                .unwrap()
        };

        // Leaf at arena index 2 gets ops first (so leaf 2's children are
        // appended to the tail).
        let v = app_view_with_two_leaves();
        let v = advance_to_changed(v, "/a");
        let v = advance_to_changed(v, "/b");
        let v = v
            .update(AppUpdate::OperationsNode {
                atom: key("/b"),
                operations: op_branch("b"),
            })
            .unwrap();
        let before = v.operations_tree_view().unwrap();
        let b_children_before: Vec<usize> = match before.nodes[2].as_ref().unwrap() {
            ProjectedNode::Branch { children, .. } => children.clone(),
            _ => panic!("leaf 2 should now be a spliced branch"),
        };

        // Then leaf 1's ops arrive. Splice in arrival order means leaf 1's
        // children land after leaf 2's, leaving leaf 2's child indices alone.
        let v = v
            .update(AppUpdate::OperationsNode {
                atom: key("/a"),
                operations: op_branch("a"),
            })
            .unwrap();
        let after = v.operations_tree_view().unwrap();

        let b_children_after: Vec<usize> = match after.nodes[2].as_ref().unwrap() {
            ProjectedNode::Branch { children, .. } => children.clone(),
            _ => panic!("leaf 2 should still be a spliced branch"),
        };
        assert_eq!(
            b_children_before, b_children_after,
            "leaf 2's child indices stay stable across the second splice",
        );
        let a_children_after: Vec<usize> = match after.nodes[1].as_ref().unwrap() {
            ProjectedNode::Branch { children, .. } => children.clone(),
            _ => panic!("leaf 1 should now be a spliced branch"),
        };
        assert!(
            a_children_after
                .iter()
                .all(|i| !b_children_after.contains(i)),
            "a's children {a_children_after:?} should not collide with b's {b_children_after:?}",
        );
    }

    #[test]
    fn progress_reports_each_stage() {
        let params = PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: ResourceParams::Apt(AptParams::Package {
                package: "p".into(),
            }),
        };
        let v = AppView::default();
        assert_eq!(v.progress(), PipelineProgress::AwaitingParams);

        let v = v
            .update(AppUpdate::ResourceParams {
                resource_params: params,
            })
            .unwrap();
        assert_eq!(v.progress(), PipelineProgress::AwaitingResources);

        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/a")],
        };
        let v = v
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode { tree })
            .unwrap();
        assert_eq!(v.progress(), PipelineProgress::AwaitingStates);

        let v = v
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap();
        assert_eq!(v.progress(), PipelineProgress::Probing);

        let v = v
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: ResourceState::Apt(AptState::NotInstalled { adds: Vec::new() }),
            })
            .unwrap();
        assert_eq!(v.progress(), PipelineProgress::Probing);

        let v = v
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: Some(apt_change()),
            })
            .unwrap();
        assert_eq!(v.progress(), PipelineProgress::SomeResolved);

        let v = v
            .update(AppUpdate::OperationsNode {
                atom: key("/a"),
                operations: op_leaf("op"),
            })
            .unwrap();
        assert_eq!(v.progress(), PipelineProgress::SomeOpsExpanded);

        let v = v
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("op")],
            })
            .unwrap();
        assert_eq!(v.progress(), PipelineProgress::Applying);

        let v = v
            .update(AppUpdate::RunEnded(RunEnding::Succeeded {
                had_changes: true,
            }))
            .unwrap();
        assert_eq!(v.progress(), PipelineProgress::Done);
    }

    #[test]
    fn a_view_fed_the_event_says_the_run_was_told_to_stop_and_keeps_what_told_it_first_however_the_run_ends()
     {
        let v = AppView::default();
        assert_eq!(v.told_to_stop, None, "nothing told the run to stop");

        let v = v
            .update(AppUpdate::RunToldToStop { by: ToldBy::Cancel })
            .unwrap();
        assert_eq!(v.told_to_stop, Some(ToldBy::Cancel));
        assert_eq!(v.ending, None, "the event ends nothing");

        // A run that was told too late ends as it would have, and the
        // view still says that it was told.
        let v = v
            .update(AppUpdate::RunToldToStop { by: ToldBy::Signal })
            .unwrap()
            .update(AppUpdate::RunEnded(RunEnding::Succeeded {
                had_changes: false,
            }))
            .unwrap();
        assert_eq!(v.told_to_stop, Some(ToldBy::Cancel));
    }

    #[test]
    fn the_event_that_a_run_was_told_to_stop_reads_back_from_its_line_on_the_wire() {
        let cases = [
            (ToldBy::Cancel, r#"{"RunToldToStop":{"by":"Cancel"}}"#),
            (ToldBy::Signal, r#"{"RunToldToStop":{"by":"Signal"}}"#),
        ];
        for (by, line) in cases {
            let written = serde_json::to_string(&AppUpdate::RunToldToStop { by }).unwrap();
            assert_eq!(written, line);
            match serde_json::from_str::<AppUpdate>(line).unwrap() {
                AppUpdate::RunToldToStop { by: read } => assert_eq!(read, by),
                other => panic!("expected RunToldToStop, got {other:?}"),
            }
        }
    }

    /// The fold keeps the plan file a run's set names where it is another
    /// than the run's own, from the event to the run's end, and holds
    /// none for a run that sent no such event. The event reads back from
    /// its line on the wire.
    #[test]
    fn a_view_fed_the_event_holds_the_plan_file_the_set_names_and_the_run_s_own() {
        let another = AnotherPlan {
            set: "wormfarm".to_owned(),
            named: "plans/web.lusid".to_owned(),
            plan: "plans/db.lusid".to_owned(),
        };
        let line = r#"{"SetNamesAnotherPlan":{"set":"wormfarm","named":"plans/web.lusid","plan":"plans/db.lusid"}}"#;
        let event = AppUpdate::SetNamesAnotherPlan(another.clone());
        assert_eq!(serde_json::to_string(&event).unwrap(), line);
        let read: AppUpdate = serde_json::from_str(line).unwrap();

        let v = AppView::default();
        assert_eq!(v.set_names_another_plan, None, "no event, no such plan");
        let v = v.update(read).unwrap();
        assert_eq!(v.set_names_another_plan, Some(another.clone()));
        let v = v
            .update(AppUpdate::RunEnded(RunEnding::Succeeded {
                had_changes: false,
            }))
            .unwrap();
        assert_eq!(v.set_names_another_plan, Some(another.clone()));
        assert_eq!(
            another.words(),
            "the set wormfarm was last written by the plan file plans/web.lusid, and this \
             run's plan file is plans/db.lusid: two descriptions were given one set's name, \
             or the plan file moved"
        );
    }

    /// The fold keeps what a run's set holds that the plan stopped
    /// naming, a forgotten key and a waiting one, beside the tree: no key
    /// of it is in the tree, and the fold refuses none. The event reads
    /// back from its line on the wire, and the stream's version rose with
    /// it.
    #[test]
    fn a_view_fed_the_event_holds_a_forgotten_key_and_a_waiting_one_that_are_in_no_tree() {
        const { assert!(STREAM_VERSION >= 46) };
        let unnamed = Unnamed {
            no_set: false,
            forgotten: vec![UnnamedKey {
                key: key("/etc/motd"),
                paths: vec!["web/motd".parse().unwrap(), "base/motd".parse().unwrap()],
            }],
            waiting: vec![UnnamedKey {
                key: AtomKey::new("apt", "curl"),
                paths: vec!["web/tools".parse().unwrap()],
            }],
            left: Vec::new(),
            named_to_forget: Vec::new(),
            held_by_others: Vec::new(),
            removing: Vec::new(),
        };
        let line = r#"{"SetHoldsUnnamed":{"no_set":false,"forgotten":[{"key":"file:/etc/motd","paths":["web/motd","base/motd"]}],"waiting":[{"key":"apt:curl","paths":["web/tools"]}],"left":[],"named_to_forget":[],"held_by_others":[],"removing":[]}}"#;
        let event = AppUpdate::SetHoldsUnnamed(unnamed.clone());
        assert_eq!(serde_json::to_string(&event).unwrap(), line);
        let read: AppUpdate = serde_json::from_str(line).unwrap();

        let v = AppView::default();
        assert_eq!(v.set_holds_unnamed, None, "no event, nothing unnamed");
        let v = v.update(read).unwrap();
        assert_eq!(v.set_holds_unnamed, Some(unnamed.clone()));
        assert_eq!(
            unnamed.words(),
            [
                "the description stopped naming 1 thing(s) lusid found or changed, which an \
                 apply forgets and leaves on the machine as lusid last left them: \
                 file:/etc/motd (web/motd, base/motd)",
                "the description stopped naming 1 thing(s) lusid made, which stay on the \
                 machine and in the set, and wait on an undo their type has not built, or one a machine that is not booted cannot make: apt:curl (web/tools)",
            ]
        );

        let no_set = Unnamed {
            no_set: true,
            ..Unnamed::default()
        };
        assert_eq!(
            no_set.words(),
            [
                "the machine holds no set of this run's name, so nothing the description \
              stopped naming is known: nothing is forgotten, and nothing waits on an undo"
            ]
        );
        assert_eq!(Unnamed::default().words(), Vec::<String>::new());
    }

    /// The fold keeps a thing that is left, a thing lusid made of a type
    /// lusid never removes, beside the tree and apart from what is
    /// forgotten and what waits. The event reads back from its line on
    /// the wire, its words say that the thing stays and that lusid
    /// tracks it no longer, and the stream's version rose with the list.
    #[test]
    fn a_view_fed_the_event_holds_a_thing_that_is_left_apart_from_the_forgotten_and_the_waiting_and_the_stream_s_version_rose()
     {
        const { assert!(STREAM_VERSION >= 50) };
        let of = |key: AtomKey, path: &str| UnnamedKey {
            key,
            paths: vec![path.parse().unwrap()],
        };
        let unnamed = Unnamed {
            forgotten: vec![of(key("/etc/motd"), "web/motd")],
            waiting: vec![of(AtomKey::new("apt", "curl"), "web/tools")],
            left: vec![
                of(AtomKey::new("user", "deploy"), "web/deploy"),
                of(AtomKey::new("git", "/srv/site"), "web/site"),
            ],
            ..Unnamed::default()
        };
        let line = r#"{"SetHoldsUnnamed":{"no_set":false,"forgotten":[{"key":"file:/etc/motd","paths":["web/motd"]}],"waiting":[{"key":"apt:curl","paths":["web/tools"]}],"left":[{"key":"user:deploy","paths":["web/deploy"]},{"key":"git:/srv/site","paths":["web/site"]}],"named_to_forget":[],"held_by_others":[],"removing":[]}}"#;
        let event = AppUpdate::SetHoldsUnnamed(unnamed.clone());
        assert_eq!(serde_json::to_string(&event).unwrap(), line);
        let read: AppUpdate = serde_json::from_str(line).unwrap();

        let v = AppView::default().update(read).unwrap();
        let kept = v.set_holds_unnamed.expect("the view keeps the event");
        assert_eq!(kept.left, unnamed.left);
        assert_eq!(kept, unnamed);
        assert_eq!(
            unnamed.words()[2],
            "the description stopped naming 2 thing(s) lusid made and leaves, \
             which stay on the machine as they are, and which an apply drops from the \
             set, so lusid tracks them no longer: user:deploy (web/deploy), git:/srv/site \
             (web/site)",
        );
        assert_eq!(unnamed.words().len(), 3);

        // A line of the version before, which held no such list, does
        // not read: the version is what tells the two apart.
        let before = r#"{"SetHoldsUnnamed":{"no_set":false,"forgotten":[],"waiting":[],"held_by_others":[],"removing":[]}}"#;
        assert!(serde_json::from_str::<AppUpdate>(before).is_err());
    }

    /// The fold keeps a key the plan names to forget beside the tree and
    /// apart from every other list. The event reads back from its line
    /// on the wire, its words say that the thing stays and that lusid
    /// tracks it no longer, and the stream's version rose with the list.
    #[test]
    fn a_view_fed_the_event_holds_a_key_the_plan_names_to_forget_apart_from_every_other_list_and_the_stream_s_version_rose()
     {
        const { assert!(STREAM_VERSION >= 51) };
        let of = |key: AtomKey, path: &str| UnnamedKey {
            key,
            paths: vec![path.parse().unwrap()],
        };
        let unnamed = Unnamed {
            forgotten: vec![of(key("/etc/motd"), "web/motd")],
            left: vec![of(AtomKey::new("user", "deploy"), "web/deploy")],
            named_to_forget: vec![
                of(key("/etc/issue"), "web/issue"),
                of(AtomKey::new("apt", "curl"), "web/tools"),
            ],
            ..Unnamed::default()
        };
        let line = r#"{"SetHoldsUnnamed":{"no_set":false,"forgotten":[{"key":"file:/etc/motd","paths":["web/motd"]}],"waiting":[],"left":[{"key":"user:deploy","paths":["web/deploy"]}],"named_to_forget":[{"key":"file:/etc/issue","paths":["web/issue"]},{"key":"apt:curl","paths":["web/tools"]}],"held_by_others":[],"removing":[]}}"#;
        let event = AppUpdate::SetHoldsUnnamed(unnamed.clone());
        assert_eq!(serde_json::to_string(&event).unwrap(), line);
        let read: AppUpdate = serde_json::from_str(line).unwrap();

        let v = AppView::default().update(read).unwrap();
        let kept = v.set_holds_unnamed.expect("the view keeps the event");
        assert_eq!(kept.named_to_forget, unnamed.named_to_forget);
        assert_eq!(kept, unnamed);
        assert_eq!(
            unnamed.words()[2],
            "the plan names 2 thing(s) to forget that its set holds, which stay on the machine \
             as they are, and which an apply drops from the set, so lusid tracks them no \
             longer: file:/etc/issue (web/issue), apt:curl (web/tools)",
        );
        assert_eq!(unnamed.words().len(), 3);

        // A line of the version before, which held no such list, does
        // not read: the version is what tells the two apart.
        let before = r#"{"SetHoldsUnnamed":{"no_set":false,"forgotten":[],"waiting":[],"left":[],"held_by_others":[],"removing":[]}}"#;
        assert!(serde_json::from_str::<AppUpdate>(before).is_err());
    }

    /// The fold keeps what an apply removes, and what came of each
    /// removal, beside the tree: a removed key is in no tree, and the
    /// fold refuses none. Each event reads back from its line on the
    /// wire, the removals' ask and their operations' phase among them,
    /// and the stream's version rose with them.
    #[test]
    fn a_view_fed_a_removal_holds_what_an_apply_removes_and_what_came_of_each_beside_the_tree_and_the_stream_s_version_rose()
     {
        const { assert!(STREAM_VERSION >= 54) };
        let motd = UnnamedKey {
            key: key("/etc/motd"),
            paths: vec!["web/motd".parse().unwrap()],
        };
        let unnamed = Unnamed {
            removing: vec![motd.clone()],
            ..Unnamed::default()
        };
        let line = r#"{"SetHoldsUnnamed":{"no_set":false,"forgotten":[],"waiting":[],"left":[],"named_to_forget":[],"held_by_others":[],"removing":[{"key":"file:/etc/motd","paths":["web/motd"]}]}}"#;
        assert_eq!(
            serde_json::to_string(&AppUpdate::SetHoldsUnnamed(unnamed.clone())).unwrap(),
            line
        );
        assert_eq!(
            unnamed.words(),
            [
                "the description stopped naming 1 thing(s) lusid made, which an apply removes \
              once that is approved, in this order: file:/etc/motd (web/motd)"
            ]
        );
        // Short of room, its line names the first and still counts them all.
        let two = Unnamed {
            removing: vec![
                motd.clone(),
                UnnamedKey {
                    key: key("/etc/issue"),
                    ..motd.clone()
                },
            ],
            ..Unnamed::default()
        };
        assert_eq!(
            two.words_naming(1),
            [
                "the description stopped naming 2 thing(s) lusid made, which an apply removes \
              once that is approved, in this order: file:/etc/motd (web/motd)"
            ]
        );

        let came = |came: RemovalCame| Removal {
            key: motd.key.clone(),
            paths: motd.paths.clone(),
            came,
        };
        let removed = came(RemovalCame::Removed {});
        let nothing = came(RemovalCame::NothingThere {});
        let theirs = came(RemovalCame::HeldByOthers {
            sets: vec!["infra".to_owned()],
        });
        let removed_line =
            r#"{"Removal":{"key":"file:/etc/motd","paths":["web/motd"],"came":{"Removed":{}}}}"#;
        assert_eq!(
            serde_json::to_string(&AppUpdate::Removal(removed.clone())).unwrap(),
            removed_line
        );
        let left = came(RemovalCame::Left {
            why: WhyLeft::NotAsWritten,
            dropped: true,
        });
        let would_leave = came(RemovalCame::Left {
            why: WhyLeft::NothingRecorded,
            dropped: false,
        });
        // A directory that is left says why in its own two words, and a
        // flatpak remote a package ships in its own, which a reader of the
        // version before each does not know.
        const { assert!(STREAM_VERSION >= 60) };
        for (why, word, says) in [
            (
                WhyLeft::NotEmpty,
                "NotEmpty",
                "it is a directory that holds something",
            ),
            (
                WhyLeft::NotADirectory,
                "NotADirectory",
                "what is at its path is no directory",
            ),
            (WhyLeft::Shipped, "Shipped", "a package ships it"),
        ] {
            let left = came(RemovalCame::Left { why, dropped: true });
            let line = serde_json::to_string(&AppUpdate::Removal(left.clone())).unwrap();
            assert!(line.ends_with(&format!(
                r#"{{"Left":{{"why":"{word}","dropped":true}}}}}}}}"#
            )));
            let words = left.words();
            assert!(
                words.starts_with("left file:/etc/motd (web/motd)"),
                "{words}"
            );
            assert!(words.contains(says), "{words}");
            assert!(words.contains("dropped from this run's set"), "{words}");
        }
        // An apt repository that is left names the one of its two files
        // that is not as lusid wrote it, its key file by a word of its
        // own, which a reader of the version before does not know.
        const { assert!(STREAM_VERSION >= 71) };
        let repo = |why| Removal {
            key: "apt-repo:docker".parse().unwrap(),
            paths: motd.paths.clone(),
            came: RemovalCame::Left { why, dropped: true },
        };
        let key_file = repo(WhyLeft::KeyFileNotAsWritten);
        assert!(
            serde_json::to_string(&AppUpdate::Removal(key_file.clone()))
                .unwrap()
                .ends_with(r#"{"Left":{"why":"KeyFileNotAsWritten","dropped":true}}}}"#)
        );
        let words = key_file.words();
        assert!(
            words.contains(
                "since its key file, /etc/apt/keyrings/docker.asc, is not as lusid last wrote it"
            ),
            "{words}"
        );
        assert!(words.contains("Both of its files stay"), "{words}");
        let words = repo(WhyLeft::NothingRecorded).words();
        assert!(words.contains("of one of its two files"), "{words}");
        assert!(!words.contains("secret"), "{words}");
        let words = repo(WhyLeft::NotAsWritten).words();
        assert!(
            words.contains(
                "since its sources file, /etc/apt/sources.list.d/docker.sources, is not as lusid \
                 last wrote it"
            ),
            "{words}"
        );
        let left_line = r#"{"Removal":{"key":"file:/etc/motd","paths":["web/motd"],"came":{"Left":{"why":"NotAsWritten","dropped":true}}}}"#;
        assert_eq!(
            serde_json::to_string(&AppUpdate::Removal(left.clone())).unwrap(),
            left_line
        );
        // A thing kept while something comes from it says that its set
        // keeps it, which a reader of the version before does not know.
        const { assert!(STREAM_VERSION >= 60) };
        let in_use = came(RemovalCame::InUse {});
        assert!(
            serde_json::to_string(&AppUpdate::Removal(in_use.clone()))
                .unwrap()
                .ends_with(r#""came":{"InUse":{}}}}"#)
        );
        let words = in_use.words();
        assert!(
            words.starts_with("kept file:/etc/motd (web/motd)"),
            "{words}"
        );
        assert!(words.contains("it stays in this run's set"), "{words}");
        let theirs_line = r#"{"Removal":{"key":"file:/etc/motd","paths":["web/motd"],"came":{"HeldByOthers":{"sets":["infra"]}}}}"#;
        assert_eq!(
            serde_json::to_string(&AppUpdate::Removal(theirs.clone())).unwrap(),
            theirs_line
        );

        // No tree was folded, and no key is looked up in one.
        let v = AppView::default()
            .update(serde_json::from_str(line).unwrap())
            .unwrap()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Removal,
                operations: Vec::new(),
            })
            .unwrap()
            .update(serde_json::from_str(removed_line).unwrap())
            .unwrap()
            .update(AppUpdate::Removal(nothing.clone()))
            .unwrap()
            .update(serde_json::from_str(theirs_line).unwrap())
            .unwrap()
            .update(serde_json::from_str(left_line).unwrap())
            .unwrap();
        assert_eq!(v.set_holds_unnamed, Some(unnamed));
        assert_eq!(
            v.removals,
            [
                removed.clone(),
                nothing.clone(),
                theirs.clone(),
                left.clone()
            ]
        );
        assert_eq!(
            [left.words(), would_leave.words()],
            [
                "left file:/etc/motd (web/motd), which lusid made and the description stopped \
                 naming, as it is, since it is not as lusid last wrote it: dropped from this run's \
                 set, and not removed",
                "would leave file:/etc/motd (web/motd), which lusid made and the description \
                 stopped naming, as it is, since the set holds nothing of what lusid wrote there, \
                 so nothing says that it is as lusid wrote it. It may hold a secret: an older \
                 lusid recorded it, or what lusid wrote of a secret there is beside the set no \
                 longer: an apply drops it \
                 from this run's set, and does not remove it. It stays on the machine, whatever \
                 it holds: to take it off, delete it by hand, or name its path in a \
                 `@resource/file` item with `state: \"absent\"` for one run",
            ]
        );
        assert_eq!(v.operation_epoch_meta[0].phase, Phase::Removal);
        assert_eq!(
            [removed.words(), nothing.words(), theirs.words()],
            [
                "removed file:/etc/motd (web/motd), which lusid made and the description \
                 stopped naming",
                "nothing was there to remove at file:/etc/motd (web/motd), which the set \
                 recorded as made by lusid: the set holds it no longer",
                "left file:/etc/motd (web/motd), which the set infra came to hold before this \
                 run took the sets' lock: dropped from this run's set, and not removed",
            ]
        );
        assert_eq!(
            serde_json::to_string(&(EpochAsk::Removals, Phase::Removal)).unwrap(),
            r#"["Removals","Removal"]"#
        );
        assert_eq!(
            EpochAsk::Removals.unanswered(&[]),
            "nobody was there to answer the ask about what the run would remove: nothing was \
             removed"
        );
    }

    /// The fold keeps a key another set of the machine holds beside the
    /// tree, with that set's name, as the event's line on the wire gives
    /// it, and the words a reader shows name each set. The stream's
    /// version rose with the list.
    #[test]
    fn a_view_fed_the_event_holds_a_key_another_set_holds_with_that_set_s_name() {
        const { assert!(STREAM_VERSION >= 47) };
        let held = |path: &str, sets: &[&str]| HeldByOthers {
            key: key(path),
            paths: vec!["web/motd".parse().unwrap()],
            sets: sets.iter().map(|set| (*set).to_owned()).collect(),
        };
        let unnamed = Unnamed {
            held_by_others: vec![
                held("/etc/motd", &["wormfarm-nas"]),
                held("/etc/issue", &["infra", "wormfarm-nas"]),
            ],
            ..Unnamed::default()
        };
        let line = r#"{"SetHoldsUnnamed":{"no_set":false,"forgotten":[],"waiting":[],"left":[],"named_to_forget":[],"held_by_others":[{"key":"file:/etc/motd","paths":["web/motd"],"sets":["wormfarm-nas"]},{"key":"file:/etc/issue","paths":["web/motd"],"sets":["infra","wormfarm-nas"]}],"removing":[]}}"#;
        let event = AppUpdate::SetHoldsUnnamed(unnamed.clone());
        assert_eq!(serde_json::to_string(&event).unwrap(), line);
        let read: AppUpdate = serde_json::from_str(line).unwrap();

        let v = AppView::default().update(read).unwrap();
        assert_eq!(v.set_holds_unnamed, Some(unnamed.clone()));
        assert_eq!(
            unnamed.words(),
            [
                "the description stopped naming 2 thing(s) another set of the machine still \
                 holds, which an apply drops from this run's set and never removes: \
                 file:/etc/motd (web/motd), held by the set wormfarm-nas; \
                 file:/etc/issue (web/motd), held by the sets infra, wormfarm-nas"
            ]
        );
    }

    #[test]
    fn a_succeeded_ending_is_folded_with_its_had_changes() {
        let ending = RunEnding::Succeeded { had_changes: true };
        let v = AppView::default();
        assert_eq!(v.ending, None, "no ending before the final event");

        let v = v.update(AppUpdate::RunEnded(ending.clone())).unwrap();
        assert_eq!(v.ending, Some(ending));
        // No per-leaf event set it: the producer's bit does.
        assert!(v.had_changes);
    }

    #[test]
    fn an_aborted_ending_is_folded_with_its_epoch() {
        let ending = RunEnding::Aborted {
            resource_epoch: 1,
            at: AbortedAt::Ask,
            by: AbortedBy::No,
        };
        let v = AppView::default()
            .update(AppUpdate::RunEnded(ending.clone()))
            .unwrap();
        assert_eq!(v.ending, Some(ending));
        assert!(!v.had_changes);
        assert_eq!(v.progress(), PipelineProgress::Done);
    }

    /// A run that needs approval is folded as an ending of its own, with
    /// its epoch and what needs the approval, and changes nothing else of
    /// the view.
    #[test]
    fn a_needs_approval_ending_is_folded_with_its_epoch_and_what_needs_approval() {
        let ending = RunEnding::NeedsApproval {
            resource_epoch: 1,
            ask: EpochAsk::Unknown,
            differences: vec![Unapproved {
                atom: AtomKey::new("command", "check"),
                difference: Difference::WasUnknown {},
            }],
        };
        let v = AppView::default()
            .update(AppUpdate::RunEnded(ending.clone()))
            .unwrap();
        assert_eq!(v.ending, Some(ending));
        assert!(!v.had_changes);
        assert_eq!(v.progress(), PipelineProgress::Done);
    }

    /// A failed ending keeps its error whole. Here the plan failed before
    /// any tree was sent, so the view holds the error and nothing else.
    #[test]
    fn a_failed_ending_keeps_its_error() {
        let error = RunError {
            kind: RunErrorKind::Plan {
                file: "plan.lusid".into(),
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
            message: "Failed to load plan source".into(),
        };
        let v = AppView::default()
            .update(AppUpdate::RunEnded(RunEnding::Failed {
                error: error.clone(),
            }))
            .unwrap();
        assert_eq!(v.ending, Some(RunEnding::Failed { error }));
        assert!(v.resources.is_none());
        assert_eq!(v.progress(), PipelineProgress::Done);
    }

    /// The error of a failed operation names its atoms, and the fold keeps
    /// them beside the failed leaf.
    #[test]
    fn a_failed_operation_ending_keeps_its_atoms() {
        let error = RunError {
            kind: RunErrorKind::Operation {
                atoms: vec![key("/a")],
            },
            message: "command operation failed".into(),
        };
        let v = advance_to_changed_with_ops(app_view_with_two_leaves(), "/a")
            .update(AppUpdate::ResourceApplyFailed {
                atom: key("/a"),
                error: error.message.clone(),
            })
            .unwrap()
            .update(AppUpdate::RunEnded(RunEnding::Failed {
                error: error.clone(),
            }))
            .unwrap();
        assert!(matches!(leaf_state(&v, 1), LeafState::Failed { .. }));
        assert_eq!(v.ending, Some(RunEnding::Failed { error }));
    }

    /// Two atoms of one epoch, each sent `ResourceStatesNodeStart` and
    /// neither answered: what the worker has written when a probe ends the
    /// run.
    fn app_view_with_two_leaves_probing() -> AppView {
        app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/b") })
            .unwrap()
    }

    /// The final event of a run that ended on the probe of `atom`.
    fn failed_probe_ending(atom: &str) -> AppUpdate {
        AppUpdate::RunEnded(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Probe { atom: key(atom) },
                message: "no such program".into(),
            },
        })
    }

    fn probing_leaves(view: &AppView) -> usize {
        let tree = view.resources.as_ref().unwrap();
        tree.leaves()
            .filter(|state| matches!(state, LeafState::Probing { .. }))
            .count()
    }

    #[test]
    fn a_failed_probe_ends_its_atom_as_failed_and_leaves_no_atom_probing() {
        let v = app_view_with_two_leaves_probing();
        assert_eq!(probing_leaves(&v), 2);

        let v = v.update(failed_probe_ending("/a")).unwrap();

        match leaf_state(&v, 1) {
            LeafState::ProbeFailed { error, .. } => assert_eq!(error, "no such program"),
            other => panic!("expected ProbeFailed, got {other:?}"),
        }
        assert_eq!(probing_leaves(&v), 0);
        assert_eq!(v.changed_count(), 0, "a failed probe computed no change");
    }

    #[test]
    fn a_probe_the_ending_cut_short_is_not_marked_failed() {
        // The other atom's probe failed.
        let v = app_view_with_two_leaves_probing()
            .update(failed_probe_ending("/a"))
            .unwrap();
        assert!(matches!(leaf_state(&v, 2), LeafState::ProbeCut { .. }));

        // The run ended on an error that is no atom's.
        let v = app_view_with_two_leaves_probing()
            .update(AppUpdate::RunEnded(RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::Environment,
                    message: "failed to write to stdout".into(),
                },
            }))
            .unwrap();
        for index in [1, 2] {
            assert!(matches!(leaf_state(&v, index), LeafState::ProbeCut { .. }));
        }
    }

    /// The worker names the atom whose probe it started and saw fail, so an
    /// ending that names any other atom is a stream out of step.
    #[test]
    fn a_failed_probe_ending_is_rejected_unless_its_atom_was_probing() {
        let err = app_view_with_two_leaves()
            .update(failed_probe_ending("/a"))
            .unwrap_err();
        assert!(
            matches!(
                &err,
                AppViewError::InvalidLeafTransition {
                    event: "RunEnded",
                    atom,
                    state: "Planned",
                } if *atom == key("/a")
            ),
            "got {err:?}"
        );
    }

    /// Neither a failed probe nor one left unanswered gave a state, so each
    /// projection past the resources shows nothing for it.
    #[test]
    fn a_probe_that_gave_no_state_projects_as_not_started() {
        let v = app_view_with_two_leaves_probing()
            .update(failed_probe_ending("/a"))
            .unwrap();
        for index in [1, 2] {
            assert!(matches!(
                leaf_lifecycle(&v.resources_view().unwrap(), index),
                Lifecycle::Complete(_)
            ));
            assert!(matches!(
                leaf_lifecycle(&v.resource_states_view().unwrap(), index),
                Lifecycle::NotStarted
            ));
            assert!(matches!(
                leaf_lifecycle(&v.resource_changes_view().unwrap(), index),
                Lifecycle::NotStarted
            ));
            assert!(matches!(
                leaf_lifecycle(&v.operations_tree_view().unwrap(), index),
                Lifecycle::NotStarted
            ));
        }
    }

    /// A reader of the stream takes each line as a JSON object, so an
    /// event with no fields must not be the bare string a unit variant is.
    #[test]
    fn an_event_with_no_fields_is_an_object_on_the_wire() {
        let cases = [
            (AppUpdate::ResourcesStart {}, r#"{"ResourcesStart":{}}"#),
            (
                AppUpdate::ResourcesComplete {},
                r#"{"ResourcesComplete":{}}"#,
            ),
        ];
        for (update, line) in cases {
            assert_eq!(serde_json::to_string(&update).unwrap(), line);
            let read = serde_json::from_str::<AppUpdate>(line).unwrap();
            assert_eq!(
                std::mem::discriminant(&read),
                std::mem::discriminant(&update)
            );
        }
    }

    /// A line of the stream is the event inside an envelope that numbers
    /// it and says when it was written, and the version is an event like
    /// any other.
    #[test]
    fn a_line_is_an_event_in_an_envelope_with_its_sequence_number_and_its_time() {
        let cases = [
            (
                Sequenced {
                    seq: 0,
                    at: "2026-12-06T02:36:43.123Z".parse().unwrap(),
                    event: AppUpdate::StreamVersion {
                        version: STREAM_VERSION,
                    },
                },
                format!(
                    r#"{{"seq":0,"at":"2026-12-06T02:36:43.123Z","event":{{"StreamVersion":{{"version":{STREAM_VERSION}}}}}}}"#
                ),
            ),
            (
                Sequenced {
                    seq: 7,
                    at: "2026-12-06T02:36:44Z".parse().unwrap(),
                    event: AppUpdate::ResourcesStart {},
                },
                r#"{"seq":7,"at":"2026-12-06T02:36:44.000Z","event":{"ResourcesStart":{}}}"#
                    .to_string(),
            ),
        ];
        // A line holds the time its writer hands it, cut to the
        // millisecond and not rounded.
        let written = Sequenced::at(
            7,
            "2026-12-06T02:36:43.9999Z".parse().unwrap(),
            AppUpdate::ResourcesStart {},
        );
        assert_eq!(
            serde_json::to_string(&written).unwrap(),
            r#"{"seq":7,"at":"2026-12-06T02:36:43.999Z","event":{"ResourcesStart":{}}}"#
        );

        for (sequenced, line) in cases {
            assert_eq!(serde_json::to_string(&sequenced).unwrap(), line);
            let read = serde_json::from_str::<Sequenced>(&line).unwrap();
            assert_eq!(read.seq, sequenced.seq);
            assert_eq!(read.at, sequenced.at);
            assert_eq!(
                std::mem::discriminant(&read.event),
                std::mem::discriminant(&sequenced.event)
            );
        }
    }

    /// A line's time has three digits after the second, always, as a run's
    /// name's has: none is left out on a whole second or a tenth.
    #[test]
    fn a_line_on_a_whole_second_or_a_tenth_holds_three_digits_after_the_second() {
        let cases = [
            ("2026-12-06T02:36:43Z", "2026-12-06T02:36:43.000Z"),
            ("2026-12-06T02:36:43.1Z", "2026-12-06T02:36:43.100Z"),
            ("2026-12-06T02:36:43.12Z", "2026-12-06T02:36:43.120Z"),
        ];
        for (now, written) in cases {
            let line = Sequenced::at(3, now.parse().unwrap(), AppUpdate::ResourcesStart {});

            let wire = serde_json::to_value(&line).unwrap();

            assert_eq!(wire["at"], written, "{now}");
            let read: Sequenced = serde_json::from_value(wire).unwrap();
            assert_eq!(read.at, now.parse::<Timestamp>().unwrap());
        }
        // A reader takes a time with fewer digits, as an older worker
        // wrote it.
        let older = r#"{"seq":7,"at":"2026-12-06T02:36:43.12Z","event":{"ResourcesStart":{}}}"#;
        let read: Sequenced = serde_json::from_str(older).unwrap();
        assert_eq!(
            read.at,
            "2026-12-06T02:36:43.120Z".parse::<Timestamp>().unwrap()
        );
    }

    /// The version reaches the fold as the first event of a stream, and
    /// again where a consumer folds a stream it did not check. Either way
    /// the view is left as it was.
    #[test]
    fn folding_the_version_leaves_the_view_as_it_was() {
        let version = AppUpdate::StreamVersion {
            version: STREAM_VERSION,
        };
        let as_json = |view: &AppView| serde_json::to_value(view).unwrap();

        let fresh = AppView::default().update(version.clone()).unwrap();
        assert_eq!(as_json(&fresh), as_json(&AppView::default()));

        let before = app_view_with_two_leaves();
        let after = before.clone().update(version).unwrap();
        assert_eq!(as_json(&after), as_json(&before));
    }

    /// What a run says as it begins is kept in the view, so a consumer of
    /// a live run or of its record can say what the run is.
    #[test]
    fn folding_what_a_run_says_as_it_begins_keeps_it_and_changes_nothing_else() {
        let run = RunName::new("2026-12-06T02:36:43.123Z".parse().unwrap(), RunKind::Parse);
        let start = RunStart::new(run, "plans/web.lusid".to_owned(), Vec::new());
        let line = r#"{"RunStarted":{"run":"20261206-023643-123-parse","kind":"Parse","plan":"plans/web.lusid","selection":[],"change_set":null}}"#;
        let event = AppUpdate::RunStarted(start.clone());
        assert_eq!(serde_json::to_string(&event).unwrap(), line);

        let read: AppUpdate = serde_json::from_str(line).unwrap();
        let view = AppView::default().update(read).unwrap();

        assert_eq!(view.started, Some(start));
        assert!(view.is_parse());
        assert!(!AppView::default().is_parse());
        let mut rest = view;
        rest.started = None;
        assert_eq!(
            serde_json::to_value(&rest).unwrap(),
            serde_json::to_value(AppView::default()).unwrap()
        );
    }

    /// An apply refused beside one in flight ends with a kind that holds
    /// the name of the run in flight beside the message, so no reader
    /// parses the message for it. Its line reads back as it was written,
    /// and the run exits as one the environment ended does.
    #[test]
    fn an_apply_refused_beside_one_in_flight_ends_with_a_kind_that_names_that_run() {
        let run = RunName::new("2026-12-06T02:36:43.123Z".parse().unwrap(), RunKind::Apply);
        let ending = RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::ApplyInFlight { run },
                message: "the apply 20261206-023643-123-apply is in flight".into(),
            },
        };
        let line = r#"{"RunEnded":{"Failed":{"error":{"kind":"ApplyInFlight","run":"20261206-023643-123-apply","message":"the apply 20261206-023643-123-apply is in flight"}}}}"#;

        let written = serde_json::to_string(&AppUpdate::RunEnded(ending.clone())).unwrap();
        assert_eq!(written, line);
        let read: AppUpdate = serde_json::from_str(line).unwrap();
        let AppUpdate::RunEnded(read) = read else {
            panic!("the line is a final event: {read:?}");
        };
        assert_eq!(read, ending);
        assert_eq!(ending.exit_code(), 2);
    }

    /// What a run of the part `/a` of [`app_view_with_two_leaves`] says it
    /// covers, as its line holds it.
    const COVERS_A: &str = r#"{"RunCovers":{"covered":[{"atom":"file:/a","pulled_in":true}]}}"#;

    /// The stream of a run that probes `/a` and finds no change, after
    /// `opening`, the events between the tree and the first probe.
    fn run_that_probes_a(opening: Vec<AppUpdate>) -> AppView {
        let mut events = opening;
        events.extend([
            AppUpdate::ResourceStatesNodeStart { atom: key("/a") },
            AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            },
            AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: None,
            },
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false }),
        ]);
        let fold = |view: AppView, event| view.update(event).expect("the event is folded");
        events.into_iter().fold(app_view_with_two_leaves(), fold)
    }

    /// A run of a part of the plan says which atoms it covers, each by its
    /// key, and the fold marks every other atom as left out, in the middle
    /// of the run and after its final event. Such an atom has no state, no
    /// change and no operation to wait for. The fold over a run of the
    /// whole plan, which sends no such event, marks none.
    #[test]
    fn the_fold_marks_each_atom_a_run_leaves_out_and_none_in_a_run_of_the_whole_plan() {
        let covers = AppUpdate::RunCovers {
            covered: vec![Covered {
                atom: key("/a"),
                pulled_in: true,
            }],
        };
        assert_eq!(serde_json::to_string(&covers).unwrap(), COVERS_A);
        let covers: AppUpdate = serde_json::from_str(COVERS_A).unwrap();

        let before_any_probe = app_view_with_two_leaves().update(covers.clone()).unwrap();
        assert!(matches!(
            leaf_state(&before_any_probe, 1),
            LeafState::Planned { .. }
        ));
        assert!(matches!(
            leaf_state(&before_any_probe, 2),
            LeafState::LeftOut { .. }
        ));

        let part = run_that_probes_a(vec![covers]);
        assert!(matches!(leaf_state(&part, 1), LeafState::NoChange { .. }));
        assert!(matches!(leaf_state(&part, 2), LeafState::LeftOut { .. }));
        assert!(part.resource_states_view().unwrap().nodes[2].is_none());
        assert!(part.resource_changes_view().unwrap().nodes[2].is_none());
        assert!(part.operations_tree_view().unwrap().nodes[2].is_none());

        let whole = run_that_probes_a(Vec::new());
        let left_out = |view: &AppView| {
            let leaves = view.resources.as_ref().unwrap().leaves();
            leaves
                .filter(|state| matches!(state, LeafState::LeftOut { .. }))
                .count()
        };
        assert_eq!(left_out(&part), 1);
        assert_eq!(left_out(&whole), 0);
        assert!(matches!(leaf_state(&whole, 2), LeafState::Planned { .. }));
    }

    /// What a run covers comes before its first probe and names atoms of
    /// the tree. After it, a probe of an atom that was left out is
    /// refused, and so is a change set that answers for one.
    #[test]
    fn what_a_run_covers_is_refused_out_of_its_place_and_so_is_a_probe_or_an_answer_for_an_atom_left_out()
     {
        let covers = |path: &str| AppUpdate::RunCovers {
            covered: vec![Covered {
                atom: key(path),
                pulled_in: false,
            }],
        };
        let refused = |view: AppView, event: AppUpdate| view.update(event).unwrap_err().to_string();

        assert_eq!(
            refused(app_view_with_two_leaves(), covers("/z")),
            "event RunCovers names the atom file:/z, but the resources tree holds no atom of that key"
        );

        // The probe of an atom has started, of one the event covers or of
        // one it leaves out.
        for probing in ["/a", "/b"] {
            let late = app_view_with_two_leaves()
                .update(AppUpdate::ResourceStatesNodeStart { atom: key(probing) })
                .unwrap();
            assert_eq!(
                refused(late, covers("/a")),
                format!(
                    "event RunCovers came with the atom file:{probing} in state Probing, and a run says what it covers before its first probe"
                )
            );
        }

        let part = || app_view_with_two_leaves().update(covers("/a")).unwrap();
        assert_eq!(
            refused(
                part(),
                AppUpdate::ResourceStatesNodeStart { atom: key("/b") }
            ),
            "event ResourceStatesNodeStart names the atom file:/b, which is in state LeftOut; transition not allowed"
        );
        let PlanTree::Leaf { node: b, .. } = resource_leaf("/b") else {
            unreachable!("`resource_leaf` makes a leaf");
        };
        let answers_for_b = ChangeSet::of_selection(
            vec!["item".parse().expect("a path")],
            vec![AtomAnswer::new(&b, false, None)],
            Vec::new(),
        );
        let PlanTree::Leaf { node: a, .. } = resource_leaf("/a") else {
            unreachable!("`resource_leaf` makes a leaf");
        };
        let fired_by_b = ChangeSet::of_selection(
            vec!["item".parse().expect("a path")],
            vec![AtomAnswer::new(&a, false, None)],
            vec![FiredHandler {
                item: "item".parse().expect("a path"),
                atoms: vec![key("/b")],
                operations: vec![command_op("reload")],
                left_offline: vec![],
                owed: None,
            }],
        );
        for of_b in [answers_for_b, fired_by_b] {
            assert_eq!(
                refused(part(), AppUpdate::ChangeSet(of_b)),
                "event ChangeSet names the atom file:/b, which is in state LeftOut; transition not allowed"
            );
        }
    }

    /// A run told a side says which atoms it leaves to the other, each by
    /// its key, and the fold marks each as left out, to the other side,
    /// in the middle of the run and after its final event. It comes
    /// before any probe and names atoms of the tree, and after it a
    /// probe of an atom that was left is refused. An atom a selection
    /// left out is left to no side.
    #[test]
    fn the_fold_marks_each_atom_a_run_of_a_side_leaves_as_left_to_the_other_side_and_refuses_the_event_out_of_its_place()
     {
        const LEAVES_B: &str = r#"{"RunLeaves":{"side":"machine","atoms":["file:/b"]}}"#;
        let leaves = AppUpdate::RunLeaves {
            side: Side::Machine,
            atoms: vec![key("/b")],
        };
        assert_eq!(serde_json::to_string(&leaves).unwrap(), LEAVES_B);
        let leaves: AppUpdate = serde_json::from_str(LEAVES_B).unwrap();
        let left_to = |view: &AppView, leaf: usize| match leaf_state(view, leaf) {
            LeafState::LeftOut { to, .. } => Some(*to),
            _ => None,
        };

        let before_any_probe = app_view_with_two_leaves().update(leaves.clone()).unwrap();
        assert!(matches!(
            leaf_state(&before_any_probe, 1),
            LeafState::Planned { .. }
        ));
        assert_eq!(left_to(&before_any_probe, 2), Some(Some(Side::User)));
        let ended = run_that_probes_a(vec![leaves.clone()]);
        assert!(matches!(leaf_state(&ended, 1), LeafState::NoChange { .. }));
        assert_eq!(left_to(&ended, 2), Some(Some(Side::User)));
        let by_a_selection = app_view_with_two_leaves()
            .update(serde_json::from_str(COVERS_A).unwrap())
            .unwrap();
        assert_eq!(left_to(&by_a_selection, 2), Some(None));

        let refused = |view: AppView, event: AppUpdate| view.update(event).unwrap_err().to_string();
        let leaves_z = AppUpdate::RunLeaves {
            side: Side::User,
            atoms: vec![key("/z")],
        };
        assert_eq!(
            refused(app_view_with_two_leaves(), leaves_z),
            "event RunLeaves names the atom file:/z, but the resources tree holds no atom of that key"
        );
        let late = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/b") })
            .unwrap();
        assert_eq!(
            refused(late, leaves.clone()),
            "event RunLeaves names the atom file:/b, which is in state Probing; transition not allowed"
        );
        assert_eq!(
            refused(
                before_any_probe,
                AppUpdate::ResourceStatesNodeStart { atom: key("/b") }
            ),
            "event ResourceStatesNodeStart names the atom file:/b, which is in state LeftOut; transition not allowed"
        );
    }

    /// The wire shape of each ending, as a reader of the stream sees it.
    #[test]
    fn each_ending_reads_back_from_its_line_on_the_wire() {
        let cases = [
            (
                RunEnding::Succeeded { had_changes: true },
                r#"{"RunEnded":{"Succeeded":{"had_changes":true}}}"#,
            ),
            (
                RunEnding::Aborted {
                    resource_epoch: 2,
                    at: AbortedAt::Ask,
                    by: AbortedBy::No,
                },
                r#"{"RunEnded":{"Aborted":{"resource_epoch":2,"at":"Ask","by":"No"}}}"#,
            ),
            (
                RunEnding::Aborted {
                    resource_epoch: 0,
                    at: AbortedAt::Probes,
                    by: AbortedBy::Signal,
                },
                r#"{"RunEnded":{"Aborted":{"resource_epoch":0,"at":"Probes","by":"Signal"}}}"#,
            ),
            (
                RunEnding::Aborted {
                    resource_epoch: 1,
                    at: AbortedAt::Operation { index: (3, 1) },
                    by: AbortedBy::Cancel,
                },
                r#"{"RunEnded":{"Aborted":{"resource_epoch":1,"at":{"Operation":{"index":[3,1]}},"by":"Cancel"}}}"#,
            ),
            (
                RunEnding::NeedsApproval {
                    resource_epoch: 3,
                    ask: EpochAsk::Unknown,
                    differences: vec![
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
                    ],
                },
                r#"{"RunEnded":{"NeedsApproval":{"resource_epoch":3,"ask":"Unknown","differences":[{"atom":"command:check","difference":{"WasUnknown":{}}},{"atom":"command:check","difference":{"Handlers":{"item":"check"}}}]}}}"#,
            ),
            (
                RunEnding::NeedsApproval {
                    resource_epoch: 0,
                    ask: EpochAsk::Epoch,
                    differences: Vec::new(),
                },
                r#"{"RunEnded":{"NeedsApproval":{"resource_epoch":0,"ask":"Epoch","differences":[]}}}"#,
            ),
            (
                RunEnding::Failed {
                    error: RunError {
                        kind: RunErrorKind::Plan {
                            file: "plan.lusid".into(),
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
                        message: "bad".into(),
                    },
                },
                r#"{"RunEnded":{"Failed":{"error":{"kind":"Plan","file":"plan.lusid","span":{"start":{"line":7,"column":14},"end":{"line":7,"column":22}},"message":"bad"}}}}"#,
            ),
            (
                RunEnding::Failed {
                    error: RunError {
                        kind: RunErrorKind::Plan {
                            file: "plan.lusid".into(),
                            span: None,
                        },
                        message: "bad".into(),
                    },
                },
                r#"{"RunEnded":{"Failed":{"error":{"kind":"Plan","file":"plan.lusid","span":null,"message":"bad"}}}}"#,
            ),
            (
                RunEnding::Failed {
                    error: RunError {
                        kind: RunErrorKind::KeyConflict {
                            key: "file.mode:/etc/motd".parse().unwrap(),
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
                        message: "bad".into(),
                    },
                },
                r#"{"RunEnded":{"Failed":{"error":{"kind":"KeyConflict","key":"file.mode:/etc/motd","places":[{"path":"motd","file":"plan.lusid"},{"path":"web/motd","file":"plans/web.lusid"}],"message":"bad"}}}}"#,
            ),
            (
                RunEnding::Failed {
                    error: RunError {
                        kind: RunErrorKind::Operation {
                            atoms: vec![key("/a"), AtomKey::new("apt", "curl")],
                        },
                        message: "bad".into(),
                    },
                },
                r#"{"RunEnded":{"Failed":{"error":{"kind":"Operation","atoms":["file:/a","apt:curl"],"message":"bad"}}}}"#,
            ),
            (
                RunEnding::Failed {
                    error: RunError {
                        kind: RunErrorKind::Probe {
                            atom: AtomKey::new("systemd", "syncthing.service")
                                .in_scope(Scope::User),
                        },
                        message: "bad".into(),
                    },
                },
                r#"{"RunEnded":{"Failed":{"error":{"kind":"Probe","atom":"systemd@user:syncthing.service","message":"bad"}}}}"#,
            ),
            (
                RunEnding::Failed {
                    error: RunError {
                        kind: RunErrorKind::ChangeSet,
                        message: "bad".into(),
                    },
                },
                r#"{"RunEnded":{"Failed":{"error":{"kind":"ChangeSet","message":"bad"}}}}"#,
            ),
            (
                RunEnding::Failed {
                    error: RunError {
                        kind: RunErrorKind::NotAsApproved {
                            resource_epoch: 1,
                            differences: vec![
                                Unapproved {
                                    atom: key("/a"),
                                    difference: Difference::NoChange {},
                                },
                                Unapproved {
                                    atom: AtomKey::new("apt", "curl"),
                                    difference: Difference::WasUnknown {},
                                },
                                Unapproved {
                                    atom: AtomKey::new("apt", "curl"),
                                    difference: Difference::Handlers {
                                        item: "web/conf".parse().unwrap(),
                                    },
                                },
                            ],
                        },
                        message: "bad".into(),
                    },
                },
                r#"{"RunEnded":{"Failed":{"error":{"kind":"NotAsApproved","resource_epoch":1,"differences":[{"atom":"file:/a","difference":{"NoChange":{}}},{"atom":"apt:curl","difference":{"WasUnknown":{}}},{"atom":"apt:curl","difference":{"Handlers":{"item":"web/conf"}}}],"message":"bad"}}}}"#,
            ),
        ];
        for (ending, line) in cases {
            let update = AppUpdate::RunEnded(ending.clone());
            assert_eq!(serde_json::to_string(&update).unwrap(), line);
            match serde_json::from_str::<AppUpdate>(line).unwrap() {
                AppUpdate::RunEnded(read) => assert_eq!(read, ending),
                other => panic!("expected RunEnded, got {other:?}"),
            }
        }
    }

    /// A branch with `id`, `requires`, `required_by`, and an `on_change`
    /// handler folds through `ResourcesNode` and is then readable via
    /// `plan_item_meta(branch_arena_index)`. The arena index mirrors the
    /// pre-order walk of the original `PlanTree<Atom>`.
    #[test]
    fn plan_item_meta_round_trips_through_resources_node() {
        let plan_item_id = PlanNodeId::PlanItem {
            path: "nginx-config".parse().expect("the test's id is one"),
            plan_id: PlanId::Path(PathBuf::from("test.lusid")),
        };
        let upstream_id = PlanNodeId::PlanItem {
            path: "nginx-install".parse().expect("the test's id is one"),
            plan_id: PlanId::Path(PathBuf::from("test.lusid")),
        };
        let downstream_id = PlanNodeId::PlanItem {
            path: "nginx-reload".parse().expect("the test's id is one"),
            plan_id: PlanId::Path(PathBuf::from("test.lusid")),
        };
        let plan_item_branch = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(plan_item_id.clone()),
                requires: vec![upstream_id.clone()],
                required_by: vec![downstream_id.clone()],
                handlers: vec![command_op("systemctl reload nginx")],
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/etc/nginx/nginx.conf")],
        };
        let root = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![plan_item_branch],
        };

        let v = AppView::default()
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode { tree: root })
            .unwrap()
            .update(AppUpdate::ResourcesComplete {})
            .unwrap();

        // Arena indices (pre-order): 0=root, 1=plan-item branch, 2=leaf.
        let root_meta = v.plan_item_meta(0).expect("root meta");
        assert!(root_meta.id.is_none());
        assert!(root_meta.requires.is_empty());
        assert!(root_meta.required_by.is_empty());
        assert!(root_meta.handlers.is_empty());

        let meta = v.plan_item_meta(1).expect("plan-item meta");
        assert_eq!(meta.id.as_ref(), Some(&plan_item_id));
        assert_eq!(meta.requires, vec![upstream_id]);
        assert_eq!(meta.required_by, vec![downstream_id]);
        assert_eq!(meta.handlers.len(), 1);
        assert!(
            matches!(
                meta.handlers[0],
                Operation::Command(CommandOperation { ref command, .. }) if command == "systemctl reload nginx",
            ),
            "handler {:?}",
            meta.handlers[0],
        );

        assert!(v.plan_item_meta(2).is_none(), "leaf index returns None");
        assert!(v.plan_item_meta(99).is_none(), "out-of-range returns None");
    }

    #[test]
    fn plan_item_meta_returns_none_before_resources_arrive() {
        let v = AppView::default();
        assert!(v.plan_item_meta(0).is_none());
    }

    #[test]
    fn pipeline_info_populates_total_and_atom_epoch_map() {
        let v = AppView::default();
        assert_eq!(v.resource_epochs_total(), None);
        assert!(v.epoch_of_atom(0).is_none());

        // The event names each atom by its key, and the view holds each
        // epoch under the atom's place in its own tree.
        let v = app_view_with_two_leaves()
            .update(AppUpdate::PipelineInfo {
                resource_epochs_total: 3,
                atom_epoch: BTreeMap::from([(key("/a"), 0), (key("/b"), 2)]),
            })
            .unwrap();

        assert_eq!(v.resource_epochs_total(), Some(3));
        assert_eq!(v.epoch_of_atom(1), Some(0));
        assert_eq!(v.epoch_of_atom(2), Some(2));
        assert_eq!(v.epoch_of_atom(0), None, "a branch has no epoch");
        assert_eq!(v.epoch_of_atom(99), None);
    }

    #[test]
    fn pipeline_info_that_names_an_atom_the_tree_does_not_hold_is_rejected() {
        let epochs = || AppUpdate::PipelineInfo {
            resource_epochs_total: 1,
            atom_epoch: BTreeMap::from([(key("/nowhere"), 0)]),
        };
        let err = app_view_with_two_leaves().update(epochs()).unwrap_err();
        assert!(
            matches!(
                &err,
                AppViewError::NoSuchAtom { event: "PipelineInfo", atom } if *atom == key("/nowhere")
            ),
            "got {err:?}"
        );
        let err = AppView::default().update(epochs()).unwrap_err();
        assert!(
            matches!(err, AppViewError::NoResourcesTree { .. }),
            "got {err:?}"
        );
    }

    /// The answer of a preview for the atom [`resource_leaf`] makes for
    /// `path`, which stands as the plan wants it.
    fn stands(path: &str) -> AtomAnswer {
        AtomAnswer::new(&atom_of(path), false, None)
    }

    /// The atom [`resource_leaf`] makes for `path`.
    fn atom_of(path: &str) -> Atom {
        let PlanTree::Leaf { node: atom, .. } = resource_leaf(path) else {
            unreachable!("`resource_leaf` makes a leaf");
        };
        atom
    }

    #[test]
    fn a_change_set_is_kept_as_it_was_sent() {
        let change_set = ChangeSet::new(vec![stands("/a"), stands("/b")], vec![]);
        let digest = change_set.digest().to_string();

        let v = app_view_with_two_leaves()
            .update(AppUpdate::ChangeSet(change_set))
            .unwrap();

        let kept = v.change_set.expect("the view keeps the change set");
        assert_eq!(kept.digest(), digest);
        assert_eq!(kept.answers().len(), 2);
    }

    /// The answer of a preview for the atom [`resource_leaf`] makes for
    /// `path`, which cannot be probed yet.
    fn unknown(path: &str) -> AtomAnswer {
        AtomAnswer::unknown(&atom_of(path), true, Vec::new())
    }

    /// An atom that cannot be probed yet has no event of its own: its
    /// probe starts, and the change set says how it ended.
    #[test]
    fn a_change_set_ends_the_probe_of_each_atom_it_answers_unknown_for() {
        let v = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/b") })
            .unwrap()
            .update(AppUpdate::ChangeSet(ChangeSet::new(
                vec![stands("/a"), unknown("/b")],
                vec![],
            )))
            .unwrap();
        assert!(matches!(leaf_state(&v, 2), LeafState::Unknown { .. }));

        let v = v
            .update(AppUpdate::RunEnded(RunEnding::Succeeded {
                had_changes: false,
            }))
            .unwrap();
        // The final event cuts no probe: none is still out.
        assert!(matches!(leaf_state(&v, 2), LeafState::Unknown { .. }));

        // A probe that never started did not end as unknown.
        let err = app_view_with_two_leaves()
            .update(AppUpdate::ChangeSet(ChangeSet::new(
                vec![unknown("/b")],
                vec![],
            )))
            .unwrap_err();
        assert!(
            matches!(
                &err,
                AppViewError::InvalidLeafTransition {
                    event: "ChangeSet",
                    state: "Planned",
                    ..
                }
            ),
            "got {err:?}"
        );
    }

    /// A preview goes on past a probe that fails, and its change set is
    /// the one word of that failure before the final event: the atom's
    /// leaf holds the answer's message. An atom behind it was not
    /// probed, and its unknown answer names what it waits on. The stream's version
    /// rose with both answers.
    #[test]
    fn a_change_set_ends_the_probe_of_an_atom_it_answers_failed_for_and_makes_an_atom_behind_it_unknown_with_no_probe()
     {
        const { assert!(STREAM_VERSION >= 55) };
        let failed = AtomAnswer::failed(&atom_of("/a"), false, "no such program".to_owned());
        let behind = AtomAnswer::unknown(&atom_of("/b"), false, vec![key("/a")]);
        let change_set = ChangeSet::new(vec![failed, behind], vec![]);
        assert_eq!(
            serde_json::to_value(&change_set.answers()[1].answer).unwrap(),
            serde_json::json!({ "Unknown": { "waits_on": ["file:/a"] } }),
        );

        let v = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ChangeSet(change_set))
            .unwrap();
        match leaf_state(&v, 1) {
            LeafState::ProbeFailed { error, .. } => assert_eq!(error, "no such program"),
            other => panic!("expected ProbeFailed, got {other:?}"),
        }
        assert!(matches!(leaf_state(&v, 2), LeafState::Unknown { .. }));

        // The final event names every failed probe, and moves no leaf.
        let ending = RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Probes {
                    atoms: vec![key("/a")],
                },
                message: "1 probe failed".to_owned(),
            },
        };
        assert_eq!(ending.exit_code(), 1);
        let v = v.update(AppUpdate::RunEnded(ending)).unwrap();
        assert!(matches!(leaf_state(&v, 1), LeafState::ProbeFailed { .. }));
        assert!(matches!(leaf_state(&v, 2), LeafState::Unknown { .. }));
    }

    /// The version rose with the field, which a reader of the version
    /// before would skip, and so refuse the change set by its digest.
    #[test]
    fn the_change_that_removes_a_user_holds_whether_its_processes_are_ended_and_the_version_rose() {
        const { assert!(STREAM_VERSION >= 56) };
        let change = ResourceChange::User(lusid_resource::user::UserChange::Delete {
            name: "ada".to_owned(),
            remove_home: false,
            ends_processes: true,
        });
        assert_eq!(
            serde_json::to_value(&change).unwrap(),
            serde_json::json!({
                "User": { "Delete": { "name": "ada", "remove_home": false, "ends_processes": true } }
            }),
        );
    }

    /// The version rose with the change, which a reader of the version
    /// before would refuse, and with the shape of an apt atom and state.
    #[test]
    fn the_change_that_removes_a_package_holds_every_package_apt_takes_and_the_version_rose() {
        const { assert!(STREAM_VERSION >= 58) };
        let change = ResourceChange::Apt(AptChange::Remove {
            packages: vec!["app".to_owned(), "lib-a".to_owned()],
            takes: vec!["plugin".to_owned(), "app".to_owned(), "lib-a".to_owned()],
        });
        assert_eq!(
            serde_json::to_value(&change).unwrap(),
            serde_json::json!({
                "Apt": { "Remove": {
                    "packages": ["app", "lib-a"],
                    "takes": ["plugin", "app", "lib-a"],
                } }
            }),
        );
        let state = ResourceState::Apt(AptState::NotInstalled {
            adds: vec!["lib-a".to_owned(), "app".to_owned()],
        });
        assert_eq!(
            serde_json::to_value(&state).unwrap(),
            serde_json::json!({ "Apt": { "NotInstalled": { "adds": ["lib-a", "app"] } } }),
        );
    }

    /// The version rose with the pacman and the aur change that removes,
    /// and with the shape of each one's atom and of a state of it that
    /// is wanted gone.
    #[test]
    fn the_change_that_removes_a_pacman_or_an_aur_package_holds_every_package_pacman_takes_and_the_version_rose()
     {
        use lusid_resource::aur::{AurChange, AurResource};
        use lusid_resource::pacman::{PacmanChange, PacmanState, Removal};

        const { assert!(STREAM_VERSION >= 61) };
        let removal = || Removal {
            packages: vec!["app".to_owned(), "lib-a".to_owned()],
            takes: vec!["plugin".to_owned(), "app".to_owned(), "lib-a".to_owned()],
        };
        let written = serde_json::json!({
            "packages": ["app", "lib-a"],
            "takes": ["plugin", "app", "lib-a"],
        });
        assert_eq!(
            serde_json::to_value(ResourceChange::Pacman(PacmanChange::Remove(removal()))).unwrap(),
            serde_json::json!({ "Pacman": { "Remove": written } }),
        );
        assert_eq!(
            serde_json::to_value(ResourceChange::Aur(AurChange::Remove(removal()))).unwrap(),
            serde_json::json!({ "Aur": { "Remove": written } }),
        );
        assert_eq!(
            serde_json::to_value(ResourceState::Pacman(PacmanState::Removable(removal()))).unwrap(),
            serde_json::json!({ "Pacman": { "Removable": written } }),
        );
        let gone = Resource::Aur(AurResource::Absent {
            package: "app".to_owned(),
            with: vec!["lib-a".to_owned()],
        });
        assert_eq!(
            serde_json::to_value(&gone).unwrap(),
            serde_json::json!({ "Aur": { "Absent": { "package": "app", "with": ["lib-a"] } } }),
        );
    }

    /// The version rose with a locked machine's apt atoms: a package at
    /// the version its lock holds, the atom of the lock's packages that
    /// no item names, the state of a package behind its lock and the
    /// change that brings it to the lock's version.
    #[test]
    fn a_locked_machine_s_apt_atoms_their_state_and_their_change_have_shapes_of_their_own_and_the_version_rose()
     {
        use lusid_resource::apt::{AptChange, AptResource, AptState, Differs, Held};

        const { assert!(STREAM_VERSION >= 62) };
        let held = || Held {
            package: "curl".to_owned(),
            version: "8.14.1-2".to_owned(),
            arch: "amd64".to_owned(),
        };
        let written = serde_json::json!({
            "package": "curl", "version": "8.14.1-2", "arch": "amd64",
        });
        let told = Resource::Apt(AptResource::PresentAt(held()));
        assert_eq!(
            serde_json::to_value(&told).unwrap(),
            serde_json::json!({ "Apt": { "PresentAt": written } }),
        );
        let lock_s = Resource::Apt(AptResource::Held {
            packages: vec![held()],
        });
        assert_eq!(
            serde_json::to_value(&lock_s).unwrap(),
            serde_json::json!({ "Apt": { "Held": { "packages": [written] } } }),
        );
        assert_eq!(lock_s.key(&"").to_string(), "apt.lock:packages");
        let behind = ResourceState::Apt(AptState::Behind {
            behind: vec![Differs {
                held: held(),
                installed: "8.14.1-1".to_owned(),
            }],
        });
        assert_eq!(
            serde_json::to_value(&behind).unwrap(),
            serde_json::json!({ "Apt": { "Behind": { "behind": [
                { "held": written, "installed": "8.14.1-1" },
            ] } } }),
        );
        let change = ResourceChange::Apt(AptChange::Upgrade {
            packages: vec![held().word()],
        });
        assert_eq!(
            serde_json::to_value(&change).unwrap(),
            serde_json::json!({ "Apt": { "Upgrade": { "packages": ["curl:amd64=8.14.1-2"] } } }),
        );
    }

    /// The version rose with a locked machine's install, a change of its
    /// own, and with the three operations a locked machine's apt change
    /// lowers to.
    #[test]
    fn a_locked_machine_s_install_and_its_three_operations_have_shapes_of_their_own_and_the_version_rose()
     {
        use lusid_operation::{Operation, operations::apt::AptOperation};
        use lusid_resource::apt::AptChange;

        const { assert!(STREAM_VERSION >= 63) };
        let packages = || vec!["curl:amd64=8.14.1-2".to_owned()];
        let change = ResourceChange::Apt(AptChange::InstallAt {
            package: "curl:amd64=8.14.1-2".to_owned(),
        });
        assert_eq!(
            serde_json::to_value(&change).unwrap(),
            serde_json::json!({ "Apt": { "InstallAt": { "package": "curl:amd64=8.14.1-2" } } }),
        );
        let written =
            |operation: AptOperation| serde_json::to_value(Operation::Apt(operation)).unwrap();
        assert_eq!(
            written(AptOperation::Download {
                packages: packages()
            }),
            serde_json::json!({ "Apt": { "Download": { "packages": packages() } } }),
        );
        assert_eq!(
            written(AptOperation::Compare),
            serde_json::json!({ "Apt": "Compare" }),
        );
        assert_eq!(
            written(AptOperation::InstallCompared {
                packages: packages()
            }),
            serde_json::json!({ "Apt": { "InstallCompared": { "packages": packages() } } }),
        );
    }

    /// A removed thing's key is of no atom of the tree: the fold looks
    /// none up, and keeps each removal in the change set it holds. The
    /// version rose with the entry, which a reader of the version before
    /// would skip, and so refuse the change set by its digest.
    #[test]
    fn the_fold_keeps_a_change_set_s_removed_changes_beside_the_tree_and_the_version_rose() {
        let change = ResourceChange::File(lusid_resource::file::FileChange::Remove {
            path: FilePath::new("/nowhere"),
            sudo: false,
        });
        let paths = vec!["old".parse().expect("the test's path is one")];
        let removed = RemovedChange::new(key("/nowhere"), paths, change);
        let change_set =
            ChangeSet::new(vec![stands("/a"), stands("/b")], vec![]).with_removals(vec![removed]);

        let v = app_view_with_two_leaves()
            .update(AppUpdate::ChangeSet(change_set))
            .unwrap();

        let kept = v.change_set.expect("the view keeps the change set");
        assert_eq!(kept.removals().len(), 1);
        assert_eq!(kept.removals()[0].key, key("/nowhere"));
        assert_eq!(kept.removals()[0].kind, ChangeKind::Removed);
        const { assert!(STREAM_VERSION >= 49) };
    }

    #[test]
    fn a_change_set_that_names_an_atom_the_tree_does_not_hold_is_rejected() {
        let answered = ChangeSet::new(vec![stands("/a"), stands("/nowhere")], vec![]);
        let fired = ChangeSet::new(
            vec![stands("/a")],
            vec![FiredHandler {
                item: "item".parse().expect("the test's path is one"),
                atoms: vec![key("/nowhere")],
                operations: vec![command_op("reload")],
                left_offline: vec![],
                owed: None,
            }],
        );
        for change_set in [answered, fired] {
            let err = app_view_with_two_leaves()
                .update(AppUpdate::ChangeSet(change_set))
                .unwrap_err();
            assert!(
                matches!(
                    &err,
                    AppViewError::NoSuchAtom { event: "ChangeSet", atom } if *atom == key("/nowhere")
                ),
                "got {err:?}"
            );
        }
    }

    /// Every event that names an atom names it by its key, under `atom`,
    /// and none holds the atom's place in the tree.
    #[test]
    fn an_event_names_an_atom_by_its_key_on_the_wire() {
        let cases = [
            (
                AppUpdate::ResourceStatesNodeStart { atom: key("/a") },
                r#"{"ResourceStatesNodeStart":{"atom":"file:/a"}}"#,
            ),
            (
                AppUpdate::ResourceStatesNodeComplete {
                    atom: key("/a"),
                    state: file_state(),
                },
                r#"{"ResourceStatesNodeComplete":{"atom":"file:/a","state":{"File":"Absent"}}}"#,
            ),
            (
                AppUpdate::ResourceChangesNode {
                    atom: key("/a"),
                    change: None,
                },
                r#"{"ResourceChangesNode":{"atom":"file:/a","change":null}}"#,
            ),
            (
                AppUpdate::ResourceLeftOffline {
                    atom: key("/a"),
                    left: Left::Start,
                },
                r#"{"ResourceLeftOffline":{"atom":"file:/a","left":"Start"}}"#,
            ),
            (
                AppUpdate::ResourceApplyFailed {
                    atom: key("/a"),
                    error: "boom".into(),
                },
                r#"{"ResourceApplyFailed":{"atom":"file:/a","error":"boom"}}"#,
            ),
            // The keys of the epochs are written in their own order,
            // whatever order they were put in.
            (
                AppUpdate::PipelineInfo {
                    resource_epochs_total: 2,
                    atom_epoch: BTreeMap::from([(key("/b"), 1), (key("/a"), 0)]),
                },
                r#"{"PipelineInfo":{"resource_epochs_total":2,"atom_epoch":{"file:/a":0,"file:/b":1}}}"#,
            ),
            (
                AppUpdate::EpochReady {
                    resource_epoch: 0,
                    token: AskToken::of([0xa5; AskToken::BYTES]),
                    summary: EpochSummary {
                        ask: EpochAsk::Epoch,
                        atoms_total: 1,
                        atoms_changed: 1,
                        handlers: vec![],
                        change_labels: vec![change_label("/a")],
                        truncated_count: 0,
                    },
                },
                r#"{"EpochReady":{"resource_epoch":0,"token":"a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5","summary":{"ask":"Epoch","atoms_total":1,"atoms_changed":1,"handlers":[],"change_labels":[{"atom":"file:/a","kind":"Modified","summary":"change /a"}],"truncated_count":0}}}"#,
            ),
            (
                AppUpdate::SudoAsks {
                    token: AskToken::of([0xa5; AskToken::BYTES]),
                    prompt: "[sudo] password for me:".into(),
                    after_wrong_password: false,
                },
                r#"{"SudoAsks":{"token":"a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5","prompt":"[sudo] password for me:","after_wrong_password":false}}"#,
            ),
            (
                AppUpdate::SudoAsks {
                    token: AskToken::of([0x5a; AskToken::BYTES]),
                    prompt: "[sudo] password for me:".into(),
                    after_wrong_password: true,
                },
                r#"{"SudoAsks":{"token":"5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a","prompt":"[sudo] password for me:","after_wrong_password":true}}"#,
            ),
            (
                AppUpdate::UnknownsAppliedOffline {
                    resource_epoch: 3,
                    summary: EpochSummary {
                        ask: EpochAsk::Unknown,
                        atoms_total: 2,
                        atoms_changed: 1,
                        handlers: vec![],
                        change_labels: vec![change_label("/a")],
                        truncated_count: 0,
                    },
                },
                r#"{"UnknownsAppliedOffline":{"resource_epoch":3,"summary":{"ask":"Unknown","atoms_total":2,"atoms_changed":1,"handlers":[],"change_labels":[{"atom":"file:/a","kind":"Modified","summary":"change /a"}],"truncated_count":0}}}"#,
            ),
        ];
        for (event, line) in cases {
            let written = serde_json::to_string(&event).expect("an event encodes");
            assert_eq!(written, line);
            let read: AppUpdate = serde_json::from_str(line).expect("an event decodes");
            assert_eq!(
                serde_json::to_string(&read).expect("it encodes again"),
                line
            );
        }

        let operations = AppUpdate::OperationsNode {
            atom: key("/a"),
            operations: op_leaf("op"),
        };
        let written = serde_json::to_value(&operations).expect("an event encodes");
        assert_eq!(written["OperationsNode"]["atom"], "file:/a");
    }

    #[test]
    fn operations_apply_epoch_added_records_resource_epoch_and_phase() {
        let v = AppView::default()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 1,
                phase: Phase::Change,
                operations: vec![command_op("op-a")],
            })
            .unwrap()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 1,
                resource_epoch: 1,
                phase: Phase::OnChange,
                operations: vec![command_op("op-b")],
            })
            .unwrap();

        let change_meta = v.operation_epoch_meta(0).expect("change-phase meta");
        assert_eq!(change_meta.resource_epoch, 1);
        assert_eq!(change_meta.phase, Phase::Change);

        let on_change_meta = v.operation_epoch_meta(1).expect("on-change-phase meta");
        assert_eq!(on_change_meta.resource_epoch, 1);
        assert_eq!(on_change_meta.phase, Phase::OnChange);

        assert!(
            v.operation_epoch_meta(2).is_none(),
            "out-of-range returns None"
        );
    }

    fn change_label(atom: &str) -> ChangeLabel {
        ChangeLabel {
            atom: key(atom),
            kind: ChangeKind::Modified,
            summary: format!("change {atom}"),
        }
    }

    /// A token is its sixteen bytes as lowercase hex, and is written as a
    /// plain string.
    #[test]
    fn a_token_is_its_bytes_as_32_characters_of_lowercase_hex() {
        let mut bytes = [0; AskToken::BYTES];
        bytes[0] = 0x9f;
        bytes[15] = 0x0a;
        let token = AskToken::of(bytes);
        assert_eq!(
            serde_json::to_string(&token).unwrap(),
            r#""9f00000000000000000000000000000a""#
        );
    }

    /// An answer's line names its ask by the ask's token and says yes or
    /// no. A line that holds no token is no answer, one that names an
    /// epoch in its place among them.
    #[test]
    fn an_answer_s_line_holds_the_token_of_the_ask_it_answers_and_reads_back() {
        let token = AskToken::of([0x3c; AskToken::BYTES]);
        let yes = AskAnswer {
            token: token.clone(),
            action: AckAction::Apply,
        };
        let no = AskAnswer {
            token,
            action: AckAction::Abort,
        };
        let yes_line = serde_json::to_string(&yes).unwrap();
        assert_eq!(
            yes_line,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"apply"}"#
        );
        let no_line = serde_json::to_string(&no).unwrap();
        assert_eq!(
            no_line,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"abort"}"#
        );

        assert_eq!(serde_json::from_str::<AskAnswer>(&yes_line).unwrap(), yes);
        assert_eq!(serde_json::from_str::<AskAnswer>(&no_line).unwrap(), no);
        for no_answer in [
            r#"{"action":"apply"}"#,
            r#"{"resource_epoch":3,"action":"apply"}"#,
            r#"{"token":3,"action":"apply"}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c"}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"maybe"}"#,
        ] {
            assert!(
                serde_json::from_str::<AskAnswer>(no_answer).is_err(),
                "{no_answer}"
            );
        }
    }

    /// An answer's line holds the ask's token and a yes or a no, each
    /// once, and no key more. A key the worker does not read could narrow
    /// what the front end meant by its yes, so a line with one is no
    /// answer, though it holds the token and a yes. A key given twice is
    /// no answer either: which of the two counts is no reader's to guess.
    #[test]
    fn a_line_with_a_key_more_or_a_key_twice_is_no_answer() {
        for no_answer in [
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"apply","x":1}"#,
            r#"{"x":1,"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"apply"}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"abort","resource_epoch":3}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"apply","token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c"}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"apply","action":"abort"}"#,
        ] {
            assert!(
                serde_json::from_str::<AskAnswer>(no_answer).is_err(),
                "{no_answer}"
            );
        }
    }

    /// A cancel's line names no ask, and is told from an answer by its
    /// text: neither reads as the other, so the worker reads a cancel
    /// before the rule that makes a line that is no answer a no.
    #[test]
    fn a_cancel_s_line_names_no_ask_and_is_no_answer() {
        assert_eq!(CancelRun::LINE, "{\"action\":\"cancel\"}\n");
        let cancel = CancelRun {
            action: CancelAction::Cancel,
        };
        assert_eq!(
            format!("{}\n", serde_json::to_string(&cancel).unwrap()),
            CancelRun::LINE
        );
        assert_eq!(
            serde_json::from_str::<CancelRun>(CancelRun::LINE).unwrap(),
            cancel
        );
        assert!(serde_json::from_str::<AskAnswer>(CancelRun::LINE).is_err());
        for no_cancel in [
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"abort"}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"cancel"}"#,
            r#"{"action":"abort"}"#,
            r#"{}"#,
        ] {
            assert!(
                serde_json::from_str::<CancelRun>(no_cancel).is_err(),
                "{no_cancel}"
            );
        }
    }

    /// The line a front end of a version before 53 wrote to keep an ask,
    /// its beat, is no line of the wire: it reads as no answer, so a
    /// worker takes it as a no, and as no cancel.
    #[test]
    fn the_beat_of_an_older_front_end_is_no_answer_and_no_cancel() {
        let beat = r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"here"}"#;
        assert!(serde_json::from_str::<AskAnswer>(beat).is_err());
        assert!(serde_json::from_str::<CancelRun>(beat).is_err());
        assert!(serde_json::from_str::<SudoPassword>(beat).is_err());
    }

    /// An ask's line says when the ask gives up, ten minutes after it was
    /// written, and a line that holds no ask says nothing.
    #[test]
    fn an_ask_s_line_gives_up_ten_minutes_after_it_was_written_and_no_other_line_does() {
        let written: Timestamp = "2026-12-06T02:36:43Z".parse().unwrap();
        let asks = AppUpdate::SudoAsks {
            token: AskToken::of([0x3c; AskToken::BYTES]),
            prompt: "[sudo] password for me:".to_owned(),
            after_wrong_password: false,
        };
        assert_eq!(
            Sequenced::at(3, written, asks).gives_up_at(),
            Some("2026-12-06T02:46:43Z".parse().unwrap())
        );
        let no_ask = Sequenced::at(3, written, AppUpdate::ResourcesStart {});
        assert_eq!(no_ask.gives_up_at(), None);
    }

    /// A password's line names its ask as an answer does, and is told from
    /// every other line back by its text. The password is in the line a
    /// front end writes and in nothing a `Debug` prints.
    #[test]
    fn a_password_s_line_holds_the_token_of_its_ask_and_the_password_and_is_no_answer_and_no_cancel()
     {
        use secrecy::ExposeSecret;

        let token = AskToken::of([0x3c; AskToken::BYTES]);
        let line = SudoPassword::line(&token, "hunter2 \"quoted\"").unwrap();
        assert_eq!(
            line.as_str(),
            "{\"token\":\"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c\",\"action\":\"password\",\"password\":\"hunter2 \\\"quoted\\\"\"}\n"
        );
        let read = serde_json::from_str::<SudoPassword>(&line).unwrap();
        assert_eq!(read.token, token);
        assert_eq!(read.password.expose_secret(), "hunter2 \"quoted\"");
        assert!(!format!("{read:?}").contains("hunter2"), "{read:?}");
        assert!(serde_json::from_str::<AskAnswer>(&line).is_err());
        assert!(serde_json::from_str::<CancelRun>(&line).is_err());
        for no_password in [
            r#"{"action":"password","password":"x"}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"password"}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"apply","password":"x"}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"password","password":"x","x":1}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"password","password":"x","password":"y"}"#,
            r#"{"token":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c","action":"here"}"#,
            CancelRun::LINE,
        ] {
            assert!(
                serde_json::from_str::<SudoPassword>(no_password).is_err(),
                "{no_password}"
            );
        }
    }

    /// The longest line is one the worker still reads, and one byte more
    /// is refused where it would be written, by its length.
    #[test]
    fn a_password_that_makes_a_line_longer_than_a_line_can_be_is_refused_by_name() {
        let token = AskToken::of([0x3c; AskToken::BYTES]);
        let around = SudoPassword::line(&token, "").unwrap().len();
        let longest = "x".repeat(LINE_MAX - around);
        assert_eq!(
            SudoPassword::line(&token, &longest).unwrap().len(),
            LINE_MAX
        );
        let too_long = format!("{longest}x");
        let refused = SudoPassword::line(&token, &too_long).unwrap_err();
        assert_eq!(refused, PasswordTooLong { line: LINE_MAX + 1 });
        let said = refused.to_string();
        assert!(
            said.contains("4097 bytes") && said.contains("4096 at most"),
            "{said}"
        );
        assert!(!said.contains("xxxx"), "{said}");
    }

    /// Where a run stood and what stopped it, in the words a reader puts
    /// after "aborted at epoch N, ".
    #[test]
    fn an_aborted_ending_says_where_the_run_stood_and_what_stopped_it() {
        assert_eq!(AbortedAt::Probes.words(), "before its probes");
        assert_eq!(
            AbortedAt::SudoAsk.words(),
            "before its probes, at the ask for the sudo password"
        );
        assert_eq!(
            EpochAsk::Sudo.unanswered(&[]),
            "sudo asked for a password, and nobody gave it: a run waits 10 minutes at that ask \
             for a person to attach"
        );
        assert_eq!(AbortedAt::Ask.words(), "at its ask");
        assert_eq!(
            AbortedAt::Operation { index: (3, 1) }.words(),
            "before its operation 3.1"
        );
        assert_eq!(AbortedBy::No.words(), "a front end said no");
        assert_eq!(
            AbortedBy::NotAnAnswer.words(),
            "a front end wrote a line that is no answer"
        );
        assert_eq!(AbortedBy::Cancel.words(), "it was canceled");
        assert_eq!(
            AbortedBy::Signal.words(),
            "a signal told its worker to stop"
        );
    }

    /// A rejected `OperationsApplyEpochAdded` must not advance either
    /// `operations_epochs` or `operation_epoch_meta`; otherwise the parallel
    /// invariant between the two vecs drifts on the next valid event.
    #[test]
    fn non_monotonic_epoch_index_does_not_push_meta() {
        let v = AppView::default()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("op")],
            })
            .unwrap();
        assert_eq!(v.operations_epochs.len(), 1);
        assert_eq!(v.operation_epoch_meta.len(), 1);

        // Re-emit epoch_index 0 — the fold expects 1 next.
        let err = v
            .clone()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 1,
                phase: Phase::OnChange,
                operations: vec![command_op("op2")],
            })
            .unwrap_err();
        assert!(matches!(
            err,
            AppViewError::NonMonotonicEpochIndex {
                got: 0,
                expected: 1,
            }
        ));

        // Original view's parallel-vec invariant is untouched.
        assert_eq!(v.operations_epochs.len(), v.operation_epoch_meta.len());
    }

    /// `changed_count` counts only `Changed` leaves; other states (Planned,
    /// Probing, Probed, NoChange) and branches don't contribute.
    #[test]
    fn changed_count_counts_only_changed_leaves() {
        // Zero before resources arrive.
        assert_eq!(AppView::default().changed_count(), 0);

        // Zero with two Planned leaves.
        let v = app_view_with_two_leaves();
        assert_eq!(v.changed_count(), 0);

        // Move leaf 1 through to Changed; leaf 2 to NoChange. Only the
        // Changed leaf counts (one).
        let v = v
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: Some(apt_change()),
            })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/b") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/b"),
                state: file_state(),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/b"),
                change: None,
            })
            .unwrap();
        assert_eq!(v.changed_count(), 1);
    }

    /// Many-changes case: build a fresh view with three leaves, all Changed.
    /// Verifies the count scales (and that branches in the arena are
    /// ignored).
    #[test]
    fn changed_count_with_many_changes() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                resource_leaf("/a"),
                resource_leaf("/b"),
                resource_leaf("/c"),
            ],
        };
        let mut v = AppView::default()
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode { tree })
            .unwrap();
        for path in ["/a", "/b", "/c"] {
            v = v
                .update(AppUpdate::ResourceStatesNodeStart { atom: key(path) })
                .unwrap()
                .update(AppUpdate::ResourceStatesNodeComplete {
                    atom: key(path),
                    state: file_state(),
                })
                .unwrap()
                .update(AppUpdate::ResourceChangesNode {
                    atom: key(path),
                    change: Some(apt_change()),
                })
                .unwrap();
        }
        assert_eq!(v.changed_count(), 3);
    }

    /// Drive a leaf all the way to `Changed { ops: Some }` so the
    /// `ResourceApplyFailed` transition tests below can reuse a single
    /// helper.
    fn advance_to_changed_with_ops(view: AppView, path: &str) -> AppView {
        view.update(AppUpdate::ResourceStatesNodeStart { atom: key(path) })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key(path),
                state: file_state(),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key(path),
                change: Some(apt_change()),
            })
            .unwrap()
            .update(AppUpdate::OperationsNode {
                atom: key(path),
                operations: op_leaf("op"),
            })
            .unwrap()
    }

    #[test]
    fn resource_apply_failed_transitions_changed_to_failed() {
        let v = advance_to_changed_with_ops(app_view_with_two_leaves(), "/a");
        let v = v
            .update(AppUpdate::ResourceApplyFailed {
                atom: key("/a"),
                error: "boom".into(),
            })
            .unwrap();
        match leaf_state(&v, 1) {
            LeafState::Failed { error, .. } => assert_eq!(error, "boom"),
            other => panic!("expected Failed, got {other:?}"),
        }
        // Failed leaves should keep counting toward "atoms with a change"
        // because they had a non-empty diff the apply attempted to land.
        assert_eq!(v.changed_count(), 1);
    }

    #[test]
    fn resource_apply_failed_rejected_before_ops_assigned() {
        // Changed { ops: None }: ops subtree event hasn't arrived for this
        // leaf, so the producer would never legitimately ship a failure for
        // an op we never announced. Reject loudly.
        let v = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: Some(apt_change()),
            })
            .unwrap();
        let err = v
            .update(AppUpdate::ResourceApplyFailed {
                atom: key("/a"),
                error: "boom".into(),
            })
            .unwrap_err();
        assert!(
            matches!(
                err,
                AppViewError::InvalidLeafTransition {
                    state: "Changed { ops: None }",
                    ..
                }
            ),
            "got {err:?}"
        );
    }

    #[test]
    fn resource_apply_failed_rejected_on_no_change_leaf() {
        let v = app_view_with_two_leaves()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a"),
                state: file_state(),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a"),
                change: None,
            })
            .unwrap();
        let err = v
            .update(AppUpdate::ResourceApplyFailed {
                atom: key("/a"),
                error: "boom".into(),
            })
            .unwrap_err();
        assert!(
            matches!(
                err,
                AppViewError::InvalidLeafTransition {
                    state: "NoChange",
                    ..
                }
            ),
            "got {err:?}"
        );
    }

    #[test]
    fn resource_apply_failed_is_terminal() {
        // Re-emission of the same event on a Failed leaf is rejected; once
        // failed, the producer must not transition it back. Guards against
        // protocol-level double-fires that would otherwise silently overwrite
        // the recorded error.
        let v = advance_to_changed_with_ops(app_view_with_two_leaves(), "/a");
        let v = v
            .update(AppUpdate::ResourceApplyFailed {
                atom: key("/a"),
                error: "first".into(),
            })
            .unwrap();
        let err = v
            .update(AppUpdate::ResourceApplyFailed {
                atom: key("/a"),
                error: "second".into(),
            })
            .unwrap_err();
        assert!(
            matches!(
                err,
                AppViewError::InvalidLeafTransition {
                    state: "Failed",
                    ..
                }
            ),
            "got {err:?}"
        );
    }

    /// The base64 adapter must round-trip arbitrary bytes verbatim - ANSI
    /// escape sequences in particular, since the whole point of swapping
    /// the wire from `String` to `Vec<u8>` was to preserve them.
    #[test]
    fn stdout_payload_round_trips_ansi_bytes() {
        let original = b"\x1b[31mred\x1b[0m \x07\xff\x00 done".to_vec();
        let update = AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: original.clone(),
        };
        let line = serde_json::to_string(&update).unwrap();
        let decoded: AppUpdate = serde_json::from_str(&line).unwrap();
        match decoded {
            AppUpdate::OperationApplyStdout { stdout, .. } => assert_eq!(stdout, original),
            other => panic!("expected stdout variant, got {other:?}"),
        }
    }

    /// Folding `OperationApplyStdout`/`Stderr` validates the slot index,
    /// but does not retain the bytes on the view (consumers stream them).
    #[test]
    fn stdout_event_validates_its_slot() {
        let v = app_view_with_two_leaves()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("op-a")],
            })
            .unwrap()
            .update(AppUpdate::OperationApplyStdout {
                index: (0, 0),
                stdout: b"hello".to_vec(),
            })
            .unwrap();
        // An event targeting a slot that doesn't exist is rejected.
        let err = v
            .update(AppUpdate::OperationApplyStderr {
                index: (5, 5),
                stderr: b"x".to_vec(),
            })
            .unwrap_err();
        assert!(matches!(err, AppViewError::OperationIndexOutOfBounds(5, 5)));
    }

    /// What a reader makes of an output the stream holds a part of. Each
    /// of the two events reads from its line as the worker writes it, and
    /// the fold takes each for an operation it knows, and refuses it for
    /// one it does not, as it does a chunk.
    #[test]
    fn a_reader_takes_the_word_of_a_cut_and_of_what_was_left_out_for_an_operation_it_knows() {
        let line = |seq: u64, event: &str| {
            format!(r#"{{"seq":{seq},"at":"2026-12-06T02:36:43.500Z","event":{event}}}"#)
        };
        let mut reader = StreamReader::new();
        let mut read = |line: String| {
            reader
                .read(line.as_bytes())
                .expect("a line the reader takes")
                .expect("an event")
                .event
        };
        read(line(
            0,
            &format!(r#"{{"StreamVersion":{{"version":{STREAM_VERSION}}}}}"#),
        ));
        let cut = read(line(
            1,
            r#"{"OperationApplyOutputCut":{"index":[0,0],"stream":"Stdout"}}"#,
        ));
        let left_out = read(line(
            2,
            r#"{"OperationApplyOutputLeftOut":{"index":[0,0],"stream":"Stderr","chunks":209,"bytes":1712128}}"#,
        ));
        assert!(matches!(
            cut,
            AppUpdate::OperationApplyOutputCut {
                index: (0, 0),
                stream: OutputStream::Stdout
            }
        ));
        assert!(matches!(
            left_out,
            AppUpdate::OperationApplyOutputLeftOut {
                index: (0, 0),
                stream: OutputStream::Stderr,
                chunks: 209,
                bytes: 1_712_128
            }
        ));

        let view = app_view_with_two_leaves()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("op-a")],
            })
            .unwrap()
            .update(cut)
            .unwrap()
            .update(left_out)
            .unwrap();
        let unknown = |event: AppUpdate| view.clone().update(event).unwrap_err();
        assert!(matches!(
            unknown(AppUpdate::OperationApplyOutputCut {
                index: (0, 1),
                stream: OutputStream::Stdout
            }),
            AppViewError::OperationIndexOutOfBounds(0, 1)
        ));
        assert!(matches!(
            unknown(AppUpdate::OperationApplyOutputLeftOut {
                index: (5, 5),
                stream: OutputStream::Stdout,
                chunks: 0,
                bytes: 0
            }),
            AppViewError::OperationIndexOutOfBounds(5, 5)
        ));
    }
}
