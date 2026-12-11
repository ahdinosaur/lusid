//! What a run on a locked machine refuses before any probe: a fetch of
//! its plan that is not pinned, and a source of apt's that the machine
//! holds and its lock does not.
//!
//! Each resource type says what its atom fetches
//! ([`Fetch`](lusid_resource::Fetch)), and the core asks it of what the
//! run covers ([`Run::pinned_to`](crate::run::Run::pinned_to)). The
//! machine's sources are the driver's to read (`sources::of_the_machine`)
//! and the lock's to compare (`Lock::not_held`).

use std::fmt;

use lusid_plan::ItemPlace;
use lusid_resource::{AtomKey, NotPinned};

use crate::sources::Source;

/// An item of the plan that a run covers and whose fetch is not pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unpinned {
    /// The item: its path, and its plan file.
    pub item: ItemPlace,

    /// The atom of the item that fetches, by its key.
    pub atom: AtomKey,

    /// Why its fetch is not pinned, and what would pin it.
    pub why: NotPinned,
}

impl fmt::Display for Unpinned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.item, self.atom, self.why)
    }
}

/// The message of a run that `fetches` and `sources` ended. One of the
/// two is never empty.
pub(crate) fn format_not_pinned(fetches: &[Unpinned], sources: &[Source]) -> String {
    debug_assert!(
        !(fetches.is_empty() && sources.is_empty()),
        "a run is refused for a fetch or for a source"
    );
    let mut message = String::from("this machine is locked");
    if !fetches.is_empty() {
        let fetches: Vec<String> = fetches.iter().map(Unpinned::to_string).collect();
        message.push_str(&format!(
            ", and the plan holds a fetch that is not pinned: {}",
            fetches.join("; ")
        ));
    }
    if !sources.is_empty() {
        let sources: Vec<String> = sources.iter().map(Source::to_string).collect();
        message.push_str(&format!(
            ", and the machine holds a source of apt's that its lock does not hold: {}",
            sources.join("; ")
        ));
    }
    message.push_str(". Nothing was probed");
    if !fetches.is_empty() {
        message.push_str(
            ". Pin each fetch as its line says, or leave its item to another run: name the rest \
             of the plan with `--select`",
        );
    }
    if !sources.is_empty() {
        message.push_str(
            ". Write each source into the lock as a `[[source]]`, or take it off the machine",
        );
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refusal_names_each_source_and_says_what_to_do_with_it() {
        let sources = [Source {
            uri: "https://apt.example.com/tools".into(),
            suite: "stable".into(),
            snapshot: None,
        }];
        assert_eq!(
            format_not_pinned(&[], &sources),
            "this machine is locked, and the machine holds a source of apt's that its lock \
             does not hold: https://apt.example.com/tools stable. Nothing was probed. Write \
             each source into the lock as a `[[source]]`, or take it off the machine"
        );
    }
}
