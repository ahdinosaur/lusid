//! The change set an apply is held to: what a preview found, which is the
//! approval of everything the run may change.
//!
//! An [`Approved`] is a change set known to be of the run's plan. The core
//! holds what each epoch finds against it ([`Approved::difference`],
//! [`Approved::covers`]) before it asks for an operation of that epoch.
//!
//! A change set of a selection approves the part of the plan its names
//! cover in the plan as it is now, and the run covers that part alone.
//!
//! Two changes are the same where they are written the same on the wire,
//! which is what a change set's digest is computed over. So an approved
//! change is one the person who approved it could have read, to the last
//! field: a file's bytes before and after among them, a secret's by their
//! length and hash.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use thiserror::Error;

use lusid_apply_stdio::{Answer, AtomAnswer, ChangeSet, FiredHandler};
use lusid_operation::Operation;
use lusid_plan::{Atom, NothingNamed, PlanPath, PlanTree, Selected, item_leaves};
use lusid_resource::{AtomKey, ResourceChange};
use lusid_tree::Tree;

/// A change set that is of the run's plan: it answers for each atom of the
/// plan that it covers and for no other, and each handler it holds is one
/// the plan declares. It covers the whole plan, or the part its selection
/// covers.
#[derive(Debug)]
pub(crate) struct Approved {
    answers: BTreeMap<AtomKey, AtomAnswer>,
    handlers: BTreeMap<PlanPath, FiredHandler>,
}

/// Why a change set is not of the plan a run was given: the plan was
/// changed after the preview, or the change set is another plan's. The
/// first difference is given, the atoms' before the handlers', each in the
/// order of the keys or the paths.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OtherPlan {
    /// The plan holds an atom that the change set, which is of a whole
    /// plan, has no answer for.
    #[error("the plan holds the atom {atom}, and the change set has no answer for it")]
    Unanswered { atom: AtomKey },

    /// The change set's selection covers an atom in the plan as it is,
    /// and the change set has no answer for it: a name names the atom, or
    /// an atom a name names requires it.
    #[error(
        "the change set's selection covers the atom {atom} in the plan as it is, and the change set has no answer for it"
    )]
    UnansweredInSelection { atom: AtomKey },

    /// The change set answers for an atom that the plan does not hold.
    #[error("the change set answers for the atom {atom}, which the plan does not hold")]
    NoSuchAtom { atom: AtomKey },

    /// The change set answers for an atom that its selection does not
    /// cover in the plan as it is: no name names the atom, and no atom a
    /// name names requires it.
    #[error(
        "the change set answers for the atom {atom}, which its selection does not cover in the plan as it is"
    )]
    NotCovered { atom: AtomKey },

    /// A name of the change set's selection names no atom of the plan.
    #[error("in the change set's selection, {0}")]
    NothingNamed(#[source] NothingNamed),

    /// The items that declare an atom are not those the change set lists
    /// for it.
    #[error("the plan declares the atom {atom} in other items than the change set lists for it")]
    OtherItems { atom: AtomKey },

    /// The change set holds the handlers of an item, and the plan declares
    /// other `on_change` operations for that item, or none.
    #[error(
        "the change set holds `on_change` operations for the item {item}, and the plan declares others for it, or none"
    )]
    OtherHandlers { item: PlanPath },
}

/// An atom that an apply found other than its change set approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unapproved {
    /// The atom's key.
    pub atom: AtomKey,

    /// How what was found for it differs from what was approved.
    pub difference: Difference,
}

/// How what an apply found for an atom differs from what was approved.
///
/// `predicted` is whether the approved answer was a prediction: the
/// preview probed the atom ahead of a change that the apply made first.
/// Then the machine may be as the run left it, and that change did other
/// to the atom than the preview predicted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Difference {
    /// The atom would change, and no change was approved.
    Change {
        /// See [`Difference`].
        predicted: bool,
    },

    /// The atom is as the plan wants it, and a change was approved.
    NoChange {
        /// See [`Difference`].
        predicted: bool,
    },

    /// The atom would change another way than was approved.
    OtherChange {
        /// See [`Difference`].
        predicted: bool,
    },

    /// The atom would change, and the preview could not probe it, so its
    /// answer was unknown.
    WasUnknown,

    /// The atom's change fires the handlers of `item`, which the change
    /// set does not hold as they would fire: for the changes of these
    /// atoms. The atom's own change may be as approved, and may be of an
    /// earlier epoch than the one the handlers are due in.
    Handlers {
        /// The path of the item whose `on_change` would fire.
        item: PlanPath,
    },
}

impl Difference {
    /// Whether the approved answer was a prediction.
    fn predicted(&self) -> bool {
        match self {
            Difference::Change { predicted }
            | Difference::NoChange { predicted }
            | Difference::OtherChange { predicted } => *predicted,
            Difference::WasUnknown | Difference::Handlers { .. } => false,
        }
    }
}

