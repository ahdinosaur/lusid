//! A change set: what a plan, or the part of one a selection covers, would
//! change on a machine, as a preview found it.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use lusid_operation::{Left, Operation};
use lusid_plan::{Atom, PlanPath, SelectionName};
use lusid_resource::{AtomKey, ChangeKind, ResourceChange, ResourceChangeTrait};

use crate::{RunName, Side};

/// What a plan would change on a machine: for every atom it covers whether
/// the atom would change, or that the preview could not know, every
/// `on_change` handler that would fire, and every thing lusid made that an
/// apply would remove. A preview ends by sending one, as
/// [`AppUpdate::ChangeSet`](crate::AppUpdate).
///
/// A change set covers the whole plan, or the part of it a selection
/// covers: the atoms the selection's names name, and every atom those
/// require. It holds the names, and no answer for an atom that is left
/// out. An answer says which its atom is: named, or pulled in.
///
/// A change set is a value with a digest. The digest is a pure function of
/// what the change set holds: two previews that found the same give one
/// digest, and it differs where the selection differs, the answer of any
/// atom, a handler, or a removal. So a digest names one change set, and an
/// approval can name the digest.
///
/// A change set of a run that was told a side holds the side, and
/// answers for no atom of the other. One of a run told none holds no
/// `side`.
///
/// The digest is the SHA-256 of the change set's `side`, where it holds
/// one, and its `selection`, `answers`,
/// `handlers` and `removals`, written as one JSON object with no space in
/// it, the names in their order, every key before every path, the answers
/// in the order of their keys, the handlers in the order of their items'
/// paths and the removals in the order of their keys. It is written
/// `sha256:` and 64 hex digits.
///
/// A change set that is read has its digest checked: one whose digest is
/// not that of what it holds does not read
/// ([`ChangeSetError::DigestMismatch`]). So the digest of a `ChangeSet` is
/// always its content's.
///
/// On the wire:
///
/// ```json
/// {"digest":"sha256:9f2c...","selection":[],"answers":[...],"handlers":[...],"removals":[...]}
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "Stated")]
pub struct ChangeSet {
    digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    side: Option<Side>,
    selection: Vec<SelectionName>,
    answers: Vec<AtomAnswer>,
    handlers: Vec<FiredHandler>,
    removals: Vec<RemovedChange>,
}

/// The removal of one thing lusid made that the plan stopped naming, as a
/// preview found it: the thing is there, as lusid wrote it, and an apply
/// would remove it.
///
/// Its key is of no atom of the plan, so it is an entry of its own and no
/// answer. A preview reads it off the machine's managed set and probes
/// the thing. One it finds already gone, or there and not as lusid wrote
/// it, is no entry here: an apply only drops that key from the set. A
/// removal is made before the plan's first probe, so it is never a
/// prediction, and every answer of a change set that holds one follows a
/// change.
///
/// On the wire:
///
/// ```json
/// {"key":"file:/etc/old.conf","paths":["web/old"],"resource_type":"file","kind":"Removed","change":{"File":{"Remove":{"path":"/etc/old.conf"}}}}
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemovedChange {
    /// What the thing is on the machine.
    pub key: AtomKey,

    /// The path of each plan item that declared it, as the apply that
    /// last applied it read the plan and the set recorded them.
    pub paths: Vec<PlanPath>,

    /// The thing's resource type, the type of the key, given apart as an
    /// answer's is.
    pub resource_type: String,

    /// The headline of the change that removes the thing.
    pub kind: ChangeKind,

    /// The change itself: that of the type's undo, the atom that wants
    /// the thing gone, read against what the preview found there.
    pub change: ResourceChange,
}

impl RemovedChange {
    /// The removal of the thing of `key`, declared at `paths`, by `change`.
    pub fn new(key: AtomKey, paths: Vec<PlanPath>, change: ResourceChange) -> Self {
        Self {
            resource_type: key.resource_type().to_string(),
            key,
            paths,
            kind: change.kind(),
            change,
        }
    }
}

/// What a preview found for one atom.
///
/// On the wire:
///
/// ```json
/// {"atom":"file:/etc/motd","paths":["web/motd"],"resource_type":"file","follows_a_change":false,"pulled_in":false,"answer":{"Change":{"kind":"Added","change":{...}}},"left_offline":null}
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AtomAnswer {
    /// The atom's key.
    pub atom: AtomKey,

    /// The path of each plan item that declares the atom, as the tree of
    /// atoms holds them.
    pub paths: Vec<PlanPath>,

    /// The atom's resource type, as a plan names it after `@resource/`. It
    /// is the type of the key, given apart so that a reader need not take
    /// a key to pieces.
    pub resource_type: String,

    /// Whether an apply would probe this atom after it has made a change:
    /// the atom is in a later resource epoch than an atom that would
    /// change. A preview probed it before that change, so the answer is a
    /// prediction that the earlier change may alter, in either direction.
    /// It is true of every atom of such an epoch, whether or not the atom
    /// requires what would change. Where this is `false` the answer is what
    /// an apply would find, on a machine nothing else has moved.
    pub follows_a_change: bool,

    /// Whether the atom is covered only because an atom the selection
    /// names requires it, directly or through other atoms. `false` for an
    /// atom a name of the selection names, and for every atom of a change
    /// set of the whole plan.
    pub pulled_in: bool,

    /// Whether the atom would change, and how, or that the preview could
    /// not know.
    pub answer: Answer,

    /// What the atom wants that an apply would leave: where the preview
    /// was told its machine is not booted, a unit wanted running, which
    /// nothing can start there, and on any machine the packages an
    /// upgrade item leaves where they are. It stands beside the answer,
    /// which says nothing of that part: an atom with no change and
    /// something left is not as the plan wants it. `None` for an atom
    /// of which nothing is left. An apply held to the change set is
    /// held to the packages it names.
    pub left_offline: Option<Left>,
}

/// Whether an atom would change, or that a preview could not know.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Answer {
    /// The atom is as the plan wants it.
    NoChange {},

    /// The atom would change. `kind` is the change's headline, and
    /// `change` the change itself, the value a diff is drawn from. A
    /// secret's content is redacted in it, as it is in every change.
    Change {
        kind: ChangeKind,
        change: ResourceChange,
    },

    /// Nothing says whether the atom would change, and what it requires
    /// is still to be applied or could not be probed. It is one of two
    /// things. The atom cannot be probed until something it requires is
    /// there, such as a program its probe starts, and what it requires
    /// is still to be applied. Or an atom it requires, directly or
    /// through other atoms, has a probe that failed, and the atom was
    /// not probed. It has no kind and no change, and an apply probes the
    /// atom in its epoch, once what it requires has been applied.
    ///
    /// `waits_on` names what the atom waits on, in the order of the
    /// keys: the nearest atoms it requires that would change, are
    /// unknown themselves or have a probe that failed. An atom that
    /// would not change is passed through and not named, and an atom
    /// that is named says what it waits on itself. A preview makes none
    /// that is empty.
    ///
    /// An atom whose probe can answer, behind no failed probe, is never
    /// unknown: its change is predicted, and marked `follows_a_change`
    /// where it rests on an earlier one.
    Unknown { waits_on: Vec<AtomKey> },

    /// The atom's probe failed, so nothing says whether the atom would
    /// change. `error` is the failure's message, as the stream gives a
    /// failed probe's, with every secret the run holds redacted. The
    /// preview went on past it, and ended as failed with the kind
    /// `Probes`. No apply is held to a change set that holds one: the
    /// worker refuses it before any probe.
    Failed { error: String },
}

