//! The side of a description a run applies: the machine's, or a user's.
//!
//! A description for a machine with two accounts is applied twice. Each
//! run is told its side, applies the atoms of that side, and leaves each
//! atom of the other, saying so as it opens ([`AppUpdate::RunLeaves`]).
//! An atom's side is read from the plan alone: it is the machine's where
//! the atom is probed or changed under `sudo`, and the user's where it is
//! neither.
//!
//! [`AppUpdate::RunLeaves`]: crate::AppUpdate::RunLeaves

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A side of a description. A run told none applies both, on Linux and
/// on a Mac. On Windows a run is told none, and applies the side the
/// rights of its worker give.
///
/// On the wire, and in a machine's entry and the worker's `--side`:
/// `"machine"` or `"user"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    /// The machine's: what needs root, kept in a set of the machine's.
    Machine,

    /// The user's: what needs no root, kept in a set of the user's own.
    User,
}

impl Side {
    /// The word a machine's entry and the worker's `--side` write.
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Machine => "machine",
            Side::User => "user",
        }
    }

    /// The side a run of this one leaves.
    pub fn other(self) -> Side {
        match self {
            Side::Machine => Side::User,
            Side::User => Side::Machine,
        }
    }

    /// The side as a reader says it to a person: `the machine's side`.
    pub fn words(self) -> &'static str {
        match self {
            Side::Machine => "the machine's side",
            Side::User => "the user's side",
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
#[error(
    "the side {word:?} is none lusid knows: a run is told \"machine\" or \"user\", or no side, which applies both"
)]
pub struct SideError {
    /// The word as it was written.
    pub word: String,
}

impl FromStr for Side {
    type Err = SideError;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        match word {
            "machine" => Ok(Side::Machine),
            "user" => Ok(Side::User),
            _ => Err(SideError {
                word: word.to_owned(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_side_reads_from_its_word_and_is_written_as_it_and_any_other_word_is_refused_by_name() {
        for (word, side) in [("machine", Side::Machine), ("user", Side::User)] {
            assert_eq!(word.parse(), Ok(side));
            assert_eq!(side.to_string(), word);
            assert_eq!(serde_json::to_string(&side).unwrap(), format!("{word:?}"));
            assert_eq!(side.other().other(), side);
            assert_ne!(side.other(), side);
        }
        for word in ["", "User", "root", "both"] {
            let error = word.parse::<Side>().expect_err("no side");
            assert!(error.to_string().contains(&format!("{word:?}")), "{error}");
        }
    }
}
