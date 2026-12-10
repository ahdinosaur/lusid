//! The change set an apply is held to: what a preview found, which is the
//! approval of everything the run may change.
//!
//! An [`Approved`] is a change set known to be of the run's plan. The core
//! holds what each epoch finds against it ([`Approved::difference`],
//! [`Approved::holds_for`]) before it asks for an operation of that epoch.
//! A change approved as a prediction that turns out not to be needed is as
//! approved, and the item's handlers then fire for the atoms that did
//! change. Every other way to differ stops the run.
//!
//! The run's removals are held against it too ([`Approved::removal_difference`]),
//! ahead of the first epoch: a removal the change set does not hold, or
//! holds another way, stops the run, and so does one it holds that the
//! run would not make.
//!
//! A change set of a selection approves the part of the plan its names
//! cover in the plan as it is now, and the run covers that part alone.
//!
//! Two changes are the same where they are written the same on the wire
//! ([`written_alike`]), which is what a change set's digest is computed over. So an approved
//! change is one the person who approved it could have read, to the last
//! field: a file's bytes before and after among them. A secret's bytes are
//! there by their length alone, so a secret that changed to another of its
//! length since the preview is the same change.
//!
//! A prediction's change of a file is held to what it leaves, and not to
//! what it replaces ([`leaves_alike`]): an earlier change of the run may
//! have made or rewritten the file, as a package that ships the config a
//! later item writes.

use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

use lusid_apply_stdio::{
    Answer, AtomAnswer, ChangeSet, Difference, FiredHandler, RemovedChange, written_alike,
};
use lusid_operation::Operation;
use lusid_plan::{Atom, NothingNamed, PlanPath, PlanTree, Selected, item_leaves};
use lusid_resource::{AtomKey, ResourceChange};
use lusid_tree::Tree;

/// A change set that is of the run's plan: it answers for each atom of the
/// plan that it covers and for no other, and each handler it holds is one
/// the plan declares. It covers the whole plan, or the part its selection
/// covers. Its removals are held to nothing here: the run holds them
/// against what its managed set gives, which names no key of the plan.
#[derive(Debug)]
pub(crate) struct Approved {
    answers: BTreeMap<AtomKey, AtomAnswer>,
    handlers: BTreeMap<PlanPath, FiredHandler>,
    removals: BTreeMap<AtomKey, RemovedChange>,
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

impl Approved {
    /// `change_set` as the approval of a run of `tree`, where it is of
    /// that plan. `cover` is the part of `tree` that the change set's
    /// selection covers, and `None` for a change set of the whole plan.
    ///
    /// The change set holds no failed probe: one that does approves no
    /// run, and is refused before this (`approved_by`).
    pub(crate) fn of(
        change_set: &ChangeSet,
        tree: &PlanTree<Atom>,
        cover: Option<&Selected>,
    ) -> Result<Self, OtherPlan> {
        debug_assert_eq!(
            change_set.count_failed(),
            0,
            "a change set that holds a failed probe approves no run",
        );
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
        let removals: BTreeMap<AtomKey, RemovedChange> = change_set
            .removals()
            .iter()
            .map(|removed| (removed.key.clone(), removed.clone()))
            .collect();
        Ok(Self {
            answers,
            handlers,
            removals,
        })
    }

    /// The keys of the things the change set removes, in their order.
    pub(crate) fn removals(&self) -> impl Iterator<Item = &AtomKey> {
        self.removals.keys()
    }

    /// How what an apply would do to the thing of `key` differs from the
    /// removal that was approved for it. `found` is the change by which
    /// the apply would remove the thing, and `None` where it would not
    /// remove it: it only drops the entry, or holds none. Returns `None`
    /// where that is what was approved: the approved removal, or no
    /// removal where none was approved.
    ///
    /// A removal is made before the run's first change, and its preview
    /// probed the thing, so none is a prediction: any difference is a
    /// machine, a set or a plan that changed since the preview.
    pub(crate) fn removal_difference(
        &self,
        key: &AtomKey,
        found: Option<&ResourceChange>,
    ) -> Option<Difference> {
        match (self.removals.get(key), found) {
            (None, None) => None,
            (Some(approved), Some(found)) if written_alike(&approved.change, found) => None,
            (None, Some(_)) => Some(Difference::Removal {}),
            (Some(_), None) => Some(Difference::NoRemoval {}),
            (Some(_), Some(_)) => Some(Difference::OtherRemoval {}),
        }
    }