/// A plan item's `on_change` handlers that would fire: an atom the item
/// declares would change, or an apply before left them owed.
///
/// On the wire, and below it handlers that are owed:
///
/// ```json
/// {"item":"web/conf","atoms":["file:/etc/nginx/nginx.conf"],"operations":[{"Command":{...}},{"Systemd":{...}}],"left_offline":[{"Systemd":{...}}]}
/// {"item":"web/conf","atoms":["file:/etc/nginx/nginx.conf"],"operations":[{"Command":{...}}],"left_offline":[],"owed":"20261206-023643-123-apply"}
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FiredHandler {
    /// The path of the plan item whose `on_change` this is.
    pub item: PlanPath,

    /// The keys of the atoms whose change would fire it, in the order of
    /// the keys. For handlers that are `owed`, the atoms they run for.
    pub atoms: Vec<AtomKey>,

    /// The item's `on_change` operations, as the plan declares them. An
    /// apply may run fewer: equal operations of handlers that fire in one
    /// epoch run once, and it starts none of those in `left_offline`.
    pub operations: Vec<Operation>,

    /// Those of `operations` that are nothing to do, where the run was
    /// told its machine is not booted: each acts on what is running, as a
    /// unit's restart does, and nothing runs there. An apply starts none
    /// of them. Empty on a machine that is booted.
    pub left_offline: Vec<Operation>,

    /// The run that left these handlers owed, where the run that shows
    /// them was handed them as owed: an apply that carried them in, in
    /// its ask, or a preview, in its change set. They fire whether or not
    /// an atom of the item changes now, and `atoms` are then those the
    /// handlers run for, the item's atoms that changed, or each the run
    /// covers where none did. `None` for handlers that a change of this
    /// run fires alone, and a line with no such field names none.
    ///
    /// In a change set it is the mark of handlers that are owed, and the
    /// digest covers it. An apply held to the change set fires them where
    /// they are owed still, whichever atoms changed, and fires nothing
    /// for the mark where a run in between settled them. An apply held to
    /// a change set with no such mark leaves what is owed as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owed: Option<RunName>,
}

impl FiredHandler {
    /// The operations an apply would start: those of `operations` that
    /// are not in `left_offline`, in the plan's order.
    pub fn runs(&self) -> impl Iterator<Item = &Operation> {
        self.operations.iter().filter(|operation| {
            !self
                .left_offline
                .iter()
                .any(|left| written_alike(left, *operation))
        })
    }
}

/// Why a change set does not read.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ChangeSetError {
    /// The digest the change set states is not that of what it holds: it
    /// was changed after it was made, or cut short. Take the change set
    /// again from a preview.
    #[error("the change set states the digest {stated}, and what it holds has the digest {found}")]
    DigestMismatch { stated: String, found: String },

    /// The change set answers twice for one atom. A key names one atom, so
    /// no preview makes such a change set. Take it again from a preview.
    #[error("the change set answers twice for the atom {atom}")]
    RepeatedAtom { atom: AtomKey },

    /// The change set holds two entries for one item's handlers. A path
    /// names one item, so no preview makes such a change set. Take it
    /// again from a preview.
    #[error("the change set holds the handlers of the item {item} twice")]
    RepeatedItem { item: PlanPath },

    /// The change set removes one thing twice. A key names one thing, so
    /// no preview makes such a change set. Take it again from a preview.
    #[error("the change set removes {key} twice")]
    RepeatedRemoval { key: AtomKey },

    /// The change set answers for an atom and removes the thing of the
    /// same key. A removed thing is one the plan stopped naming, so no
    /// preview makes such a change set. Take it again from a preview.
    #[error("the change set answers for the atom {key} and removes it too")]
    AnsweredAndRemoved { key: AtomKey },
}

/// A change set as it is written, before its digest is checked.
#[derive(Deserialize)]
struct Stated {
    digest: String,
    #[serde(default)]
    side: Option<Side>,
    selection: Vec<SelectionName>,
    answers: Vec<AtomAnswer>,
    handlers: Vec<FiredHandler>,
    removals: Vec<RemovedChange>,
}

impl TryFrom<Stated> for ChangeSet {
    type Error = ChangeSetError;

    fn try_from(stated: Stated) -> Result<Self, Self::Error> {
        let (selection, answers, handlers) =
            in_order(stated.selection, stated.answers, stated.handlers);
        let removals = removals_in_order(stated.removals);
        if let Some(error) = repeated(&answers, &handlers, &removals) {
            return Err(error);
        }
        let side = stated.side;
        let digest = digest_of(side, &selection, &answers, &handlers, &removals);
        if digest == stated.digest {
            Ok(Self {
                digest,
                side,
                selection,
                answers,
                handlers,
                removals,
            })
        } else {
            Err(ChangeSetError::DigestMismatch {
                stated: stated.digest,
                found: digest,
            })
        }
    }
}

impl ChangeSet {
    /// The change set of a whole plan, of these answers and handlers, in
    /// whatever order they are given.
    pub fn new(answers: Vec<AtomAnswer>, handlers: Vec<FiredHandler>) -> Self {
        Self::of_selection(Vec::new(), answers, handlers)
    }

    /// The change set of the part of a plan that `selection` covers, of
    /// these answers and handlers, in whatever order each is given. With
    /// no name it is the change set of the whole plan. It holds no
    /// removal: [`ChangeSet::with_removals`] gives it those.
    pub fn of_selection(
        selection: Vec<SelectionName>,
        answers: Vec<AtomAnswer>,
        handlers: Vec<FiredHandler>,
    ) -> Self {
        let (selection, answers, handlers) = in_order(selection, answers, handlers);
        debug_assert_eq!(
            repeated(&answers, &handlers, &[]),
            None,
            "a key names one atom and a path one item, so a preview holds each once",
        );
        debug_assert!(
            !selection.is_empty() || answers.iter().all(|answer| !answer.pulled_in),
            "a change set of the whole plan pulls no atom in",
        );
        Self {
            digest: digest_of(None, &selection, &answers, &handlers, &[]),
            side: None,
            selection,
            answers,
            handlers,
            removals: Vec::new(),
        }
    }

    /// This change set with `removals` as the things an apply of it
    /// would remove, in whatever order they are given, and the digest of
    /// the whole. With a selection, a caller gives only the removals of
    /// keys the set recorded under it.
    pub fn with_removals(self, removals: Vec<RemovedChange>) -> Self {
        let removals = removals_in_order(removals);
        debug_assert_eq!(
            repeated(&self.answers, &self.handlers, &removals),
            None,
            "a key names one thing, which a preview removes once and answers for never",
        );
        Self {
            digest: digest_of(
                self.side,
                &self.selection,
                &self.answers,
                &self.handlers,
                &removals,
            ),
            removals,
            ..self
        }
    }

    /// This change set as that of a run told `side`, and the digest of
    /// the whole. With `None`, the run was told no side and the change
    /// set is as it was.
    pub fn of_side(self, side: Option<Side>) -> Self {
        Self {
            digest: digest_of(
                side,
                &self.selection,
                &self.answers,
                &self.handlers,
                &self.removals,
            ),
            side,
            ..self
        }
    }

