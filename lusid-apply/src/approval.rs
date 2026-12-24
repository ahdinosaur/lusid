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
//! what it replaces ([`leaves_alike`]), where something the run does
//! before it can write a file: an earlier change of the run may have made
//! or rewritten the file, as a package that ships the config a later item
//! writes. A removal of a file or of an empty directory writes no file, so
//! where those are all the run does first, the write is held whole, as an
//! answer that is no prediction is ([`Approved::difference`]).
//!
//! An upgrade that is not as approved says which packages are not
//! ([`of_an_upgrade`]): the stop names each with the versions approved
//! and the versions found.

use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

use lusid_apply_stdio::{
    Answer, AtomAnswer, ChangeSet, Difference, FiredHandler, PackageDifference, RemovedChange,
    Side, written_alike,
};
use lusid_operation::Operation;
use lusid_plan::{Atom, NothingNamed, PlanPath, PlanTree, Selected, item_leaves};
use lusid_resource::{AtomKey, Left, ResourceChange, UndoReach, VersionSteps, left_steps};
use lusid_tree::Tree;

use crate::side::Sided;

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
    /// Whether a removal the change set holds can write a file its key
    /// does not name ([`UndoReach::Beyond`]): any but a file's and an
    /// empty directory's.
    removes_beyond_a_path: bool,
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

    /// The change set is of a run told another side than this run was:
    /// each is the side, and `None` for a run told none, which applies
    /// both.
    #[error(
        "the change set is of {}, and this run was told to apply {}", side_words(*change_set), side_words(*run)
    )]
    OtherSide {
        change_set: Option<Side>,
        run: Option<Side>,
    },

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

/// What a run told `side` applies, in the words of a refusal.
fn side_words(side: Option<Side>) -> &'static str {
    match side {
        Some(side) => side.words(),
        None => "both sides",
    }
}

