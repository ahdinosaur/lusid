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
/// {"atom":"file:/etc/motd","difference":{"NoChange":{"predicted":true}}}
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
    /// answer was unknown. It has no mark: the preview gave no answer.
    WasUnknown {},

    /// The atom's change fires the handlers of `item`, which the change
    /// set does not hold as they would fire: for the changes of these
    /// atoms. The atom's own change may be as approved, and may be of an
    /// earlier epoch than the one the handlers are due in. It has no mark.
    Handlers {
        /// The path of the item whose `on_change` would fire.
        item: PlanPath,
    },
}

impl Difference {
    /// Whether the approved answer was a prediction. `false` where there
    /// is no mark.
    fn predicted(&self) -> bool {
        match self {
            Difference::Change { predicted }
            | Difference::NoChange { predicted }
            | Difference::OtherChange { predicted } => *predicted,
            Difference::WasUnknown {} | Difference::Handlers { .. } => false,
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
            Difference::WasUnknown {} => {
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
