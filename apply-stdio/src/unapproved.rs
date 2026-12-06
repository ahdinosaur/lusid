//! What an apply held to a change set found other than the change set
//! approved, as the core decides it and the final event holds it.

use std::fmt;

use serde::{Deserialize, Serialize};

use lusid_plan::PlanPath;
use lusid_resource::AtomKey;

/// An atom that an apply found other than its change set approved.
///
/// On the wire:
///
/// ```json
/// {"atom":"file:/etc/motd","difference":{"OtherChange":{"predicted":true}}}
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
/// to the atom than the preview predicted. Where it is `false` the run
/// made no change before it probed the atom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Difference {
    /// The atom would change, and no change was approved.
    Change {
        /// See [`Difference`].
        predicted: bool,
    },

    /// The atom is as the plan wants it, and a change was approved. It is
    /// never of a prediction: a predicted change that turns out not to be
    /// needed is as approved. So it holds no mark on the wire, and its
    /// [`predicted`](Difference::predicted) is `false`.
    NoChange {},

    /// The atom would change another way than was approved.
    OtherChange {
        /// See [`Difference`].
        predicted: bool,
    },

    /// The atom would change, and the preview could not probe it, so its
    /// answer was unknown. It has no mark: the preview gave no answer.
    WasUnknown {},

    /// The atom's change fires the handlers of `item`, and no approval
    /// covers that: the change set does not hold the handlers for this
    /// atom with the operations they would fire with, and no yes to an ask
    /// covered the atom's change. An atom of the item whose firing of them
    /// is covered is not listed. The atom's own change may be as approved,
    /// and may be of an earlier epoch than the one the handlers are due
    /// in. It has no mark.
    Handlers {
        /// The path of the item whose `on_change` would fire.
        item: PlanPath,
    },
}

impl Difference {
    /// The difference's mark: whether the approved answer was a
    /// prediction. `None` where there is none, for an atom the preview
    /// could not probe and for handlers.
    pub fn predicted(&self) -> Option<bool> {
        match self {
            Difference::Change { predicted } | Difference::OtherChange { predicted } => {
                Some(*predicted)
            }
            Difference::NoChange {} => Some(false),
            Difference::WasUnknown {} | Difference::Handlers { .. } => None,
        }
    }
}

impl Unapproved {
    /// How many differences [`named`](Self::named) names before it counts
    /// the rest.
    const MAX_NAMED: usize = 8;

    /// `differences` in words, for a message or a line of a log: the
    /// first eight, each as its `Display`, then a count of the rest. So a
    /// list of any length makes a line a person can read. The final event
    /// holds every difference.
    pub fn named(differences: &[Unapproved]) -> String {
        let mut named: Vec<String> = differences
            .iter()
            .take(Self::MAX_NAMED)
            .map(Unapproved::to_string)
            .collect();
        if differences.len() > Self::MAX_NAMED {
            named.push(format!("and {} more", differences.len() - Self::MAX_NAMED));
        }
        named.join("; ")
    }
}

impl fmt::Display for Unapproved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let atom = &self.atom;
        match &self.difference {
            Difference::Change { .. } => {
                write!(f, "{atom} would change, where no change was approved")?
            }
            Difference::NoChange {} => {
                write!(f, "{atom} would not change, where a change was approved")?
            }
            Difference::OtherChange { .. } => {
                write!(f, "{atom} would change another way than was approved")?
            }
            Difference::WasUnknown {} => {
                write!(f, "{atom} would change, which the preview could not know")?
            }
            Difference::Handlers { item } => write!(
                f,
                "{atom} would fire the `on_change` of {item}, which was not approved as it would fire"
            )?,
        }
        if self.difference.predicted() == Some(true) {
            write!(f, " (a prediction, made ahead of an earlier change)")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unknown(id: usize) -> Unapproved {
        Unapproved {
            atom: AtomKey::new("command", format!("c{id}")),
            difference: Difference::WasUnknown {},
        }
    }

    #[test]
    fn named_names_the_first_eight_differences_and_counts_the_rest() {
        let eight: Vec<Unapproved> = (0..8).map(unknown).collect();
        let all_eight = Unapproved::named(&eight);
        assert_eq!(all_eight.matches("would change").count(), 8);
        assert!(!all_eight.contains("more"), "{all_eight}");

        let eleven: Vec<Unapproved> = (0..11).map(unknown).collect();
        assert_eq!(
            Unapproved::named(&eleven),
            format!("{all_eight}; and 3 more")
        );

        assert_eq!(
            Unapproved::named(&eight[..1]),
            "command:c0 would change, which the preview could not know"
        );
        assert_eq!(Unapproved::named(&[]), "");
    }
}
