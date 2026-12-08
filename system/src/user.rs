//! A user as a plan reads one: the name, the home and the primary group.
//!
//! A machine's entry in `lusid.toml` may declare one, and that is the one a plan
//! reads. Nothing here reads a user off a machine: the worker of a run is handed
//! the declared one, and acts as whoever it runs as.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::is_one_spelling;

/// Read from text, a user is held to [`UserError`]'s rules, so one that is
/// read is one a plan can build on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "Declared")]
pub struct User {
    pub name: String,
    /// Held to what a target path is: a plan builds the paths it writes from
    /// it, so a home outside that rule gives no path a plan may write.
    pub home: PathBuf,
    pub primary_group: String,
}

/// Why a declared user is refused, by the key at fault.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UserError {
    /// The name is the empty string. Write the user's name.
    #[error("a user's `name` is empty")]
    EmptyName,

    /// The primary group is the empty string. Write the group's name.
    #[error("a user's `primary_group` is empty")]
    EmptyPrimaryGroup,

    /// The home does not start at `/`. Write it from the root.
    #[error("a user's `home` {home:?} must be absolute")]
    HomeNotAbsolute { home: PathBuf },

    /// The home is absolute and [`is_one_spelling`] refuses it. Write the
    /// path with no `.` or `..` part, no `//` and no `/` at its end.
    #[error(
        "a user's `home` {home:?} must be spelled one way: no `.` or `..` part, no empty part and no `/` at its end"
    )]
    HomeNotOneSpelling { home: PathBuf },
}

/// A user as its text holds it, before its rules are held.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    name: String,
    home: PathBuf,
    primary_group: String,
}

impl TryFrom<Declared> for User {
    type Error = UserError;

    fn try_from(declared: Declared) -> Result<Self, Self::Error> {
        let Declared {
            name,
            home,
            primary_group,
        } = declared;
        if name.is_empty() {
            return Err(UserError::EmptyName);
        }
        if !home.is_absolute() {
            return Err(UserError::HomeNotAbsolute { home });
        }
        if !home.to_str().is_some_and(is_one_spelling) {
            return Err(UserError::HomeNotOneSpelling { home });
        }
        if primary_group.is_empty() {
            return Err(UserError::EmptyPrimaryGroup);
        }
        Ok(Self {
            name,
            home,
            primary_group,
        })
    }
}
