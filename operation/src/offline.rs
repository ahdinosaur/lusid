//! What a resource type or an operation does on a machine that is not
//! booted: a root, a directory that holds a root file system with no
//! machine booted from it. And what a run leaves of an atom ([`Left`]),
//! there or on a live machine.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The answer a resource type gives for one of its atoms, or an operation
/// family for one of its operations, on a machine that is not booted.
///
/// It is a pure function of the atom or the operation: nothing is read
/// off the machine. The worker is told that its machine is offline, and
/// asks each atom its run covers, and each `on_change` operation those
/// atoms can fire, before any probe.
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// What an atom wants and its run does not give it, so that the run
/// leaves it: no change is made for it, and the atom is not as wanted
/// either. A run says so beside the atom, in its events and in a
/// preview's change set, and no reader shows such an atom as one that is
/// as wanted.
///
/// A machine that is not booted leaves what needs one that runs
/// ([`Offline::InPart`]), read off the atom alone. An upgrade leaves the
/// packages its probe found waiting that it does not move.
///
/// On the wire a case that holds nothing is its name, as `"Start"`, and
/// the packages are `{"Packages":[{"package":"lib-shared:all","at":"1.0","waits":"2.0"}]}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Left {
    /// A unit is wanted running. Nothing can start where no machine is
    /// booted, so whether the unit runs is neither read nor changed.
    Start,

    /// An upgrade of every package its manager holds leaves each of
    /// these where it is, though a newer version waits. In the order of
    /// the names, and never empty.
    ///
    /// Note(cc): it holds no reason. apt gives none as data: a newer
    /// version that would have another package removed, a hold and a
    /// version that cannot be installed read alike. Each package
    /// Homebrew's item names is a pinned one, so its type says the
    /// reason. The trigger to add a reason is the first manager that
    /// gives more than one as data.
    Packages(Vec<LeftPackage>),
}

/// One package an upgrade leaves where it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftPackage {
    /// The package, as its manager's version list names it:
    /// `lib-shared:all`.
    pub package: String,

    /// The version it stays at, which is the one installed.
    pub at: String,

    /// The version that waits for it.
    pub waits: String,
}

/// `lib-shared:all stays at 1.0, where 2.0 waits`.
impl fmt::Display for LeftPackage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let LeftPackage { package, at, waits } = self;
        write!(f, "{package} stays at {at}, where {waits} waits")
    }
}

/// One line that names every package, as an upgrade's change does: the
/// type cuts none.
impl fmt::Display for Left {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Left::Start => write!(
                f,
                "not started: nothing can start on a machine that is not booted"
            ),
            Left::Packages(packages) => {
                let named: Vec<String> = packages.iter().map(LeftPackage::to_string).collect();
                write!(f, "not upgraded: {}", named.join(", "))
            }
        }
    }
}