    /// The side the change set's run was told, and `None` for a run told
    /// none, which applies both.
    pub fn side(&self) -> Option<Side> {
        self.side
    }

    /// The digest of what the change set holds, as `sha256:` and 64 hex
    /// digits.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The names of the selection the change set covers, in their own
    /// order, each once. Empty for a change set of the whole plan.
    pub fn selection(&self) -> &[SelectionName] {
        &self.selection
    }

    /// The answer for every atom the change set covers, in the order of
    /// the keys: every atom of the plan, or with a selection each atom it
    /// names and each that was pulled in.
    pub fn answers(&self) -> &[AtomAnswer] {
        &self.answers
    }

    /// The answer for the atom `atom` names. `None` for an atom the change
    /// set does not cover: with a selection, one that is left out.
    pub fn answer(&self, atom: &AtomKey) -> Option<&AtomAnswer> {
        // The answers are in the order of their keys.
        let answers = &self.answers;
        let at = answers.binary_search_by(|answer| answer.atom.cmp(atom));
        at.ok().map(|at| &answers[at])
    }

    /// The handlers that would fire, in the order of their items' paths.
    pub fn handlers(&self) -> &[FiredHandler] {
        &self.handlers
    }

    /// The things lusid made that an apply would remove, in the order of
    /// their keys. An apply makes them in another order, a thing before
    /// what it required, which its managed set gives.
    pub fn removals(&self) -> &[RemovedChange] {
        &self.removals
    }

    /// How many atoms the change set says would change.
    pub fn count_changes(&self) -> usize {
        let answers = self.answers.iter();
        answers.filter(|answer| answer.is_change()).count()
    }

    /// How many atoms the change set is unknown for.
    pub fn count_unknown(&self) -> usize {
        let answers = self.answers.iter();
        answers.filter(|answer| answer.is_unknown()).count()
    }

    /// How many atoms the change set holds a failed probe for.
    pub fn count_failed(&self) -> usize {
        let answers = self.answers.iter();
        answers.filter(|answer| answer.is_failed()).count()
    }
}

impl AtomAnswer {
    /// The answer for `atom`: `change` is what its probe and its diff
    /// found, `None` for an atom that is as the plan wants it. The atom
    /// is not marked as pulled in.
    pub fn new(atom: &Atom, follows_a_change: bool, change: Option<ResourceChange>) -> Self {
        Self {
            left_offline: None,
            atom: atom.key.clone(),
            paths: atom.paths.clone(),
            resource_type: atom.key.resource_type().to_string(),
            follows_a_change,
            pulled_in: false,
            answer: match change {
                None => Answer::NoChange {},
                Some(change) => Answer::Change {
                    kind: change.kind(),
                    change,
                },
            },
        }
    }

    /// The answer for `atom` where nothing says whether it would change
    /// until `waits_on` are applied or probed: unknown.
    pub fn unknown(atom: &Atom, follows_a_change: bool, waits_on: Vec<AtomKey>) -> Self {
        Self {
            answer: Answer::Unknown { waits_on },
            ..Self::new(atom, follows_a_change, None)
        }
    }

    /// The answer for `atom` where its probe failed with `error`, the
    /// failure's message as the stream gives it.
    pub fn failed(atom: &Atom, follows_a_change: bool, error: String) -> Self {
        Self {
            answer: Answer::Failed { error },
            ..Self::new(atom, follows_a_change, None)
        }
    }

    /// Whether the atom would change.
    pub fn is_change(&self) -> bool {
        matches!(self.answer, Answer::Change { .. })
    }

    /// Whether the preview could not know if the atom would change.
    pub fn is_unknown(&self) -> bool {
        matches!(self.answer, Answer::Unknown { .. })
    }

    /// Whether the atom's probe failed.
    pub fn is_failed(&self) -> bool {
        matches!(self.answer, Answer::Failed { .. })
    }
}

/// What differs between two change sets, the first and the second: each
/// atom the two answer differently for or that only one of them covers,
/// and the same for the handlers and for the removals. Two change sets
/// that say the same differ in nothing.
///
/// It is what a front end shows of a preview made after an apply stopped:
/// the fresh change set, read against the one that was approved.
///
/// - Two answers are the same where their `answer` is
///   [written alike](written_alike): no change, unknown and waiting on
///   the same atoms, a probe that failed with the same message, or the
///   same change to the last field, as an apply held to a change set
///   compares them, and where the same is left of the atom. Such an
///   apply compares the packages an upgrade leaves, and nothing else of
///   it: what a machine that is not booted leaves is read off the atom
///   alone.
///   The bytes a file's write replaces are compared here always: an
///   apply alone leaves them out, of a predicted write that something
///   the run does first can have written.
/// - Two entries of handlers are the same where they are written alike:
///   the same operations, run or left offline, for the changes of the
///   same atoms.
/// - Two removals are the same where their `change` is written alike,
///   as such an apply compares them. Where the set recorded the thing is
///   not compared.
/// - What stands beside an answer is not compared: its marks,
///   `follows_a_change` and `pulled_in`, and the atom's paths. Nor are the
///   names of the two selections. Those say how an answer was come by,
///   and not what an apply would do. So two change sets of different
///   digests may differ in nothing here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeSetDiff {
    /// The atoms that differ, in the order of their keys.
    pub atoms: Vec<AtomDiff>,

    /// The items whose handlers differ, in the order of their paths.
    pub handlers: Vec<HandlerDiff>,

    /// The things whose removal differs, in the order of their keys.
    pub removals: Vec<RemovalDiff>,
}

/// A thing two change sets differ in the removal of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalDiff {
    /// The thing's key, which is of no atom of either plan.
    pub key: AtomKey,

    /// How the two differ in it.
    pub differs: Differs,
}

/// An atom two change sets differ in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomDiff {
    /// The atom's key.
    pub atom: AtomKey,

    /// How the two differ in it.
    pub differs: Differs,
}

/// A plan item whose handlers two change sets differ in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandlerDiff {
    /// The path of the item whose `on_change` it is.
    pub item: PlanPath,

    /// How the two differ in it.
    pub differs: Differs,
}

/// How two change sets differ in one atom, or in one item's handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Differs {
    /// Both hold it, and say otherwise of it: another answer for the
    /// atom, or handlers that fire for other atoms or with other
    /// operations.
    Changed,

    /// Only the first holds it: the second has no answer for the atom,
    /// the item's handlers would not fire in it, or it removes no such
    /// thing.
    OnlyFirst,

    /// Only the second holds it.
    OnlySecond,
}

impl ChangeSetDiff {
    /// What differs between `first` and `second`.
    pub fn between(first: &ChangeSet, second: &ChangeSet) -> Self {
        let atoms = differing(
            first.answers(),
            second.answers(),
            |answer| &answer.atom,
            |one, other| {
                written_alike(&one.answer, &other.answer) && one.left_offline == other.left_offline
            },
        );
        let handlers = differing(
            first.handlers(),
            second.handlers(),
            |fired| &fired.item,
            written_alike,
        );
        let removals = differing(
            first.removals(),
            second.removals(),
            |removed| &removed.key,
            |one, other| written_alike(&one.change, &other.change),
        );
        Self {
            removals: removals
                .into_iter()
                .map(|(key, differs)| RemovalDiff { key, differs })
                .collect(),
            atoms: atoms
                .into_iter()
                .map(|(atom, differs)| AtomDiff { atom, differs })
                .collect(),
            handlers: handlers
                .into_iter()
                .map(|(item, differs)| HandlerDiff { item, differs })
                .collect(),
        }
    }