    /// How `found`, the change an apply found for the atom of `key`,
    /// differs from what was approved for it. `None` where it is what was
    /// approved: the approved change, no change where none was approved or
    /// the preview could not know, or, where the approved change was a
    /// prediction, no change or a change that [leaves](leaves_alike) what
    /// the approved one does.
    ///
    /// A predicted change that is not needed leaves the atom as the plan
    /// wants it, and the run does nothing for it: an earlier change of the
    /// run may have made it so. On an answer that was no prediction the
    /// run made no change before it probed the atom, so no change where
    /// one was approved is a machine or a plan that has changed.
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
            (Answer::Failed { .. }, _) => {
                unreachable!("a change set that holds a failed probe approves no run")
            }
            (Answer::NoChange {} | Answer::Unknown { .. }, None) => None,
            (Answer::Change { .. }, None) if predicted => None,
            (Answer::Change { change, .. }, Some(found)) if written_alike(change, found) => None,
            (Answer::Change { change, .. }, Some(found))
                if predicted && leaves_alike(change, found) =>
            {
                None
            }
            (Answer::NoChange {}, Some(_)) => Some(Difference::Change { predicted }),
            (Answer::Unknown { .. }, Some(_)) => Some(Difference::WasUnknown {}),
            (Answer::Change { .. }, None) => Some(Difference::NoChange {}),
            (Answer::Change { .. }, Some(_)) => Some(Difference::OtherChange { predicted }),
        }
    }

    /// Whether the change set holds `fired`, an item's handlers as an
    /// apply is about to fire them, for `atom`, one of the atoms that
    /// fire them: the same operations, and `atom` among the atoms the
    /// change set holds them for. An atom the change set holds them for
    /// and that did not change is one whose predicted change was not
    /// needed ([`difference`](Self::difference)), and fires nothing: the
    /// handlers fire for the others with the operations approved.
    ///
    /// Handlers the change set holds as owed, and that the run carried
    /// in, are held for every atom: the mark approves the item's handlers
    /// whole, since they fire whichever atoms changed.
    pub(crate) fn holds_for(&self, fired: &FiredHandler, atom: &AtomKey) -> bool {
        debug_assert!(
            fired.atoms.contains(atom),
            "{atom} is asked about as an atom that fires the handlers of {}, and does not",
            fired.item,
        );
        let approved = self.handlers.get(&fired.item);
        debug_assert!(
            fired.owed.is_none() || approved.is_some_and(|approved| approved.owed.is_some()),
            "a run held to a change set has due as carried in only what the change set holds as owed",
        );
        approved.is_some_and(|approved| {
            let owed = fired.owed.is_some();
            written_alike(&approved.operations, &fired.operations)
                && written_alike(&approved.left_offline, &fired.left_offline)
                && (owed || approved.atoms.contains(atom))
        })
    }

    /// Whether the change set holds the handlers of `item` as owed: its
    /// preview found them left owed by an apply before it, and showed
    /// them so. The operations it holds for an item are the plan's
    /// ([`Approved::of`]).
    pub(crate) fn holds_as_owed(&self, item: &PlanPath) -> bool {
        let held = self.handlers.get(item);
        held.is_some_and(|held| held.owed.is_some())
    }
}

/// Whether two changes leave the same thing, whatever each replaces. For a
/// file's write that is the same path, source, bytes, mode, owner and
/// `sudo`, with the bytes it replaces not compared. A change of any other type holds no
/// such part, and is compared whole.
///
/// An apply holds a prediction to this: the preview read what the file
/// held before the run's earlier changes, one of which may have written
/// it. The cost is that a file something outside the run wrote after the
/// preview, before the run began or in the middle of it, is overwritten
/// with no stop.
fn leaves_alike(approved: &ResourceChange, found: &ResourceChange) -> bool {
    written_alike(
        &approved.less_what_it_replaces(),
        &found.less_what_it_replaces(),
    )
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

#[cfg(test)]
mod tests {
    use lusid_operation::operations::file::{FileMode, FileOwner, FilePath, FileSource, FileUser};
    use lusid_resource::{
        ResourceChangeTrait,
        file::{Content, FileChange},
    };

    use super::*;

    const PATH: &str = "/etc/conf";

    fn key() -> AtomKey {
        AtomKey::new("file", PATH)
    }

    /// A write of `after` to the file, as `user`'s and at the mode `0644`,
    /// that replaces `before`.
    fn write(before: Option<&str>, after: &str, user: &str) -> ResourceChange {
        ResourceChange::File(FileChange::Write {
            path: FilePath::new(PATH),
            source: FileSource::Contents(after.as_bytes().to_vec()),
            mode: Some(FileMode::new(0o644)),
            owner: FileOwner {
                user: Some(FileUser::new(user)),
                group: None,
            },
            before: before.map(|bytes| Content::Bytes(bytes.as_bytes().to_vec())),
            after: Content::Bytes(after.as_bytes().to_vec()),
            sudo: false,
        })
    }

    /// An approval whose one answer is `change` for the file, as a
    /// prediction or not.
    fn approved(change: ResourceChange, follows_a_change: bool) -> Approved {
        let answer = AtomAnswer {
            atom: key(),
            paths: Vec::new(),
            resource_type: "file".to_string(),
            follows_a_change,
            pulled_in: false,
            answer: Answer::Change {
                kind: change.kind(),
                change,
            },
            left_offline: None,
        };
        Approved {
            answers: BTreeMap::from([(key(), answer)]),
            handlers: BTreeMap::new(),
            removals: BTreeMap::new(),
        }
    }

    #[test]
    fn a_predicted_write_that_leaves_the_file_another_owner_s_is_another_change() {
        let approved = approved(write(None, "mine", "root"), true);

        let found = write(Some("package"), "mine", "www-data");

        assert_eq!(
            approved.difference(&key(), Some(&found)),
            Some(Difference::OtherChange { predicted: true })
        );
    }
}