impl fmt::Display for Unapproved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let atom = &self.atom;
        match &self.difference {
            Difference::Change { .. } => {
                write!(f, "{atom} would change, where no change was approved")?
            }
            Difference::NoChange { .. } => {
                write!(f, "{atom} would not change, where a change was approved")?
            }
            Difference::OtherChange { .. } => {
                write!(f, "{atom} would change another way than was approved")?
            }
            Difference::WasUnknown => {
                write!(f, "{atom} would change, which the preview could not know")?
            }
            Difference::Handlers { item } => write!(
                f,
                "{atom} would fire the `on_change` of {item}, which was not approved as it would fire"
            )?,
        }
        if self.difference.predicted() {
            write!(f, " (a prediction, made ahead of an earlier change)")?;
        }
        Ok(())
    }
}

impl Approved {
    /// `change_set` as the approval of a run of `tree`, where it is of
    /// that plan. `cover` is the part of `tree` that the change set's
    /// selection covers, and `None` for a change set of the whole plan.
    pub(crate) fn of(
        change_set: &ChangeSet,
        tree: &PlanTree<Atom>,
        cover: Option<&Selected>,
    ) -> Result<Self, OtherPlan> {
        let leaves = item_leaves(tree);
        let held: BTreeSet<&AtomKey> = leaves.iter().map(|leaf| &leaf.node.key).collect();
        let atoms: BTreeMap<&AtomKey, &Vec<PlanPath>> = leaves
            .iter()
            .filter(|leaf| cover.is_none_or(|cover| cover.covers(leaf.index)))
            .map(|leaf| (&leaf.node.key, &leaf.node.paths))
            .collect();
        let mut declared = BTreeMap::new();
        read_handlers(tree, &mut declared);

        let answers: BTreeMap<AtomKey, AtomAnswer> = change_set
            .answers()
            .iter()
            .map(|answer| (answer.atom.clone(), answer.clone()))
            .collect();
        for (&key, &paths) in &atoms {
            match answers.get(key) {
                None => {
                    let atom = key.clone();
                    return Err(match cover {
                        None => OtherPlan::Unanswered { atom },
                        Some(_) => OtherPlan::UnansweredInSelection { atom },
                    });
                }
                Some(answer) if answer.paths != *paths => {
                    return Err(OtherPlan::OtherItems { atom: key.clone() });
                }
                Some(_) => {}
            }
        }
        if let Some(key) = answers.keys().find(|key| !atoms.contains_key(key)) {
            let atom = key.clone();
            return Err(if held.contains(key) {
                OtherPlan::NotCovered { atom }
            } else {
                OtherPlan::NoSuchAtom { atom }
            });
        }

        let handlers: BTreeMap<PlanPath, FiredHandler> = change_set
            .handlers()
            .iter()
            .map(|fired| (fired.item.clone(), fired.clone()))
            .collect();
        for (item, fired) in &handlers {
            let as_declared = declared
                .get(item)
                .is_some_and(|operations| written_alike(*operations, &fired.operations));
            if !as_declared {
                return Err(OtherPlan::OtherHandlers { item: item.clone() });
            }
        }
        Ok(Self { answers, handlers })
    }

    /// How `found`, the change an apply found for the atom of `key`,
    /// differs from what was approved for it. `None` where it is what was
    /// approved: the approved change, or no change where none was approved
    /// or the preview could not know.
    pub(crate) fn difference(
        &self,
        key: &AtomKey,
        found: Option<&ResourceChange>,
    ) -> Option<Difference> {
        let approved = self
            .answers
            .get(key)
            .expect("a change set of the run's plan answers for each of its atoms");
        let predicted = approved.follows_a_change;
        match (&approved.answer, found) {
            (Answer::NoChange {} | Answer::Unknown {}, None) => None,
            (Answer::Change { change, .. }, Some(found)) if written_alike(change, found) => None,
            (Answer::NoChange {}, Some(_)) => Some(Difference::Change { predicted }),
            (Answer::Unknown {}, Some(_)) => Some(Difference::WasUnknown),
            (Answer::Change { .. }, None) => Some(Difference::NoChange { predicted }),
            (Answer::Change { .. }, Some(_)) => Some(Difference::OtherChange { predicted }),
        }
    }

    /// Whether the change set holds `fired`, an item's handlers as an
    /// apply is about to fire them: the same operations, for the changes
    /// of the same atoms.
    pub(crate) fn covers(&self, fired: &FiredHandler) -> bool {
        let approved = self.handlers.get(&fired.item);
        approved.is_some_and(|approved| written_alike(approved, fired))
    }
}

/// Read off `tree` each item that has handlers, with their operations.
fn read_handlers<'tree>(
    tree: &'tree PlanTree<Atom>,
    declared: &mut BTreeMap<&'tree PlanPath, &'tree Vec<Operation>>,
) {
    if let Tree::Branch { meta, children } = tree {
        if let Some(item) = meta.item_path()
            && !meta.handlers.is_empty()
        {
            declared.insert(item, &meta.handlers);
        }
        for child in children {
            read_handlers(child, declared);
        }
    }
}

/// Whether two values are written the same on the wire. A value that
/// cannot be written is like no other.
fn written_alike<T: Serialize + ?Sized>(one: &T, other: &T) -> bool {
    match (serde_json::to_value(one), serde_json::to_value(other)) {
        (Ok(one), Ok(other)) => one == other,
        _ => false,
    }
}