    /// Whether the two change sets differ in nothing.
    pub fn is_empty(&self) -> bool {
        self.atoms.is_empty() && self.handlers.is_empty() && self.removals.is_empty()
    }
}

/// The names of the entries that `first` and `second` differ in, in the
/// order of the names. Each list holds a name once, in that order, as a
/// change set's lists do.
fn differing<T, Name: Ord + Clone>(
    first: &[T],
    second: &[T],
    name: impl Fn(&T) -> &Name,
    alike: impl Fn(&T, &T) -> bool,
) -> Vec<(Name, Differs)> {
    let in_order = |list: &[T]| list.windows(2).all(|pair| name(&pair[0]) < name(&pair[1]));
    debug_assert!(
        in_order(first) && in_order(second),
        "a change set holds each name once, in the order of the names",
    );
    let (mut first, mut second) = (first.iter().peekable(), second.iter().peekable());
    let mut differing = Vec::new();
    loop {
        let order = match (first.peek(), second.peek()) {
            (None, None) => return differing,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(one), Some(other)) => name(one).cmp(name(other)),
        };
        match order {
            Ordering::Less => {
                let only = first.next().expect("the first list holds an entry");
                differing.push((name(only).clone(), Differs::OnlyFirst));
            }
            Ordering::Greater => {
                let only = second.next().expect("the second list holds an entry");
                differing.push((name(only).clone(), Differs::OnlySecond));
            }
            Ordering::Equal => {
                let one = first.next().expect("the first list holds an entry");
                let other = second.next().expect("the second list holds an entry");
                if !alike(one, other) {
                    differing.push((name(one).clone(), Differs::Changed));
                }
            }
        }
    }
}

/// Whether two values are written the same on the wire. A value that
/// cannot be written is like no other.
///
/// It is what makes two changes the same change: a change set's digest is
/// computed over what is written, so a change that is written as the
/// approved one is one the person who approved it could have read, to the
/// last field.
pub fn written_alike<T: Serialize + ?Sized>(one: &T, other: &T) -> bool {
    match (serde_json::to_value(one), serde_json::to_value(other)) {
        (Ok(one), Ok(other)) => one == other,
        _ => false,
    }
}

/// The names in their order, every key before every path, each once, the
/// answers in the order of their keys, and the handlers in the order of
/// their items' paths.
fn in_order(
    mut selection: Vec<SelectionName>,
    mut answers: Vec<AtomAnswer>,
    mut handlers: Vec<FiredHandler>,
) -> (Vec<SelectionName>, Vec<AtomAnswer>, Vec<FiredHandler>) {
    selection.sort();
    selection.dedup();
    answers.sort_by(|a, b| a.atom.cmp(&b.atom));
    handlers.sort_by(|a, b| a.item.cmp(&b.item));
    (selection, answers, handlers)
}

/// The removals in the order of their keys.
fn removals_in_order(mut removals: Vec<RemovedChange>) -> Vec<RemovedChange> {
    removals.sort_by(|a, b| a.key.cmp(&b.key));
    removals
}

/// The first atom with two answers, the first item with two entries, the
/// first thing removed twice, or the first key that is answered for and
/// removed, in lists that are in order.
fn repeated(
    answers: &[AtomAnswer],
    handlers: &[FiredHandler],
    removals: &[RemovedChange],
) -> Option<ChangeSetError> {
    if let Some(pair) = answers.windows(2).find(|pair| pair[0].atom == pair[1].atom) {
        return Some(ChangeSetError::RepeatedAtom {
            atom: pair[0].atom.clone(),
        });
    }
    let mut items = handlers.windows(2);
    if let Some(pair) = items.find(|pair| pair[0].item == pair[1].item) {
        return Some(ChangeSetError::RepeatedItem {
            item: pair[0].item.clone(),
        });
    }
    let mut keys = removals.windows(2);
    if let Some(pair) = keys.find(|pair| pair[0].key == pair[1].key) {
        return Some(ChangeSetError::RepeatedRemoval {
            key: pair[0].key.clone(),
        });
    }
    let answered = |key: &AtomKey| {
        let at = answers.binary_search_by(|answer| answer.atom.cmp(key));
        at.is_ok()
    };
    let both = removals.iter().find(|removed| answered(&removed.key))?;
    Some(ChangeSetError::AnsweredAndRemoved {
        key: both.key.clone(),
    })
}

