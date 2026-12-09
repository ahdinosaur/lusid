//! The managed set a run keeps on its machine, by its name.
//!
//! An entry of `lusid.toml` names its set, as `set = "wormfarm"`, and every
//! way in tells the worker that name, as `--set`. Entries that write one
//! name are one description: nothing else tells two apart. A name is the
//! machine's to keep unique, as a package's name is.

use std::{fmt, str::FromStr};

use thiserror::Error;

use lusid_plan::{ItemId, ItemIdError};

/// The name of a managed set, held to the rule on a plan item's `id`
/// ([`ItemId`]): the letters `a` to `z`, digits and `-`, one or more, the
/// first a letter or a digit. So it is one word on a command line and one
/// file's name, and holds no `.`, which leaves every suffix to the set's
/// format.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SetName(String);

/// Why a string is no set's name.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{name:?} is no set's name, which is held to the rule on an id: {error}")]
pub struct SetNameError {
    /// The string that was given as a set's name.
    pub name: String,

    /// What the rule on an id refuses in it.
    #[source]
    pub error: ItemIdError,
}

impl SetName {
    /// The name as it was written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SetName {
    type Err = SetNameError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        ItemId::new(name)
            .map(|_| SetName(name.to_owned()))
            .map_err(|error| SetNameError {
                name: name.to_owned(),
                error,
            })
    }
}

impl fmt::Display for SetName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_s_name_is_one_word_of_an_id_s_alphabet() {
        for name in ["wormfarm", "wormfarm-nas", "infra-desk-system", "9", "a-"] {
            let set: SetName = name.parse().unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(set.as_str(), name);
        }
    }

    #[test]
    fn a_name_off_an_id_s_alphabet_is_refused_and_named() {
        // A `.` would take a suffix of the set's file, a `/` would lead
        // out of the sets' directory, and a capital would let two names
        // differ by case alone.
        let refused = [
            ("", ItemIdError::Empty),
            ("-wormfarm", ItemIdError::Start { found: '-' }),
            ("Wormfarm", ItemIdError::Start { found: 'W' }),
            ("worm.farm", ItemIdError::Character { found: '.' }),
            ("../etc", ItemIdError::Start { found: '.' }),
            ("worm/farm", ItemIdError::Character { found: '/' }),
            ("worm_farm", ItemIdError::Character { found: '_' }),
            ("worm farm", ItemIdError::Character { found: ' ' }),
        ];
        for (name, why) in refused {
            let error = name
                .parse::<SetName>()
                .expect_err(&format!("{name:?} is refused"));
            assert_eq!(error.error, why, "{name:?}");
            assert!(
                error.to_string().contains(&format!("{name:?}")),
                "the refusal names {name:?}: {error}"
            );
        }
    }
}
