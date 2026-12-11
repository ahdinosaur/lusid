//! Whose a run is: the machine's, or one user's own.
//!
//! A worker is told, by `--side`, and reads it off nothing: as `sudo`
//! is built, a machine does not say without a password whether its
//! `sudo` grants a user anything. A
//! run told nothing is the machine's, and keeps the machine's set, which
//! is root's. A run told it is a user's keeps a set of that user's own,
//! under their state directory ([`Sets::of_a_user`](crate::Sets)),
//! starts no `sudo`, and is refused each thing it holds that needs root,
//! before any probe ([`Run::of_a_user`](crate::run::Run::of_a_user)).

use std::{fmt, str::FromStr};

use thiserror::Error;

use lusid_plan::ItemPlace;
use lusid_resource::AtomKey;

use crate::offline::RefusedPart;

/// The side of a description a run was told is its own. A run told none
/// applies the whole description as the machine's.
///
/// Note(cc): one word today. How a person who applies a description's
/// two sides in two runs says the machine's is not chosen yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The user's: what needs no root, kept in a set of the user's own.
    User,
}

impl Side {
    /// The word a machine's entry and the worker's `--side` write.
    pub fn as_str(self) -> &'static str {
        match self {
            Side::User => "user",
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A word that names no side.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error("the side {word:?} is none lusid knows: the one side a run is told is \"user\"")]
pub struct SideError {
    /// The word as it was written.
    pub word: String,
}

impl FromStr for Side {
    type Err = SideError;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        match word {
            "user" => Ok(Side::User),
            _ => Err(SideError {
                word: word.to_owned(),
            }),
        }
    }
}

/// A thing a user's run holds that needs root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeedsRoot {
    /// A part of an item the run covers: an atom that is probed or
    /// changed under `sudo`, or an `on_change` operation that runs under
    /// it.
    Item {
        /// The item: its path, and its plan file.
        item: ItemPlace,
        /// What of the item needs root.
        part: RefusedPart,
    },

    /// A thing the run's set says to remove under `sudo`, by its key. No
    /// user's run records one, so the set was written another way.
    Removal {
        /// The key of the thing.
        key: AtomKey,
    },
}

impl fmt::Display for NeedsRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NeedsRoot::Item {
                item,
                part: RefusedPart::Atom(key),
            } => write!(f, "{item} ({key})"),
            NeedsRoot::Item {
                item,
                part: RefusedPart::OnChange(operation),
            } => write!(f, "{item} (its on_change operation {operation})"),
            NeedsRoot::Removal { key } => {
                write!(f, "{key}, which the run's set says to remove under sudo")
            }
        }
    }
}

/// The message of a user's run that `needs` ended.
pub(crate) fn format_needs_root(needs: &[NeedsRoot]) -> String {
    let named: Vec<String> = needs.iter().map(NeedsRoot::to_string).collect();
    format!(
        "this run is a user's own (`--side user`), which starts no sudo, and it holds what \
         needs root: {}. Nothing was probed. Leave each to a run of the machine's side: take \
         it out of this description, or name the rest of the plan with `--select`",
        named.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_side_reads_from_its_word_and_any_other_word_is_refused_by_name() {
        assert_eq!("user".parse(), Ok(Side::User));
        assert_eq!(Side::User.to_string(), "user");
        for word in ["", "User", "machine", "root"] {
            let error = word.parse::<Side>().expect_err("no side");
            assert!(error.to_string().contains(&format!("{word:?}")), "{error}");
        }
    }
}
