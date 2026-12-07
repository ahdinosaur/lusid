//! What a resource type or an operation does on a machine that is not
//! booted: a root, a directory that holds a root file system with no
//! machine booted from it.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The answer a resource type gives for one of its atoms, or an operation
/// family for one of its operations, on a machine that is not booted.
///
/// It is a pure function of the atom or the operation: nothing is read
/// off the machine. The worker is told that its machine is offline, and
/// asks each atom its run covers, and each `on_change` operation those
/// atoms can fire, before any probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offline {
    /// It applies as on a live machine: its probe and its operations read
    /// and write files, or run a program that needs nothing running.
    AsLive,

    /// A part of it applies. What needs a running machine is left: its
    /// probe does not read that part, and no operation is made for it.
    /// `left` is what the atom wants of that part and so does not get,
    /// which a run shows beside the atom, and `None` where the atom wants
    /// nothing of it.
    InPart { left: Option<Left> },

    /// Nothing of it can be done, and nothing is lost by that: an
    /// operation that acts on what is running, where nothing runs. It is
    /// never started, and a run shows it as nothing to do.
    NothingToDo,

    /// It cannot be applied. A plan whose run covers it ends as a plan
    /// error that names its item, before any probe.
    PlanError,
}

/// What an atom wants that a machine that is not booted cannot be given,
/// so that the run leaves it: no change is made for it, and the atom is
/// not as wanted either. A run says so beside the atom, in its events and
/// in a preview's change set.
///
/// On the wire it is its name, as `"Start"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Left {
    /// A unit is wanted running. Nothing can start where no machine is
    /// booted, so whether the unit runs is neither read nor changed.
    Start,
}

impl fmt::Display for Left {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Left::Start => write!(
                f,
                "not started: nothing can start on a machine that is not booted"
            ),
        }
    }
}