impl Approved {
    /// `change_set` as the approval of a run of `tree`, where it is of
    /// that plan. `cover` is the part of `tree` that the change set's
    /// selection covers, and `None` for a change set of the whole plan.
    /// `sided` is the side the run and the change set's preview were
    /// both told, whose atoms of the other side neither covers.
    ///
    /// The change set holds no failed probe: one that does approves no
    /// run, and is refused before this (`approved_by`).
    pub(crate) fn of(
        change_set: &ChangeSet,
        tree: &PlanTree<Atom>,
        cover: Option<&Selected>,
        sided: Option<&Sided>,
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
            .filter(|leaf| sided.is_none_or(|sided| !sided.leaves(leaf.index)))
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
        let removes_beyond_a_path = removes_beyond_a_path(removals.values());
        Ok(Self {
            answers,
            handlers,
            removals,
            removes_beyond_a_path,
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

    /// Whether the change set holds a change for the atom of `key`: one
    /// the approved run makes in the atom's epoch, so a later epoch is
    /// probed after it. A change the preview could not know is none the
    /// change set holds, and needs none here: an unknown atom waits on a
    /// change of an earlier epoch, which the change set does hold.
    pub(crate) fn holds_a_change(&self, key: &AtomKey) -> bool {
        let answer = self.answers.get(key);
        answer.is_some_and(|answer| matches!(answer.answer, Answer::Change { .. }))
    }

    /// How `found`, the change an apply found for the atom of `key`,
    /// differs from what was approved for it. `None` where it is what was
    /// approved: the approved change, no change where none was approved or
    /// the preview could not know, or, where the approved change was a
    /// prediction, no change or a change that [leaves](leaves_alike) what
    /// the approved one does and may follow a write of the run's.
    ///
    /// A predicted change that is not needed leaves the atom as the plan
    /// wants it, and the run does nothing for it: an earlier change of the
    /// run may have made it so. On an answer that was no prediction the
    /// run made no change before it probed the atom, so no change where
    /// one was approved is a machine or a plan that has changed.
    ///
    /// `after_an_epoch_s_write` is whether the approved run does
    /// something in an epoch before the atom's that can write a file:
    /// the change set holds a change of an earlier epoch, or handlers
    /// that are owed fire in one. A prediction's write of a file is held
    /// to what it leaves only after that, or after a removal that can
    /// write a file. Where the run's removals before it are of files and
    /// of empty directories alone, nothing the run did can have changed
    /// the bytes the file holds, so the write is held whole, and one that
    /// replaces other bytes than approved is a difference that holds no
    /// mark of a prediction: it is the machine that changed.
    ///
    /// An upgrade is held to the packages it leaves too: `left` is what
    /// the apply would leave of the atom, and where its packages are
    /// not those the change set holds beside the answer, that is a
    /// difference though the two changes are the same. A predicted
    /// upgrade that is not needed goes on as any such change does, where
    /// the packages left are those approved, or none is left. A
    /// difference of an upgrade names each package that is not as
    /// approved ([`of_an_upgrade`]).
    pub(crate) fn difference(
        &self,
        key: &AtomKey,
        found: Option<&ResourceChange>,
        left: Option<&Left>,
        after_an_epoch_s_write: bool,
    ) -> Option<Difference> {
        let approved = self
            .answers
            .get(key)
            .expect("a change set of the run's plan answers for each of its atoms");
        let predicted = approved.follows_a_change;
        let may_follow_a_write =
            predicted && (after_an_epoch_s_write || self.removes_beyond_a_path);
        let difference = match (&approved.answer, found) {
            (Answer::Failed { .. }, _) => {
                unreachable!("a change set that holds a failed probe approves no run")
            }
            (Answer::NoChange {} | Answer::Unknown { .. }, None) => None,
            (Answer::Change { .. }, None) if predicted => None,
            (Answer::Change { change, .. }, Some(found)) if written_alike(change, found) => None,
            (Answer::Change { change, .. }, Some(found)) if leaves_alike(change, found) => {
                match may_follow_a_write {
                    true => None,
                    false => Some(Difference::OtherChange { predicted: false }),
                }
            }
            (Answer::NoChange {}, Some(_)) => Some(Difference::Change { predicted }),
            (Answer::Unknown { .. }, Some(_)) => Some(Difference::WasUnknown {}),
            (Answer::Change { .. }, None) => Some(Difference::NoChange {}),
            (Answer::Change { .. }, Some(_)) => Some(Difference::OtherChange { predicted }),
        };
        // What the preview could not probe, it could not read the
        // packages of: nothing was approved to hold them to.
        let (approved_left, left) = match &approved.answer {
            Answer::Unknown { .. } => (VersionSteps::new(), VersionSteps::new()),
            _ => (left_steps(approved.left_offline.as_ref()), left_steps(left)),
        };
        // A prediction that finds nothing waiting at all was not
        // needed, whatever it named as left: an earlier change of the
        // run, or a person, brought the machine there.
        let nothing_waits = predicted && found.is_none() && left.is_empty();
        let difference = match difference {
            Some(difference) => difference,
            None if approved_left == left || nothing_waits => return None,
            // The changes are the same, and the packages left are not.
            None => Difference::OtherChange { predicted },
        };
        let approved = match &approved.answer {
            Answer::Change { change, .. } => Some(change),
            Answer::NoChange {} | Answer::Unknown { .. } | Answer::Failed { .. } => None,
        };
        let named = |change: Option<&ResourceChange>, mut left: VersionSteps| {
            left.extend(
                change
                    .and_then(ResourceChange::upgrades)
                    .unwrap_or_default(),
            );
            left
        };
        Some(of_an_upgrade(
            difference,
            &named(approved, approved_left),
            &named(found, left),
        ))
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

/// `difference`, how what an apply found for an atom differs from what
/// was approved, with each package named where either is an upgrade.
/// `approved` and `found` are the packages each names: those its
/// change moves ([`ResourceChange::upgrades`]) and those it leaves
/// beside the change. The difference is then a
/// [`Difference::OtherUpgrade`], which keeps its mark and holds each
/// package the two do not name alike. No change is an upgrade of no
/// package, so where no upgrade was approved it holds every package
/// that waits, and where nothing waits now, every package that was
/// approved.
///
/// Any other difference is as it was: one of a change that is no
/// upgrade, and one of an atom the preview could not probe, which is
/// asked about with the change itself.
///
/// A new package manager's upgrade is named here once its change gives
/// its packages in [`ResourceChange::upgrades`], and its state what it
/// leaves.
fn of_an_upgrade(
    difference: Difference,
    approved: &VersionSteps,
    found: &VersionSteps,
) -> Difference {
    let predicted = match difference {
        Difference::Change { predicted } | Difference::OtherChange { predicted } => predicted,
        Difference::NoChange {} => false,
        // Every other difference, by name, so that the compiler asks
        // where a new one goes.
        Difference::WasUnknown {}
        | Difference::Handlers { .. }
        | Difference::Removal {}
        | Difference::NoRemoval {}
        | Difference::OtherRemoval {}
        | Difference::OtherUpgrade { .. } => return difference,
    };
    let packages = PackageDifference::between(approved, found);
    // Neither is an upgrade, or two upgrades name every package alike
    // and differ in something that is no package's: the difference
    // says it as it is.
    if packages.is_empty() {
        return difference;
    }
    Difference::OtherUpgrade {
        predicted,
        packages,
    }
}

/// Whether two changes leave the same thing, whatever each replaces. For a
/// file's write that is the same path, source, bytes, mode, owner and
/// `sudo`, with the bytes it replaces not compared. A change of any other type holds no
/// such part, and is compared whole.
///
/// An apply holds a prediction to this where the run may have written the
/// file first: the preview read what the file held before the run's
/// earlier changes, one of which may have written it. The cost is that a
/// file something outside the run wrote after the preview, before the run
/// began or in the middle of it, is overwritten with no stop.
fn leaves_alike(approved: &ResourceChange, found: &ResourceChange) -> bool {
    written_alike(
        &approved.less_what_it_replaces(),
        &found.less_what_it_replaces(),
    )
}

/// Whether one of `removals` can write a file its key does not name
/// ([`UndoReach::Beyond`]).
fn removes_beyond_a_path<'a>(mut removals: impl Iterator<Item = &'a RemovedChange>) -> bool {
    removals.any(|removed| removed.change.undo_reach() == UndoReach::Beyond)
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
    use lusid_operation::Waiting;
    use lusid_operation::operations::{
        file::{FileMode, FileOwner, FilePath, FileSource, FileUser},
        registry::{Hive, Place, RegistryData},
    };
    use lusid_resource::{
        LeftPackage, ResourceChangeTrait, ResourceType,
        apt::AptChange,
        apt_upgrade::AptUpgradeChange,
        brew_upgrade::BrewUpgradeChange,
        directory::DirectoryChange,
        file::{Content, FileChange},
        registry::{Registry, RegistryResource, RegistryState},
        winget_upgrade::WingetUpgradeChange,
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
    /// prediction or not, and that holds no removal.
    fn approved(change: ResourceChange, follows_a_change: bool) -> Approved {
        approved_with(change, follows_a_change, Vec::new())
    }

    /// The removal of a file lusid made.
    fn of_a_file() -> RemovedChange {
        let path = FilePath::new("/etc/dropped");
        let change = ResourceChange::File(FileChange::Remove { path, sudo: false });
        RemovedChange::new(AtomKey::new("file", "/etc/dropped"), Vec::new(), change)
    }

    /// The removal of an empty directory lusid made.
    fn of_an_empty_directory() -> RemovedChange {
        let path = FilePath::new("/etc/dropped.d");
        let change = ResourceChange::Directory(DirectoryChange::RemoveEmpty { path, sudo: false });
        RemovedChange::new(
            AtomKey::new("directory", "/etc/dropped.d"),
            Vec::new(),
            change,
        )
    }

    /// The removal of a package lusid installed, which a scratch run
    /// cannot make without root.
    fn of_a_package() -> RemovedChange {
        let change = ResourceChange::Apt(AptChange::Remove {
            packages: vec!["nginx".to_string()],
            takes: vec!["nginx".to_string()],
        });
        RemovedChange::new(AtomKey::new("apt", "nginx"), Vec::new(), change)
    }

    /// [`approved`], of a change set that holds `removals` too.
    fn approved_with(
        change: ResourceChange,
        follows_a_change: bool,
        removals: Vec<RemovedChange>,
    ) -> Approved {
        let answer = Answer::Change {
            kind: change.kind(),
            change,
        };
        answered(answer, follows_a_change, removals)
    }

    /// An approval whose one answer is `answer` for the atom of
    /// [`key`], as a prediction or not, and that holds `removals`.
    fn answered(answer: Answer, follows_a_change: bool, removals: Vec<RemovedChange>) -> Approved {
        let answer = AtomAnswer {
            atom: key(),
            paths: Vec::new(),
            resource_type: "file".to_string(),
            follows_a_change,
            pulled_in: false,
            answer,
            left_offline: None,
        };
        let removes_beyond_a_path = removes_beyond_a_path(removals.iter());
        Approved {
            answers: BTreeMap::from([(key(), answer)]),
            handlers: BTreeMap::new(),
            removals: removals
                .into_iter()
                .map(|removed| (removed.key.clone(), removed))
                .collect(),
            removes_beyond_a_path,
        }
    }

    #[test]
    fn a_predicted_write_that_leaves_the_file_another_owner_s_is_another_change() {
        let approved = approved(write(None, "mine", "root"), true);

        let found = write(Some("package"), "mine", "www-data");

        assert_eq!(
            approved.difference(&key(), Some(&found), None, true),
            Some(Difference::OtherChange { predicted: true })
        );
    }

    /// The file was edited after the preview, so the write replaces other
    /// bytes than approved and leaves the approved ones. A package's
    /// removal can have rewritten the file, so the write is held to what
    /// it leaves, and is as approved. Removals of a file and of an empty
    /// directory cannot, so there it is a difference, and of no
    /// prediction.
    #[test]
    fn a_predicted_write_that_replaces_other_bytes_is_no_difference_after_a_removal_of_another_type_and_is_one_after_removals_of_a_file_and_an_empty_directory()
     {
        let change = || write(Some("old"), "mine", "root");
        let found = write(Some("edited"), "mine", "root");
        let paths_alone = || vec![of_a_file(), of_an_empty_directory()];
        let mut with_a_package = paths_alone();
        with_a_package.push(of_a_package());

        let held = approved_with(change(), true, with_a_package);
        assert_eq!(held.difference(&key(), Some(&found), None, false), None);

        let held = approved_with(change(), true, paths_alone());
        assert_eq!(
            held.difference(&key(), Some(&found), None, false),
            Some(Difference::OtherChange { predicted: false })
        );
        // After a change of an earlier epoch, the same write is as
        // approved, whatever the removals.
        assert_eq!(held.difference(&key(), Some(&found), None, true), None);
    }

    /// The mark is read as it was by every other arm: after removals of
    /// files alone, a predicted change found not needed is as approved,
    /// and a write that would leave other bytes keeps its mark.
    #[test]
    fn after_removals_of_files_alone_a_predicted_change_not_needed_is_as_approved_and_a_write_that_leaves_other_bytes_keeps_its_mark()
     {
        let held = approved_with(write(Some("old"), "mine", "root"), true, vec![of_a_file()]);

        assert_eq!(held.difference(&key(), None, None, false), None);
        let found = write(Some("old"), "theirs", "root");
        assert_eq!(
            held.difference(&key(), Some(&found), None, false),
            Some(Difference::OtherChange { predicted: true })
        );
    }

    /// An upgrade of `packages`, each a name, the version installed and
    /// the version to install.
    fn upgrade(packages: &[(&str, Option<&str>, &str)]) -> ResourceChange {
        let packages = packages.iter().map(|(package, from, to)| Waiting {
            package: (*package).to_owned(),
            from: from.map(str::to_owned),
            to: (*to).to_owned(),
        });
        ResourceChange::AptUpgrade(AptUpgradeChange::Upgrade {
            packages: packages.collect(),
        })
    }

    /// The packages a difference names, each in words, with its mark.
    fn named(difference: Option<Difference>) -> (Vec<String>, bool) {
        let Some(Difference::OtherUpgrade {
            predicted,
            packages,
        }) = difference
        else {
            panic!("no difference of an upgrade: {difference:?}");
        };
        let named = packages.iter().map(PackageDifference::to_string);
        (named.collect(), predicted)
    }

    /// An apply held to an upgrade's change stops where apt would now
    /// install another version than was approved, and names the package
    /// with both. An upgrade to the approved versions is no difference.
    /// A package that waits now and was not approved is one, and so is
    /// one that was approved and waits no longer.
    #[test]
    fn an_upgrade_to_another_version_than_approved_is_a_difference_that_names_the_package_one_to_the_approved_versions_is_none_and_a_package_that_waits_now_and_was_not_approved_is_one()
     {
        let curl = ("curl:amd64", Some("8.14.1-1"), "8.14.1-2");
        let jq = ("jq:amd64", Some("1.7"), "1.8");
        let held = approved(upgrade(&[curl, jq]), false);

        assert_eq!(
            held.difference(&key(), Some(&upgrade(&[curl, jq])), None, false),
            None
        );

        let newer = upgrade(&[("curl:amd64", Some("8.14.1-1"), "8.14.1-3"), jq]);
        assert_eq!(
            named(held.difference(&key(), Some(&newer), None, false)),
            (
                vec!["curl:amd64 8.14.1-1 -> 8.14.1-3 (approved: 8.14.1-1 -> 8.14.1-2)".to_owned()],
                false
            )
        );

        let one_more = upgrade(&[curl, jq, ("lib-new:all", None, "1.0")]);
        assert_eq!(
            named(held.difference(&key(), Some(&one_more), None, false)).0,
            ["lib-new:all added at 1.0 (not approved)"]
        );

        let one_less = upgrade(&[jq]);
        assert_eq!(
            named(held.difference(&key(), Some(&one_less), None, false)).0,
            ["curl:amd64 waits no longer (approved: 8.14.1-1 -> 8.14.1-2)"]
        );
    }

    /// An apply held to a change set that holds an upgrade of winget's
    /// packages stops where a newer version has come since, and names
    /// the package with the version found and the version approved: the
    /// change gives its packages by the one seam every upgrade's does.
    /// The packages are those that waited in the user's scope on a
    /// Windows machine on 2026-12-25.
    #[test]
    fn an_apply_held_to_an_upgrade_of_winget_s_stops_where_a_newer_version_has_appeared_and_names_the_package()
     {
        let winget = |packages: &[(&str, &str, &str)]| {
            let packages = packages.iter().map(|(package, from, to)| Waiting {
                package: (*package).to_owned(),
                from: Some((*from).to_owned()),
                to: (*to).to_owned(),
            });
            ResourceChange::WingetUpgrade(WingetUpgradeChange::Upgrade {
                scope: lusid_operation::operations::winget::WingetScope::User,
                packages: packages.collect(),
            })
        };
        let teams = (
            "Microsoft.Teams",
            "26304.1215.5447.8183",
            "26334.1708.5530.6563",
        );
        let terminal = ("Microsoft.WindowsTerminal", "1.25.3131.0", "1.25.3551.0");
        let held = approved(winget(&[teams, terminal]), false);

        assert_eq!(
            held.difference(&key(), Some(&winget(&[teams, terminal])), None, false),
            None
        );
        let newer = winget(&[
            teams,
            ("Microsoft.WindowsTerminal", "1.25.3131.0", "1.25.3601.0"),
        ]);
        assert_eq!(
            named(held.difference(&key(), Some(&newer), None, false)),
            (
                vec![
                    "Microsoft.WindowsTerminal 1.25.3131.0 -> 1.25.3601.0 (approved: 1.25.3131.0 \
                     -> 1.25.3551.0)"
                        .to_owned()
                ],
                false
            )
        );
        // A package that no longer waits, as one someone upgraded since,
        // is named too: the approved upgrade moved it.
        let fewer = held.difference(&key(), Some(&winget(&[teams])), None, false);
        assert_eq!(named(fewer).0.len(), 1);
    }

    /// An apply held to a change set that holds an upgrade of
    /// Homebrew's packages stops where a newer version has come since,
    /// and names the package with the version found and the version
    /// approved: the change gives its packages by the one seam every
    /// upgrade's does.
    #[test]
    fn an_apply_held_to_an_upgrade_of_homebrew_s_stops_where_a_newer_version_has_appeared_and_names_the_package()
     {
        let brew = |packages: &[(&str, &str, &str)]| {
            let packages = packages.iter().map(|(package, from, to)| Waiting {
                package: (*package).to_owned(),
                from: Some((*from).to_owned()),
                to: (*to).to_owned(),
            });
            ResourceChange::BrewUpgrade(BrewUpgradeChange::Upgrade {
                packages: packages.collect(),
            })
        };
        let xz = ("formula/xz", "5.8.3 5.8.4", "5.8.5");
        let rustdesk = ("cask/rustdesk", "1.4.9", "1.5.4");
        let held = approved(brew(&[rustdesk, xz]), false);

        assert_eq!(
            held.difference(&key(), Some(&brew(&[rustdesk, xz])), None, false),
            None
        );
        let newer = brew(&[rustdesk, ("formula/xz", "5.8.3 5.8.4", "5.8.6")]);
        assert_eq!(
            named(held.difference(&key(), Some(&newer), None, false)),
            (
                vec!["formula/xz 5.8.3 5.8.4 -> 5.8.6 (approved: 5.8.3 5.8.4 -> 5.8.5)".to_owned()],
                false
            )
        );
        // A package someone pinned since is one the upgrade now leaves.
        let left = leaves("formula/xz", "5.8.3 5.8.4", "5.8.5");
        let pinned = held.difference(&key(), Some(&brew(&[rustdesk])), Some(&left), false);
        assert_eq!(
            named(pinned).0,
            [
                "formula/xz stays at 5.8.3 5.8.4, where 5.8.5 waits (approved: 5.8.3 5.8.4 -> \
                 5.8.5)"
            ]
        );
    }

    /// Where the preview found nothing waiting, an upgrade the apply
    /// finds names every package that waits as not approved. Where one
    /// was approved and nothing waits now, it names every package that
    /// was approved, but as a prediction, whose change that is not
    /// needed is as approved. The mark is the one the difference would
    /// have held with no package named.
    #[test]
    fn an_upgrade_where_none_was_approved_names_each_package_that_waits_and_none_where_one_was_names_each_that_was_approved()
     {
        let curl = ("curl:amd64", Some("8.14.1-1"), "8.14.1-2");
        let none_approved =
            |follows_a_change| answered(Answer::NoChange {}, follows_a_change, Vec::new());

        for predicted in [false, true] {
            let found = upgrade(&[curl]);
            let difference = none_approved(predicted).difference(&key(), Some(&found), None, false);
            assert_eq!(
                named(difference),
                (
                    vec!["curl:amd64 8.14.1-1 -> 8.14.1-2 (not approved)".to_owned()],
                    predicted
                )
            );
        }

        let held = approved(upgrade(&[curl]), false);
        assert_eq!(
            named(held.difference(&key(), None, None, false)),
            (
                vec!["curl:amd64 waits no longer (approved: 8.14.1-1 -> 8.14.1-2)".to_owned()],
                false
            )
        );
        let held = approved(upgrade(&[curl]), true);
        assert_eq!(held.difference(&key(), None, None, false), None);

        // An upgrade the preview could not probe is asked about as any
        // unknown is, and names no package here.
        let unknown = answered(
            Answer::Unknown {
                waits_on: Vec::new(),
            },
            true,
            Vec::new(),
        );
        assert_eq!(
            unknown.difference(&key(), Some(&upgrade(&[curl])), None, false),
            Some(Difference::WasUnknown {})
        );
    }

    /// What an apply would leave of an upgrade's atom where the upgrade
    /// leaves `package` at `at` while `waits` waits.
    fn leaves(package: &str, at: &str, waits: &str) -> Left {
        Left::Packages(vec![LeftPackage {
            package: package.to_owned(),
            at: at.to_owned(),
            waits: waits.to_owned(),
            reason: None,
        }])
    }

    /// An apply is held to the packages an upgrade leaves, which the
    /// change set holds beside the answer. A package that has come to
    /// be left since the preview is a difference that names it, though
    /// the upgrade found is the one approved, and though none was
    /// approved and none is found. So is one that was left and is not
    /// now, and one the upgrade was approved to move and now leaves.
    /// The packages left as approved are no difference. An atom the
    /// preview could not probe held none to compare.
    #[test]
    fn an_upgrade_that_leaves_other_packages_than_were_approved_is_a_difference_that_names_each_though_the_change_is_the_one_approved()
     {
        let curl = ("curl:amd64", Some("8.14.1-1"), "8.14.1-2");
        let tar = leaves("tar:amd64", "1.35", "1.36");
        let comes_to_be_left = "tar:amd64 stays at 1.35, where 1.36 waits (not approved)";
        let with_left = |mut approved: Approved, left: &Left| {
            let answer = approved.answers.get_mut(&key()).expect("the answer");
            answer.left_offline = Some(left.clone());
            approved
        };

        // The approved upgrade, and a package it has come to leave.
        let held = approved(upgrade(&[curl]), false);
        let found = upgrade(&[curl]);
        assert_eq!(
            named(held.difference(&key(), Some(&found), Some(&tar), false)),
            (vec![comes_to_be_left.to_owned()], false)
        );
        // Nothing waited and nothing waits, as a prediction or not.
        for predicted in [false, true] {
            let held = answered(Answer::NoChange {}, predicted, Vec::new());
            assert_eq!(
                named(held.difference(&key(), None, Some(&tar), false)),
                (vec![comes_to_be_left.to_owned()], predicted)
            );
        }

        // Left as approved, beside the approved upgrade and beside none.
        let held = with_left(approved(upgrade(&[curl]), false), &tar);
        assert_eq!(
            held.difference(&key(), Some(&found), Some(&tar), false),
            None
        );
        let none = with_left(answered(Answer::NoChange {}, false, Vec::new()), &tar);
        assert_eq!(none.difference(&key(), None, Some(&tar), false), None);
        // It was left, and is not now: at another version, or not at all.
        let newer = leaves("tar:amd64", "1.35", "1.37");
        assert_eq!(
            named(held.difference(&key(), Some(&found), Some(&newer), false)).0,
            [
                "tar:amd64 stays at 1.35, where 1.37 waits (approved: stays at 1.35, where 1.36 waits)"
            ]
        );
        assert_eq!(
            named(none.difference(&key(), None, None, false)).0,
            ["tar:amd64 waits no longer (approved: stays at 1.35, where 1.36 waits)"]
        );

        // Approved to move, and left now: one package, named once.
        let moves_tar = approved(upgrade(&[("tar:amd64", Some("1.35"), "1.36")]), false);
        assert_eq!(
            named(moves_tar.difference(&key(), None, Some(&tar), false)).0,
            ["tar:amd64 stays at 1.35, where 1.36 waits (approved: 1.35 -> 1.36)"]
        );
        // A predicted upgrade that is not needed is as approved, and
        // so is one that named a package as left and finds nothing
        // waiting at all. One that leaves another package than approved
        // is not, and neither is an answer that was no prediction.
        let predicted = approved(upgrade(&[curl]), true);
        assert_eq!(predicted.difference(&key(), None, None, false), None);
        let predicted_left = with_left(approved(upgrade(&[curl]), true), &tar);
        assert_eq!(predicted_left.difference(&key(), None, None, false), None);
        // It goes on too where the package left is still the one named.
        let still_left = predicted_left.difference(&key(), None, Some(&tar), false);
        assert_eq!(still_left, None);
        let predicted_none = with_left(answered(Answer::NoChange {}, true, Vec::new()), &tar);
        assert_eq!(predicted_none.difference(&key(), None, None, false), None);
        assert_eq!(
            named(predicted.difference(&key(), None, Some(&tar), false)),
            (
                vec![
                    "curl:amd64 waits no longer (approved: 8.14.1-1 -> 8.14.1-2)".to_owned(),
                    comes_to_be_left.to_owned()
                ],
                true
            )
        );

        // The preview could not probe the atom: nothing was approved
        // to hold what it leaves to.
        let unknown = Answer::Unknown {
            waits_on: Vec::new(),
        };
        let unknown = answered(unknown, true, Vec::new());
        assert_eq!(unknown.difference(&key(), None, Some(&tar), false), None);
        // What a machine that is not booted leaves names no package,
        // and is read off the atom alone: it is no difference.
        let offline = answered(Answer::NoChange {}, false, Vec::new());
        assert_eq!(
            offline.difference(&key(), None, Some(&Left::Start), false),
            None
        );
    }

    /// Two values of one key that is not there, the second after the
    /// first: the preview read the second ahead of the first's write,
    /// with no key, and the apply reads it once that write has made the
    /// key. A registry write says nothing of the key, so the write the
    /// apply finds is the one approved, and one of other data is not.
    #[test]
    fn a_predicted_write_of_a_registry_value_whose_key_an_earlier_write_of_the_run_made_is_as_approved()
     {
        let place = Place {
            hive: Hive::User,
            key: "Software\\Example".into(),
            name: "second".into(),
        };
        let wanted = |data| RegistryResource::Present {
            place: place.clone(),
            data: RegistryData::Dword(data),
        };
        let change = |data, found| {
            let change = Registry::change(&wanted(data), &found).expect("a write");
            ResourceChange::Registry(change)
        };
        let held = approved(change(2, RegistryState::NoKey), true);

        let found = change(2, RegistryState::NotSet);
        assert_eq!(held.difference(&key(), Some(&found), None, true), None);
        let other = change(3, RegistryState::NotSet);
        assert_eq!(
            held.difference(&key(), Some(&other), None, true),
            Some(Difference::OtherChange { predicted: true })
        );
    }
}
