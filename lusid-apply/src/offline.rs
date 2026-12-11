//! What a run on a machine that is not booted refuses before any probe:
//! the items of its plan that cannot be applied there.
//!
//! A worker is told that its machine is offline, by `--offline`, and
//! detects nothing. Each resource type and each operation says what it
//! does offline ([`Offline`](lusid_resource::Offline)), and the core asks
//! it of what the run covers ([`Run::start`](crate::run::Run::start)).

use std::fmt;

use lusid_plan::ItemPlace;
use lusid_resource::AtomKey;

/// Whether the machine a run is on is booted, as the worker was told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Machine {
    /// A machine that runs: every item applies.
    Live,

    /// A root no machine is booted from. An item that cannot be applied
    /// there ends the run before any probe, and a run held to a change
    /// set asks nobody about a change its preview could not know.
    Offline,
}

/// What of an item cannot be applied: offline, or by a user's own run
/// ([`NeedsRoot`](crate::NeedsRoot)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefusedPart {
    /// An atom of the item, by its key.
    Atom(AtomKey),

    /// An operation of the item's `on_change`, as it is shown.
    OnChange(String),
}

/// An item of the plan that a run covers and that cannot be applied to a
/// machine that is not booted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedOffline {
    /// The item: its path, and its plan file.
    pub item: ItemPlace,

    /// What of the item cannot be applied.
    pub part: RefusedPart,
}

impl fmt::Display for RefusedOffline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.part {
            RefusedPart::Atom(key) => write!(f, "{} ({key})", self.item),
            RefusedPart::OnChange(operation) => {
                write!(f, "{} (its on_change operation {operation})", self.item)
            }
        }
    }
}

/// The message of a run that `refused` ended.
pub(crate) fn format_refused_offline(refused: &[RefusedOffline]) -> String {
    let items: Vec<String> = refused.iter().map(RefusedOffline::to_string).collect();
    format!(
        "this machine is not booted, and the plan holds what cannot be applied to one: {}. \
         Nothing was probed. Leave each to the live machine: name the rest of the plan with \
         `--select`",
        items.join("; ")
    )
}