/// The digest of a change set that holds `side`, `selection`, `answers`,
/// `handlers` and `removals`, each in its order. A change set of no side
/// has the digest of one that holds no such key.
fn digest_of(
    side: Option<Side>,
    selection: &[SelectionName],
    answers: &[AtomAnswer],
    handlers: &[FiredHandler],
    removals: &[RemovedChange],
) -> String {
    #[derive(Serialize)]
    struct Content<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        side: Option<Side>,
        selection: &'a [SelectionName],
        answers: &'a [AtomAnswer],
        handlers: &'a [FiredHandler],
        removals: &'a [RemovedChange],
    }

    // Every type in a change set goes on the wire in an event of its own
    // too, so each is one that JSON can hold.
    let content = serde_json::to_vec(&Content {
        side,
        selection,
        answers,
        handlers,
        removals,
    })
    .expect("what a change set holds is written as JSON");
    let hex: String = Sha256::digest(&content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use lusid_operation::operations::command::{CommandExecutor, CommandOperation};
    use lusid_operation::operations::file::{FilePath, FileSource};
    use lusid_resource::Resource;
    use lusid_resource::file::{Content, FileChange, FileResource};

    use super::*;

    fn atom(path: &str, item: &str) -> Atom {
        let resource = Resource::File(FileResource::Present {
            mode: None,
            owner: Default::default(),
            path: FilePath::new(path),
            sudo: false,
        });
        Atom::of(resource, item.parse().expect("the test's path is one"))
    }

    /// A write of `after` to the file at `path`, which is not there yet.
    fn write(path: &str, after: Content) -> ResourceChange {
        ResourceChange::File(FileChange::Write {
            mode: None,
            owner: Default::default(),
            path: FilePath::new(path),
            source: FileSource::Contents(Vec::new()),
            before: None,
            after,
            sudo: false,
        })
    }

    fn stands(path: &str, item: &str) -> AtomAnswer {
        AtomAnswer::new(&atom(path, item), false, None)
    }

    fn changes(path: &str, item: &str, content: &[u8]) -> AtomAnswer {
        let change = write(path, Content::Bytes(content.to_vec()));
        AtomAnswer::new(&atom(path, item), true, Some(change))
    }

    /// An answer for an atom that stands, and that was pulled in.
    fn pulled_in(path: &str, item: &str) -> AtomAnswer {
        AtomAnswer {
            pulled_in: true,
            ..stands(path, item)
        }
    }

    /// The removal of the file at `path`, which `item` declared, as a
    /// preview found it. `sudo` is a field of the change, to edit.
    fn removes(path: &str, item: &str, sudo: bool) -> RemovedChange {
        let change = ResourceChange::File(FileChange::Remove {
            path: FilePath::new(path),
            sudo,
        });
        let paths = vec![item.parse().expect("the test's path is one")];
        RemovedChange::new(AtomKey::new("file", path), paths, change)
    }

    fn names(names: &[&str]) -> Vec<SelectionName> {
        names
            .iter()
            .map(|name| name.parse().expect("the test's name is one"))
            .collect()
    }

    fn reload(item: &str, atoms: &[&str]) -> FiredHandler {
        FiredHandler {
            item: item.parse().expect("the test's path is one"),
            atoms: atoms
                .iter()
                .map(|key| key.parse().expect("the test's key is one"))
                .collect(),
            operations: vec![Operation::Command(CommandOperation {
                command: "reload".into(),
                executor: CommandExecutor::Shell,
                sudo: false,
            })],
            left_offline: vec![],
            owed: None,
        }
    }

    #[test]
    fn a_change_set_goes_on_the_wire_as_its_digest_its_selection_its_answers_and_its_handlers() {
        let change_set = ChangeSet::new(
            vec![changes("/etc/b", "web/b", b"new"), stands("/etc/a", "a")],
            vec![reload("web/b", &["file:/etc/b"])],
        );

        let wire = serde_json::to_value(&change_set).expect("a change set encodes");

        let digest = wire["digest"].as_str().expect("the digest is a string");
        let hex = digest.strip_prefix("sha256:").expect("the digest's form");
        assert_eq!(hex.len(), 64, "{digest}");
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()), "{digest}");
        // A change set of the whole plan holds no name.
        assert_eq!(wire["selection"], json!([]));
        // The answers stand in the order of their keys, whatever order
        // they were found in.
        assert_eq!(
            wire["answers"][0],
            json!({
                "atom": "file:/etc/a",
                "paths": ["a"],
                "resource_type": "file",
                "follows_a_change": false,
                "pulled_in": false,
                "answer": { "NoChange": {} },
                "left_offline": null,
            })
        );
        let changed = &wire["answers"][1];
        assert_eq!(changed["atom"], "file:/etc/b");
        assert_eq!(changed["paths"], json!(["web/b"]));
        assert_eq!(changed["follows_a_change"], true);
        assert_eq!(changed["answer"]["Change"]["kind"], "Added");
        assert!(changed["answer"]["Change"]["change"]["File"]["Write"].is_object());
        assert_eq!(
            wire["handlers"],
            json!([{
                "item": "web/b",
                "atoms": ["file:/etc/b"],
                "operations": [{ "Command": { "command": "reload", "executor": "shell" } }],
                "left_offline": [],
            }])
        );

        assert_eq!(wire["removals"], json!([]));

        let read: ChangeSet = serde_json::from_value(wire).expect("a change set decodes");
        assert_eq!(read.digest(), change_set.digest());
    }

    /// Each digest here was computed apart, by `sha256sum` over the text
    /// beside it.
    #[test]
    fn the_digest_is_the_sha_256_of_the_selection_the_answers_the_handlers_and_the_removals_as_json()
     {
        // {"selection":[],"answers":[],"handlers":[],"removals":[]}
        assert_eq!(
            ChangeSet::new(vec![], vec![]).digest(),
            "sha256:69b80d527cd64680a18dca6bc187dd92f236758a2acd6d99cf896f72818a8b79"
        );
        // {"selection":[],"answers":[{"atom":"file:/etc/a","paths":["a"],"resource_type":"file","follows_a_change":false,"pulled_in":false,"answer":{"NoChange":{}},"left_offline":null}],"handlers":[],"removals":[]}
        assert_eq!(
            ChangeSet::new(vec![stands("/etc/a", "a")], vec![]).digest(),
            "sha256:47e0fa389309b4e5d0c129f1a7be1de1111fa627bb61bfe7089965b0a635c04d"
        );
        // {"selection":["web"],"answers":[{"atom":"file:/etc/a","paths":["a"],"resource_type":"file","follows_a_change":false,"pulled_in":true,"answer":{"NoChange":{}},"left_offline":null}],"handlers":[],"removals":[]}
        assert_eq!(
            ChangeSet::of_selection(names(&["web"]), vec![pulled_in("/etc/a", "a")], vec![])
                .digest(),
            "sha256:38e0ac4087e920a6568a3e6b366d4b47f0dc6735f9ca6a4f70cffa9b0ba5de16"
        );
        // {"selection":[],"answers":[],"handlers":[],"removals":[{"key":"file:/etc/old","paths":["old"],"resource_type":"file","kind":"Removed","change":{"File":{"Remove":{"path":"/etc/old"}}}}]}
        assert_eq!(
            ChangeSet::new(vec![], vec![])
                .with_removals(vec![removes("/etc/old", "old", false)])
                .digest(),
            "sha256:5655ec10fd640da9e3c2f366e9e1ea68f54f85d73825052aae70e6e2cdf75f7b"
        );
    }

    /// A change set of a selection holds the selection's names, and marks
    /// the answer of each atom that was pulled in.
    #[test]
    fn a_change_set_of_a_selection_holds_its_names_and_marks_what_was_pulled_in() {
        let change_set = ChangeSet::of_selection(
            names(&["b", "file:/etc/c", "b"]),
            vec![changes("/etc/b", "b", b"new"), pulled_in("/etc/a", "a")],
            vec![],
        );

        // The names stand in their order, each once, whatever order they
        // were given in: a key before a path, though `b` is written
        // before `file:/etc/c` as text.
        assert_eq!(change_set.selection(), names(&["file:/etc/c", "b"]));
        let wire = serde_json::to_value(&change_set).expect("a change set encodes");
        assert_eq!(wire["selection"], json!(["file:/etc/c", "b"]));
        assert_eq!(wire["answers"][0]["atom"], "file:/etc/a");
        assert_eq!(wire["answers"][0]["pulled_in"], true);
        assert_eq!(wire["answers"][1]["atom"], "file:/etc/b");
        assert_eq!(wire["answers"][1]["pulled_in"], false);

        let read: ChangeSet = serde_json::from_value(wire).expect("a change set decodes");
        assert_eq!(read.digest(), change_set.digest());
        assert_eq!(read.selection(), change_set.selection());
        assert!(read.answers()[0].pulled_in && !read.answers()[1].pulled_in);
    }

    /// A change set gives the answer of an atom it covers by the atom's
    /// key, in whatever order the answers were given, and none for an atom
    /// it does not cover.
    #[test]
    fn a_change_set_gives_the_answer_of_each_atom_it_covers_and_none_for_another() {
        let key = |path: &str| atom(path, "item").key;
        let change_set = ChangeSet::of_selection(
            names(&["b"]),
            vec![
                changes("/etc/c", "c", b"new"),
                pulled_in("/etc/a", "a"),
                stands("/etc/b", "b"),
            ],
            vec![],
        );

        for (path, is_change, pulled_in) in [
            ("/etc/a", false, true),
            ("/etc/b", false, false),
            ("/etc/c", true, false),
        ] {
            let answer = change_set.answer(&key(path)).expect("the atom is covered");
            assert_eq!(answer.atom, key(path));
            assert_eq!(
                (answer.is_change(), answer.pulled_in),
                (is_change, pulled_in)
            );
        }
        for left_out in ["/etc", "/etc/aa", "/etc/d"] {
            assert!(change_set.answer(&key(left_out)).is_none(), "{left_out}");
        }
        assert!(
            ChangeSet::new(vec![], vec![])
                .answer(&key("/etc/a"))
                .is_none()
        );
    }

    /// The third answer holds the atom's key, its paths and its resource
    /// type, as every answer does, and no kind.
    #[test]
    fn an_unknown_answer_goes_on_the_wire_with_its_atom_s_names_and_no_kind() {
        let waits_on = vec!["apt:podman".parse().expect("a key")];
        let unknown = AtomAnswer::unknown(&atom("/etc/b", "web/b"), true, waits_on);
        assert!(unknown.is_unknown() && !unknown.is_change());
        let change_set = ChangeSet::new(vec![unknown], vec![]);

        let wire = serde_json::to_value(&change_set).expect("a change set encodes");

        assert_eq!(
            wire["answers"],
            json!([{
                "atom": "file:/etc/b",
                "paths": ["web/b"],
                "resource_type": "file",
                "follows_a_change": true,
                "pulled_in": false,
                "answer": { "Unknown": { "waits_on": ["apt:podman"] } },
                "left_offline": null,
            }])
        );
        let read: ChangeSet = serde_json::from_value(wire).expect("a change set decodes");
        assert_eq!(read.digest(), change_set.digest());
        assert!(read.answers()[0].is_unknown());
    }

    /// The fourth answer holds the failure's message and no kind, and is
    /// counted apart from an unknown one.
    #[test]
    fn a_failed_answer_goes_on_the_wire_with_its_probe_s_message_and_is_counted_apart() {
        let failed = AtomAnswer::failed(&atom("/etc/b", "web/b"), false, "sudo: no".to_owned());
        assert!(failed.is_failed() && !failed.is_unknown() && !failed.is_change());
        let change_set = ChangeSet::new(vec![failed, stands("/etc/a", "a")], vec![]);
        assert_eq!(
            (change_set.count_failed(), change_set.count_unknown()),
            (1, 0)
        );

        let wire = serde_json::to_value(&change_set).expect("a change set encodes");

        assert_eq!(
            wire["answers"][1]["answer"],
            json!({ "Failed": { "error": "sudo: no" } })
        );
        let read: ChangeSet = serde_json::from_value(wire).expect("a change set decodes");
        assert_eq!(read.digest(), change_set.digest());
        assert!(read.answers()[1].is_failed());
    }

    /// A change set holds the side its run was told, and its digest
    /// differs with the side: one of the user's side approves nothing of
    /// the machine's. A change set of no side is written with no such
    /// key, and its digest is that of what it holds without one. One
    /// that is read keeps its side, held to its digest.
    #[test]
    fn a_change_set_holds_its_run_s_side_and_its_digest_differs_with_the_side() {
        let of = |side| ChangeSet::new(vec![stands("/a", "a")], Vec::new()).of_side(side);
        let (both, machine_s, user_s) = (of(None), of(Some(Side::Machine)), of(Some(Side::User)));
        assert_eq!(both.side(), None);
        assert_eq!(user_s.side(), Some(Side::User));
        let plain = ChangeSet::new(vec![stands("/a", "a")], Vec::new());
        assert_eq!(both.digest(), plain.digest());
        let digests = [both.digest(), machine_s.digest(), user_s.digest()];
        assert_eq!(
            std::collections::BTreeSet::from(digests).len(),
            3,
            "{digests:?}"
        );

        let written = serde_json::to_value(&both).unwrap();
        assert!(written.get("side").is_none(), "{written}");
        let written = serde_json::to_value(&user_s).unwrap();
        assert_eq!(written["side"], "user", "{written}");
        let read: ChangeSet = serde_json::from_value(written.clone()).unwrap();
        assert_eq!(read.side(), Some(Side::User));
        assert_eq!(read.digest(), user_s.digest());

        // The side is under the digest: one edited after is refused.
        let mut edited = written;
        edited["side"] = "machine".into();
        let refused = serde_json::from_value::<ChangeSet>(edited).unwrap_err();
        assert!(
            refused.to_string().contains("states the digest"),
            "{refused}"
        );
        // And the removals keep the side.
        let with_removals = of(Some(Side::User)).with_removals(vec![removes("/old", "old", false)]);
        assert_eq!(with_removals.side(), Some(Side::User));
    }

    #[test]
    fn the_digest_is_one_for_what_was_found_and_another_where_an_answer_differs() {
        let found = || {
            ChangeSet::new(
                vec![stands("/etc/a", "a"), changes("/etc/b", "b", b"new")],
                vec![reload("b", &["file:/etc/b"])],
            )
        };
        let digest = found().digest().to_string();

        // The same answers, found in another order.
        let reordered = ChangeSet::new(
            vec![changes("/etc/b", "b", b"new"), stands("/etc/a", "a")],
            vec![reload("b", &["file:/etc/b"])],
        );
        assert_eq!(reordered.digest(), digest);

        let differing = [
            (
                "an atom that would change stands",
                ChangeSet::new(
                    vec![stands("/etc/a", "a"), stands("/etc/b", "b")],
                    vec![reload("b", &["file:/etc/b"])],
                ),
            ),
            (
                "an atom that would change is unknown",
                ChangeSet::new(
                    vec![
                        stands("/etc/a", "a"),
                        AtomAnswer::unknown(&atom("/etc/b", "b"), true, Vec::new()),
                    ],
                    vec![reload("b", &["file:/etc/b"])],
                ),
            ),
            (
                "a change is another change",
                ChangeSet::new(
                    vec![stands("/etc/a", "a"), changes("/etc/b", "b", b"newer")],
                    vec![reload("b", &["file:/etc/b"])],
                ),
            ),
            (
                "an atom more",
                ChangeSet::new(
                    vec![
                        stands("/etc/a", "a"),
                        changes("/etc/b", "b", b"new"),
                        stands("/etc/c", "c"),
                    ],
                    vec![reload("b", &["file:/etc/b"])],
                ),
            ),
            (
                "no handler fires",
                ChangeSet::new(
                    vec![stands("/etc/a", "a"), changes("/etc/b", "b", b"new")],
                    vec![],
                ),
            ),
            (
                "a selection that covers the same atoms",
                ChangeSet::of_selection(
                    names(&["a", "b"]),
                    vec![stands("/etc/a", "a"), changes("/etc/b", "b", b"new")],
                    vec![reload("b", &["file:/etc/b"])],
                ),
            ),
            (
                "an atom that was pulled in",
                ChangeSet::of_selection(
                    names(&["b"]),
                    vec![pulled_in("/etc/a", "a"), changes("/etc/b", "b", b"new")],
                    vec![reload("b", &["file:/etc/b"])],
                ),
            ),
        ];
        for (what, change_set) in differing {
            assert_ne!(change_set.digest(), digest, "{what}");
        }
    }

    #[test]
    fn a_change_set_whose_digest_is_not_its_content_s_does_not_read() {
        let change_set = ChangeSet::new(vec![changes("/etc/b", "b", b"new")], vec![]);
        let mut wire = serde_json::to_value(&change_set).expect("a change set encodes");

        // The change is edited, and the digest left as it was.
        wire["answers"][0]["answer"] = json!({ "NoChange": {} });
        let error = serde_json::from_value::<ChangeSet>(wire).expect_err("the digest is stale");

        let message = error.to_string();
        assert!(message.contains(change_set.digest()), "{message}");
        assert!(
            message.contains("what it holds has the digest"),
            "{message}"
        );
    }

    /// What is read is not ours, so a list no preview makes is refused by
    /// name, in every build.
    #[test]
    fn a_change_set_that_holds_an_atom_or_an_item_twice_does_not_read() {
        let change_set = ChangeSet::new(
            vec![changes("/etc/b", "b", b"new")],
            vec![reload("b", &["file:/etc/b"])],
        );
        let wire = serde_json::to_value(&change_set).expect("a change set encodes");

        let mut twice = wire.clone();
        let answer = twice["answers"][0].clone();
        twice["answers"]
            .as_array_mut()
            .expect("a list of answers")
            .push(answer);
        let error = serde_json::from_value::<ChangeSet>(twice).expect_err("two answers");
        assert_eq!(
            error.to_string(),
            "the change set answers twice for the atom file:/etc/b"
        );

        let mut twice = wire;
        let handler = twice["handlers"][0].clone();
        twice["handlers"]
            .as_array_mut()
            .expect("a list of handlers")
            .push(handler);
        let error = serde_json::from_value::<ChangeSet>(twice).expect_err("two entries");
        assert_eq!(
            error.to_string(),
            "the change set holds the handlers of the item b twice"
        );
    }

    fn atom_diff(path: &str, differs: Differs) -> AtomDiff {
        AtomDiff {
            atom: atom(path, "item").key,
            differs,
        }
    }

    fn handler_diff(item: &str, differs: Differs) -> HandlerDiff {
        HandlerDiff {
            item: item.parse().expect("the test's path is one"),
            differs,
        }
    }

    /// The diff of two change sets holds each atom the two answer
    /// differently for and each atom only one of them covers, in the
    /// order of the keys, and the same for the handlers, in the order of
    /// their items. What the two say the same of is not in it.
    #[test]
    fn the_diff_of_two_change_sets_holds_what_the_two_say_differently_and_what_only_one_holds() {
        let first = ChangeSet::new(
            vec![
                changes("/etc/applied", "applied", b"new"),
                changes("/etc/other", "other", b"new"),
                stands("/etc/now", "now"),
                AtomAnswer::unknown(&atom("/etc/unknown", "unknown"), true, Vec::new()),
                changes("/etc/same", "same", b"new"),
                stands("/etc/stands", "stands"),
                stands("/etc/first", "first"),
            ],
            vec![
                reload("other", &["file:/etc/other", "file:/etc/applied"]),
                reload("same", &["file:/etc/same"]),
                reload("first", &["file:/etc/first"]),
            ],
        );
        let second = ChangeSet::new(
            vec![
                stands("/etc/applied", "applied"),
                changes("/etc/other", "other", b"newer"),
                changes("/etc/now", "now", b"new"),
                changes("/etc/unknown", "unknown", b"new"),
                changes("/etc/same", "same", b"new"),
                stands("/etc/stands", "stands"),
                stands("/etc/second", "second"),
            ],
            vec![
                reload("other", &["file:/etc/other"]),
                reload("same", &["file:/etc/same"]),
                reload("second", &["file:/etc/second"]),
            ],
        );

        let diff = ChangeSetDiff::between(&first, &second);

        assert_eq!(
            diff.atoms,
            vec![
                // A change the first holds, and the second does not.
                atom_diff("/etc/applied", Differs::Changed),
                atom_diff("/etc/first", Differs::OnlyFirst),
                // No change in the first, and a change in the second.
                atom_diff("/etc/now", Differs::Changed),
                // A change in both, and another one in the second.
                atom_diff("/etc/other", Differs::Changed),
                atom_diff("/etc/second", Differs::OnlySecond),
                // Unknown in the first, and a change in the second.
                atom_diff("/etc/unknown", Differs::Changed),
            ]
        );
        assert_eq!(
            diff.handlers,
            vec![
                handler_diff("first", Differs::OnlyFirst),
                // It fires in both, for other atoms in the second.
                handler_diff("other", Differs::Changed),
                handler_diff("second", Differs::OnlySecond),
            ]
        );
        assert!(!diff.is_empty());

        // Read the other way, what only one holds changes sides.
        let back = ChangeSetDiff::between(&second, &first);
        assert_eq!(back.atoms[1], atom_diff("/etc/first", Differs::OnlySecond));
        assert_eq!(back.atoms[4], atom_diff("/etc/second", Differs::OnlyFirst));
        assert_eq!(back.handlers[1], handler_diff("other", Differs::Changed));
    }

    /// A handler with other operations for the same atoms differs too.
    #[test]
    fn a_handler_with_other_operations_differs() {
        let fires = |command: &str| {
            let mut handler = reload("b", &["file:/etc/b"]);
            handler.operations = vec![Operation::Command(CommandOperation {
                command: command.into(),
                executor: CommandExecutor::Shell,
                sudo: false,
            })];
            ChangeSet::new(vec![changes("/etc/b", "b", b"new")], vec![handler])
        };

        let diff = ChangeSetDiff::between(&fires("reload"), &fires("restart"));

        assert_eq!(diff.atoms, vec![]);
        assert_eq!(diff.handlers, vec![handler_diff("b", Differs::Changed)]);
    }

    /// Two change sets that differ in their atoms alone, their handlers
    /// alone or their removals alone differ: none of the three is left
    /// out of whether a diff is empty.
    #[test]
    fn two_change_sets_that_differ_in_one_list_alone_differ() {
        let found = || ChangeSet::new(vec![stands("/etc/a", "a")], vec![]);
        let atoms = ChangeSet::new(vec![changes("/etc/a", "a", b"new")], vec![]);
        let handlers = ChangeSet::new(
            vec![stands("/etc/a", "a")],
            vec![reload("a", &["file:/etc/a"])],
        );
        let removals = found().with_removals(vec![removes("/etc/old", "old", false)]);

        for (list, other) in [
            ("atoms", atoms),
            ("handlers", handlers),
            ("removals", removals),
        ] {
            let diff = ChangeSetDiff::between(&found(), &other);
            let lists = [
                ("atoms", diff.atoms.len()),
                ("handlers", diff.handlers.len()),
                ("removals", diff.removals.len()),
            ];
            for (name, len) in lists {
                assert_eq!(len, usize::from(name == list), "{list}: {name}");
            }
            assert!(!diff.is_empty(), "{list}");
        }
    }

    /// What an apply would leave is a part of what a preview found: two
    /// change sets that differ in it alone have two digests and differ.
    #[test]
    fn an_answer_and_a_handler_with_something_else_left_offline_differ() {
        let left = AtomAnswer {
            left_offline: Some(Left::Start),
            ..stands("/etc/a", "a")
        };
        let handler = |left_offline| FiredHandler {
            left_offline,
            owed: None,
            ..reload("a", &["file:/etc/a"])
        };
        // The handler's one operation, which the second leaves.
        let declared = reload("a", &["file:/etc/a"]).operations;
        let live = ChangeSet::new(vec![stands("/etc/a", "a")], vec![handler(vec![])]);
        let offline = ChangeSet::new(vec![left], vec![handler(declared)]);
        assert_eq!(live.handlers()[0].runs().count(), 1);
        assert_eq!(offline.handlers()[0].runs().count(), 0);
        assert_eq!(offline.handlers()[0].operations.len(), 1);
        assert_ne!(live.digest(), offline.digest());
        assert_eq!(
            ChangeSetDiff::between(&live, &offline),
            ChangeSetDiff {
                atoms: vec![atom_diff("/etc/a", Differs::Changed)],
                handlers: vec![handler_diff("a", Differs::Changed)],
                removals: vec![],
            }
        );
        let read: ChangeSet =
            serde_json::from_value(serde_json::to_value(&offline).unwrap()).unwrap();
        assert_eq!(read.answers()[0].left_offline, Some(Left::Start));
        assert_eq!(read.handlers()[0].left_offline.len(), 1);
    }

    /// Two equal change sets differ in nothing. Nor do two that differ in
    /// an answer's marks alone, which say how the answer was come by and
    /// not what an apply would do.
    #[test]
    fn two_equal_change_sets_differ_in_nothing() {
        let found = || {
            ChangeSet::new(
                vec![
                    stands("/etc/a", "a"),
                    changes("/etc/b", "b", b"new"),
                    AtomAnswer::unknown(&atom("/etc/c", "c"), true, Vec::new()),
                ],
                vec![reload("b", &["file:/etc/b"])],
            )
        };
        let diff = ChangeSetDiff::between(&found(), &found());
        assert_eq!(diff.atoms, vec![]);
        assert_eq!(diff.handlers, vec![]);
        assert!(diff.is_empty());

        let empty = ChangeSet::new(vec![], vec![]);
        assert!(ChangeSetDiff::between(&empty, &empty).is_empty());

        // The second was previewed after the change it followed was made,
        // so its answer for `/etc/b` is no longer a prediction.
        let marked = |follows_a_change: bool| {
            let answer = AtomAnswer {
                follows_a_change,
                ..changes("/etc/b", "b", b"new")
            };
            ChangeSet::new(vec![answer], vec![])
        };
        let (first, second) = (marked(true), marked(false));
        assert_ne!(first.digest(), second.digest());
        assert!(ChangeSetDiff::between(&first, &second).is_empty());
    }

    /// A secret's content is its length in a change, and the change set
    /// holds the change as it is.
    #[test]
    fn a_secret_s_content_stays_redacted_in_a_change_set() {
        let change = write("/etc/key", Content::redacted(b"hunter2 is the plaintext"));
        let answer = AtomAnswer::new(&atom("/etc/key", "key"), false, Some(change));
        let change_set = ChangeSet::new(vec![answer], vec![]);

        let wire = serde_json::to_string(&change_set).expect("a change set encodes");

        assert!(!wire.contains("hunter2"), "{wire}");
        let wire: Value = serde_json::from_str(&wire).expect("the wire is JSON");
        let after = &wire["answers"][0]["answer"]["Change"]["change"]["File"]["Write"]["after"];
        assert_eq!(after, &serde_json::json!({ "Redacted": { "len": 24 } }));
    }

    /// A change set holds each removal as an entry of its own, in the
    /// order of the keys, and its digest covers it: two change sets that
    /// differ in one removal have two digests, and one whose removal was
    /// edited after it was made does not read.
    #[test]
    fn two_change_sets_that_differ_in_one_removal_have_two_digests_and_one_whose_removal_was_edited_does_not_read()
     {
        let found = |removals: Vec<RemovedChange>| {
            ChangeSet::new(vec![stands("/etc/a", "a")], vec![]).with_removals(removals)
        };
        let none = found(vec![]);
        let one = found(vec![removes("/etc/old", "old", false)]);
        let two = found(vec![
            removes("/etc/older", "older", false),
            removes("/etc/old", "old", false),
        ]);
        let under_sudo = found(vec![removes("/etc/old", "old", true)]);
        let digests = [&none, &one, &two, &under_sudo].map(ChangeSet::digest);
        for (at, digest) in digests.iter().enumerate() {
            assert!(!digests[..at].contains(digest), "{digests:?}");
        }

        // In the order of the keys, whatever order they were found in.
        let keys: Vec<String> = two.removals().iter().map(|r| r.key.to_string()).collect();
        assert_eq!(keys, ["file:/etc/old", "file:/etc/older"]);
        assert_eq!(one.removals()[0].kind, ChangeKind::Removed);
        assert_eq!(one.removals()[0].resource_type, "file");

        // What is written reads back as the same change set.
        let wire = serde_json::to_value(&two).expect("a change set encodes");
        let read: ChangeSet = serde_json::from_value(wire.clone()).expect("it reads");
        assert_eq!(read.digest(), two.digest());
        assert_eq!(read.removals().len(), 2);

        // A removal is edited, and the digest left as it was.
        let mut edited = wire.clone();
        edited["removals"][0]["key"] = json!("file:/etc/passwd");
        let error = serde_json::from_value::<ChangeSet>(edited).expect_err("the digest is stale");
        assert!(error.to_string().contains(two.digest()), "{error}");

        // So is one that was taken out, or put in twice.
        let mut cut = wire.clone();
        cut["removals"].as_array_mut().expect("a list").pop();
        serde_json::from_value::<ChangeSet>(cut).expect_err("the digest is stale");
        let mut twice = wire.clone();
        let removal = twice["removals"][0].clone();
        twice["removals"]
            .as_array_mut()
            .expect("a list")
            .push(removal);
        let error = serde_json::from_value::<ChangeSet>(twice).expect_err("removed twice");
        assert!(
            error.to_string().contains("removes file:/etc/old twice"),
            "{error}"
        );

        // A key the change set answers for is of the plan, and no removal.
        let mut both = wire;
        both["removals"][0]["key"] = json!("file:/etc/a");
        let error = serde_json::from_value::<ChangeSet>(both).expect_err("answered and removed");
        assert!(error.to_string().contains("and removes it too"), "{error}");
    }

    /// The diff of two change sets holds each thing the two remove
    /// another way, and each only one of them removes. Where the set
    /// recorded a thing is not compared.
    #[test]
    fn the_diff_of_two_change_sets_holds_each_removal_the_two_differ_in() {
        let found =
            |removals: Vec<RemovedChange>| ChangeSet::new(vec![], vec![]).with_removals(removals);
        let first = found(vec![
            removes("/etc/first", "a", false),
            removes("/etc/other", "a", false),
            removes("/etc/same", "a", false),
        ]);
        let second = found(vec![
            removes("/etc/other", "a", true),
            removes("/etc/same", "moved", false),
            removes("/etc/second", "a", false),
        ]);
        let removal = |path: &str, differs| RemovalDiff {
            key: AtomKey::new("file", path),
            differs,
        };

        let diff = ChangeSetDiff::between(&first, &second);

        assert!(diff.atoms.is_empty() && diff.handlers.is_empty());
        assert_eq!(
            diff.removals,
            vec![
                removal("/etc/first", Differs::OnlyFirst),
                removal("/etc/other", Differs::Changed),
                removal("/etc/second", Differs::OnlySecond),
            ]
        );
        assert!(!diff.is_empty());
        assert!(ChangeSetDiff::between(&first, &first).is_empty());
    }
}
