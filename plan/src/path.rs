//! A plan item's `id`, and the path that says where an atom is declared.

use std::{fmt, str::FromStr};

use displaydoc::Display;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The character between the ids of a written path. No `id` holds it, so a
/// written path reads one way.
const SEPARATOR: char = '/';

/// A plan item's `id`, as the rule on an `id` allows it: the letters `a` to
/// `z`, digits and `-`, one or more, the first a letter or a digit. So no
/// two ids differ by case alone, or by a `_` where the other has a `-`.
///
/// The rule keeps every other character out of an `id`, and so out of a
/// written path, but for the `/` that joins a path's ids. A written key can
/// be told apart from both by holding one, as the `:` of `apt:curl`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ItemId(String);

/// Why a string is no `id`.
#[derive(Debug, Clone, PartialEq, Eq, Error, Display)]
pub enum ItemIdError {
    /// an id cannot be empty
    Empty,

    /// an id starts with a letter of a to z or a digit, not {found:?}
    Start { found: char },

    /// an id holds only the letters a to z, digits and "-", not {found:?}
    Character { found: char },
}

impl ItemId {
    /// Read `id` as an `id`, or say what the rule refuses in it.
    pub fn new(id: impl Into<String>) -> Result<Self, ItemIdError> {
        let id = id.into();
        let first = id.chars().next().ok_or(ItemIdError::Empty)?;
        if !matches!(first, 'a'..='z' | '0'..='9') {
            return Err(ItemIdError::Start { found: first });
        }
        match id
            .chars()
            .find(|character| !matches!(character, 'a'..='z' | '0'..='9' | '-'))
        {
            Some(found) => Err(ItemIdError::Character { found }),
            None => Ok(Self(id)),
        }
    }

    /// The `id` as it was written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for ItemId {
    type Error = ItemIdError;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        Self::new(id)
    }
}

impl From<ItemId> for String {
    fn from(id: ItemId) -> Self {
        id.0
    }
}

/// Where an atom is declared: the ids of the plan calls above it, outermost
/// first, then the `id` of the item that made it. The atoms of one item
/// share its path, and a call's own path stands for everything under it.
///
/// Written as one string, a path is its ids joined by `/`, as
/// `web/nginx/conf`. No `id` holds a `/`, so the string reads one way, and
/// it is how a path goes on the wire.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PlanPath(Vec<ItemId>);

/// invalid path "{path}": {error}
#[derive(Debug, Clone, PartialEq, Eq, Error, Display)]
pub struct PlanPathError {
    path: String,
    #[source]
    error: ItemIdError,
}

impl PlanPath {
    /// The path of the item `item` of the plan that `calls` reach from the
    /// root, outermost first. An item of the root plan has no calls.
    pub fn new(calls: &[ItemId], item: ItemId) -> Self {
        let mut ids = calls.to_vec();
        ids.push(item);
        Self(ids)
    }

    /// Every id of the path, outermost first: the calls, then the item.
    pub fn ids(&self) -> &[ItemId] {
        &self.0
    }

    /// The `id` of the item the path names, its last.
    pub fn item(&self) -> &ItemId {
        self.0.last().expect("a path holds its item's id")
    }
}

impl fmt::Display for PlanPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, id) in self.0.iter().enumerate() {
            if index > 0 {
                write!(f, "{SEPARATOR}")?;
            }
            write!(f, "{id}")?;
        }
        Ok(())
    }
}

impl FromStr for PlanPath {
    type Err = PlanPathError;

    fn from_str(path: &str) -> Result<Self, Self::Err> {
        path.split(SEPARATOR)
            .map(ItemId::new)
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
            .map_err(|error| PlanPathError {
                path: path.to_string(),
                error,
            })
    }
}

impl TryFrom<String> for PlanPath {
    type Error = PlanPathError;

    fn try_from(path: String) -> Result<Self, Self::Error> {
        path.parse()
    }
}

