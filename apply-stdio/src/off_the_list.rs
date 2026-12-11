//! What a run on a listed machine holds that the machine's list does not
//! allow, as the core decides it and the final event holds it.

use std::fmt;

use serde::{Deserialize, Serialize};

use lusid_plan::PlanPath;
use lusid_resource::{AtomKey, ChangeKind};

/// One thing of a run that its machine's list does not allow. A run that
/// holds one is refused whole, and its final event holds each, never
/// cut: each is a thing a person has to mend, in the description or in
/// the list.
///
/// On the wire:
///
/// ```json
/// {"Change":{"key":"file:/etc/motd","kind":"Added"}}
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OffTheList {
    /// An atom would change, and the list holds no kind of that key and
    /// that change.
    Change { key: AtomKey, kind: ChangeKind },

    /// A thing lusid made that the plan stopped naming would be removed,
    /// and the list holds no kind of that key and that change. `key` is
    /// of no atom of the tree.
    Removal { key: AtomKey, kind: ChangeKind },

    /// The change at `by` takes the thing of `key` with its own, as a
    /// package's removal takes each package that needs it, and the list
    /// does not hold `key` as removed.
    Taken { key: AtomKey, by: AtomKey },

    /// The `on_change` handlers of `item` would fire, for `atoms`. No
    /// list allows a handler.
    Handlers { item: PlanPath, atoms: Vec<AtomKey> },

    /// Nothing says whether the atom would change: it waits on
    /// `waits_on`, or its probe failed and `waits_on` is empty. No list
    /// allows what cannot be probed.
    Unknown {
        key: AtomKey,
        waits_on: Vec<AtomKey>,
    },

    /// A `command` atom, whose probe runs the plan's own words. No list
    /// allows one, and it was not probed.
    Command { key: AtomKey },

    /// A change at the list's own file, or at a directory above it. No
    /// list allows one.
    ListFile { key: AtomKey },
}

impl fmt::Display for OffTheList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let word = |kind: &ChangeKind| match kind {
            ChangeKind::Added => "added",
            ChangeKind::Removed => "removed",
            ChangeKind::Modified => "modified",
        };
        match self {
            OffTheList::Change { key, kind } => write!(f, "{key} would be {}", word(kind)),
            OffTheList::Removal { key, kind } => write!(
                f,
                "{key}, which the plan stopped naming, would be {}",
                word(kind)
            ),
            OffTheList::Taken { key, by } => {
                write!(f, "{key} would be removed with the change at {by}")
            }
            OffTheList::Handlers { item, atoms } => {
                let atoms: Vec<String> = atoms.iter().map(ToString::to_string).collect();
                write!(
                    f,
                    "the on_change of {item} would fire, for {}: no list allows a handler",
                    atoms.join(", ")
                )
            }
            OffTheList::Unknown { key, waits_on } if waits_on.is_empty() => write!(
                f,
                "{key} could not be probed: no list allows what cannot be probed"
            ),
            OffTheList::Unknown { key, waits_on } => {
                let waits_on: Vec<String> = waits_on.iter().map(ToString::to_string).collect();
                write!(
                    f,
                    "{key} cannot be probed until {} is applied: no list allows what cannot be probed",
                    waits_on.join(", ")
                )
            }
            OffTheList::Command { key } => write!(
                f,
                "{key} is a command, whose probe runs the plan's own words: no list allows one"
            ),
            OffTheList::ListFile { key } => write!(
                f,
                "{key} is the list's own file or a directory above it: no list allows a change there"
            ),
        }
    }
}

/// Which check of a listed machine's run refused it.
///
/// On the wire: `{"Whole":{}}`, `{"Removals":{}}` or
/// `{"Epoch":{"resource_epoch":1}}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ListCheck {
    /// The check of the whole change set, before the first operation and
    /// before any ask about a change: nothing was removed, and no
    /// operation ran.
    Whole {},

    /// The check of an apply's removals as it read them again, ahead of
    /// the first epoch: nothing was removed, and no operation ran.
    Removals {},

    /// The check of an epoch as the apply found it, zero-based, before
    /// that epoch's first operation: the removals and the epochs before
    /// it stay made.
    Epoch { resource_epoch: usize },
}