impl From<PlanPath> for String {
    fn from(path: PlanPath) -> Self {
        path.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(id: &str) -> ItemId {
        ItemId::new(id).expect("the test's id is one the rule allows")
    }

    #[test]
    fn an_id_holds_lowercase_letters_digits_and_hyphens_and_starts_with_a_letter_or_a_digit() {
        for allowed in ["a", "0", "nginx-conf", "2nd-disk", "conf-", "named-alice-2"] {
            assert_eq!(
                ItemId::new(allowed).map(String::from).as_deref(),
                Ok(allowed)
            );
        }
        let refused = [
            ("", ItemIdError::Empty),
            ("-conf", ItemIdError::Start { found: '-' }),
            ("_conf", ItemIdError::Start { found: '_' }),
            (".", ItemIdError::Start { found: '.' }),
            ("..", ItemIdError::Start { found: '.' }),
            ("first.last", ItemIdError::Character { found: '.' }),
            ("a b", ItemIdError::Character { found: ' ' }),
            ("a\tb", ItemIdError::Character { found: '\t' }),
            ("caf\u{e9}", ItemIdError::Character { found: '\u{e9}' }),
            ("getty@tty1", ItemIdError::Character { found: '@' }),
        ];
        for (text, error) in refused {
            assert_eq!(ItemId::new(text), Err(error), "{text:?}");
        }
    }

    /// So no two ids differ by case alone, or by a `_` where the other has
    /// a `-`.
    #[test]
    fn an_id_with_a_capital_or_an_underscore_is_refused_by_an_error_that_names_it() {
        for (text, error, said) in [
            (
                "Web",
                ItemIdError::Start { found: 'W' },
                "an id starts with a letter of a to z or a digit, not 'W'",
            ),
            (
                "named-Alice",
                ItemIdError::Character { found: 'A' },
                "an id holds only the letters a to z, digits and \"-\", not 'A'",
            ),
            (
                "state_dir",
                ItemIdError::Character { found: '_' },
                "an id holds only the letters a to z, digits and \"-\", not '_'",
            ),
        ] {
            assert_eq!(error.to_string(), said);
            assert_eq!(ItemId::new(text), Err(error), "{text:?}");
        }
    }

    /// What the written forms rest on: a `/` joins the ids of a path, and
    /// a character no `id` holds, as a `:`, tells a written key from one.
    #[test]
    fn no_id_holds_the_slash_that_joins_a_path_or_the_colon_of_a_written_key() {
        assert_eq!(
            ItemId::new("web/conf"),
            Err(ItemIdError::Character { found: '/' })
        );
        assert_eq!(
            ItemId::new("apt:curl"),
            Err(ItemIdError::Character { found: ':' })
        );
        let error = "file:/etc/hosts"
            .parse::<PlanPath>()
            .expect_err("a written key reads as no path");
        assert_eq!(error.error, ItemIdError::Character { found: ':' });
    }

    #[test]
    fn a_path_is_written_as_its_ids_joined_by_slashes_and_reads_back_the_same() {
        let path = PlanPath::new(&[id("web"), id("nginx")], id("conf"));
        assert_eq!(path.to_string(), "web/nginx/conf");
        assert_eq!("web/nginx/conf".parse(), Ok(path.clone()));
        assert_eq!(path.item(), &id("conf"));
        assert_eq!(path.ids(), [id("web"), id("nginx"), id("conf")]);

        let top = PlanPath::new(&[], id("conf"));
        assert_eq!(top.to_string(), "conf");
        assert_eq!("conf".parse(), Ok(top));
    }

    #[test]
    fn a_string_with_an_empty_part_is_no_path() {
        for text in ["", "/", "/web", "web/", "web//conf"] {
            let error = text
                .parse::<PlanPath>()
                .expect_err("an empty part is no id");
            assert_eq!(error.error, ItemIdError::Empty, "{text:?}");
            assert!(error.to_string().contains(&format!("{text:?}")), "{error}");
        }
    }

    #[test]
    fn a_written_path_with_a_capital_or_an_underscore_in_a_part_is_no_path() {
        for (text, error) in [
            ("Web/conf", ItemIdError::Start { found: 'W' }),
            ("web/Conf", ItemIdError::Start { found: 'C' }),
            ("web/nginx_conf", ItemIdError::Character { found: '_' }),
            ("state_dir", ItemIdError::Character { found: '_' }),
        ] {
            let refused = text
                .parse::<PlanPath>()
                .expect_err("a part with a capital or a `_` is no id");
            assert_eq!(refused.error, error, "{text:?}");
        }
    }

    #[test]
    fn a_path_goes_on_the_wire_as_its_written_form() {
        let path = PlanPath::new(&[id("web")], id("conf"));
        let wire = serde_json::to_value(&path).expect("a path serializes");
        assert_eq!(wire, serde_json::json!("web/conf"));
        assert_eq!(serde_json::from_value::<PlanPath>(wire).ok(), Some(path));
        assert!(serde_json::from_value::<PlanPath>(serde_json::json!("web//conf")).is_err());
        assert!(serde_json::from_value::<ItemId>(serde_json::json!("a/b")).is_err());
    }
}
