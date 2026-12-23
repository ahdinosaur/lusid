//! An atom's key: what the atom is on the machine.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The character between a written key's head and its name. No `id` and no
/// written path holds it, so a written key reads as neither.
const NAME_MARK: char = ':';

/// The character before the scope in a written key's head.
const SCOPE_MARK: char = '@';

/// The character before the aspect in a written key's head.
const ASPECT_MARK: char = '.';

/// How [`Scope::User`] is written. [`Scope::System`] is written as nothing.
const USER_SCOPE: &str = "user";

/// Which of a machine's sets of things a name is looked up in, for a type
/// where one name can be two things on one machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// The machine's own: the system's units, the system-wide flatpak
    /// installation, root's containers. Every type with one set of things,
    /// as a package or a file, is in this scope.
    System,

    /// That of the user the run is as: the units of that user's own systemd
    /// instance, that user's flatpak installation and rootless containers.
    User,
}

impl Scope {
    /// The scope of a thing that is the user's own where `user` is set, and
    /// the machine's where it is not.
    pub fn of_user(user: bool) -> Self {
        if user { Scope::User } else { Scope::System }
    }
}

/// What an atom is on the machine: its resource type, what names the thing
/// there, and the aspect of the thing where one item makes several atoms.
/// It is the atom's identity, equal between two runs and two machines, and
/// between two plans wherever the item that declares it stands. A type
/// that nothing on the machine names, as `command`, is the one exception:
/// its atom's name is its item's path, so it moves with the item.
///
/// Written as one string, a key is its head, a `:`, then its name:
/// `apt:curl`, `file.mode:/etc/nftables.conf`, `systemd@user:syncthing.service`.
///
/// - The head is the resource type, then `@user` for a thing in
///   [`Scope::User`], then `.` and the aspect where the atom has one. The
///   type and the aspect hold only the letters `a` to `z` and `-`, so the
///   head ends at the first `:`.
/// - The name is everything after that `:`, as it is, whatever it holds.
///
/// So the string reads one way, and it is how a key goes on the wire. A
/// written key always holds a `:`, which no `id` and no written path can.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AtomKey {
    resource_type: String,
    scope: Scope,
    aspect: Option<String>,
    name: String,
}

/// Why a string is no key.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AtomKeyError {
    /// The string holds no `:`, so nothing in it is a name. A key is a
    /// resource type, a `:` and a name, as `apt:curl`. A string with no `:`
    /// may be a path or an `id`.
    #[error("invalid key {key:?}: no \":\" between a resource type and a name")]
    NoName { key: String },

    /// What stands where the resource type does is not one: a type holds
    /// only the letters `a` to `z` and `-`, and starts with a letter.
    #[error("invalid key {key:?}: {found:?} is no resource type")]
    ResourceType { key: String, found: String },

    /// An `@` in the head is followed by something other than `user`, the
    /// one scope that is written. The machine's own scope is written as
    /// nothing.
    #[error("invalid key {key:?}: \"@{found}\" is no scope, only \"@user\" is")]
    Scope { key: String, found: String },

    /// What follows the `.` in the head is no aspect: an aspect holds only
    /// the letters `a` to `z` and `-`, and starts with a letter.
    #[error("invalid key {key:?}: {found:?} is no aspect")]
    Aspect { key: String, found: String },
}

/// Whether `word` can stand in a written key's head as a resource type or
/// an aspect: the letters `a` to `z` and `-`, one or more, the first a
/// letter. None of the head's marks is among them.
fn is_word(word: &str) -> bool {
    word.starts_with(|first: char| first.is_ascii_lowercase())
        && word
            .chars()
            .all(|character| character.is_ascii_lowercase() || character == '-')
}

impl AtomKey {
    /// The key of the thing `name` names among the things of
    /// `resource_type`, a [`ResourceType::ID`](crate::ResourceType::ID), in
    /// the machine's own scope and with no aspect.
    pub fn new(resource_type: &'static str, name: impl Into<String>) -> Self {
        debug_assert!(is_word(resource_type), "{resource_type:?}");
        Self {
            resource_type: resource_type.to_string(),
            scope: Scope::System,
            aspect: None,
            name: name.into(),
        }
    }

    /// The same key in `scope`.
    pub fn in_scope(mut self, scope: Scope) -> Self {
        self.scope = scope;
        self
    }

    /// The same key for one `aspect` of the thing, as a file's `mode`.
    pub fn with_aspect(mut self, aspect: &'static str) -> Self {
        debug_assert!(is_word(aspect), "{aspect:?}");
        self.aspect = Some(aspect.to_string());
        self
    }

    /// The resource type, as a plan names it after `@resource/`.
    pub fn resource_type(&self) -> &str {
        &self.resource_type
    }

    /// Which of the machine's sets of things the name is looked up in.
    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// Which aspect of the thing the atom holds, where its type makes
    /// several atoms for one thing. `None` is the thing itself: that it is
    /// there, and what it holds.
    pub fn aspect(&self) -> Option<&str> {
        self.aspect.as_deref()
    }

    /// What names the thing on the machine, within its type and scope.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for AtomKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.resource_type)?;
        if self.scope == Scope::User {
            write!(f, "{SCOPE_MARK}{USER_SCOPE}")?;
        }
        if let Some(aspect) = &self.aspect {
            write!(f, "{ASPECT_MARK}{aspect}")?;
        }
        write!(f, "{NAME_MARK}{}", self.name)
    }
}

impl FromStr for AtomKey {
    type Err = AtomKeyError;

    fn from_str(key: &str) -> Result<Self, Self::Err> {
        let (head, name) = key
            .split_once(NAME_MARK)
            .ok_or_else(|| AtomKeyError::NoName { key: key.into() })?;
        let (head, aspect) = match head.split_once(ASPECT_MARK) {
            Some((head, aspect)) => (head, Some(aspect)),
            None => (head, None),
        };
        let (resource_type, scope) = match head.split_once(SCOPE_MARK) {
            Some((resource_type, USER_SCOPE)) => (resource_type, Scope::User),
            Some((_, found)) => {
                return Err(AtomKeyError::Scope {
                    key: key.into(),
                    found: found.into(),
                });
            }
            None => (head, Scope::System),
        };
        if !is_word(resource_type) {
            return Err(AtomKeyError::ResourceType {
                key: key.into(),
                found: resource_type.into(),
            });
        }
        if let Some(found) = aspect.filter(|aspect| !is_word(aspect)) {
            return Err(AtomKeyError::Aspect {
                key: key.into(),
                found: found.into(),
            });
        }
        Ok(Self {
            resource_type: resource_type.into(),
            scope,
            aspect: aspect.map(Into::into),
            name: name.into(),
        })
    }
}

impl TryFrom<String> for AtomKey {
    type Error = AtomKeyError;

    fn try_from(key: String) -> Result<Self, Self::Error> {
        key.parse()
    }
}

impl From<AtomKey> for String {
    fn from(key: AtomKey) -> Self {
        key.to_string()
    }
}

/// The leaves of `trees`, in order.
#[cfg(test)]
pub(crate) fn leaves<Node>(trees: Vec<lusid_causality::CausalityTree<Node>>) -> Vec<Node> {
    fn collect<Node>(tree: lusid_causality::CausalityTree<Node>, out: &mut Vec<Node>) {
        match tree {
            lusid_causality::CausalityTree::Leaf { node, .. } => out.push(node),
            lusid_causality::CausalityTree::Branch { children, .. } => {
                for child in children {
                    collect(child, out);
                }
            }
        }
    }

    let mut out = Vec::new();
    for tree in trees {
        collect(tree, &mut out);
    }
    out
}

/// The written key of each atom `params` expands into, in the order the
/// type makes them, for an item declared at `web/item`.
#[cfg(test)]
pub(crate) fn written_keys<R: crate::ResourceType>(params: R::Params) -> Vec<String> {
    leaves(R::resources(params))
        .iter()
        .map(|atom| R::key(atom, &"web/item").to_string())
        .collect()
}

/// What each atom `params` expands into does on a machine that is not
/// booted, in the order the type makes them.
#[cfg(test)]
pub(crate) fn offline_answers<R: crate::ResourceType>(params: R::Params) -> Vec<crate::Offline> {
    leaves(R::resources(params))
        .iter()
        .map(R::offline)
        .collect()
}

/// What each atom `params` expands into fetches, in the order the type
/// makes them.
#[cfg(test)]
pub(crate) fn fetch_answers<R: crate::ResourceType>(params: R::Params) -> Vec<crate::Fetch> {
    leaves(R::resources(params)).iter().map(R::fetch).collect()
}

/// For each atom `one` expands into whose key an atom of `other` has too,
/// in the order `one` makes them: the written key, then `agrees` where the
/// two atoms are equal and `differs` where they are not. Both items are
/// declared at `web/item`, in the project at `/plan`, whose secrets
/// directory is `/plan/secrets`.
#[cfg(test)]
pub(crate) fn agreement(one: crate::ResourceParams, other: crate::ResourceParams) -> Vec<String> {
    let atoms = |params: crate::ResourceParams| -> Vec<(AtomKey, crate::Resource)> {
        let root = std::path::Path::new("/plan");
        leaves(params.resources(root, &root.join("secrets")))
            .into_iter()
            .map(|atom| (atom.key(&"web/item"), atom))
            .collect()
    };
    let other = atoms(other);
    atoms(one)
        .into_iter()
        .filter_map(|(key, atom)| {
            let (_, twin) = other.iter().find(|(twin_key, _)| *twin_key == key)?;
            let verdict = if atom == *twin { "agrees" } else { "differs" };
            Some(format!("{key} {verdict}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_written_as_its_type_its_scope_its_aspect_then_its_name() {
        let written = [
            (AtomKey::new("apt", "curl"), "apt:curl"),
            (
                AtomKey::new("file", "/etc/nftables.conf").with_aspect("mode"),
                "file.mode:/etc/nftables.conf",
            ),
            (
                AtomKey::new("systemd", "syncthing.service").in_scope(Scope::User),
                "systemd@user:syncthing.service",
            ),
            // No type has both a scope and an aspect. This one holds
            // the order the two are written in.
            (
                AtomKey::new("directory", "/srv/www")
                    .in_scope(Scope::User)
                    .with_aspect("keep-only"),
                "directory@user.keep-only:/srv/www",
            ),
        ];
        for (key, text) in written {
            assert_eq!(key.to_string(), text);
            assert_eq!(text.parse(), Ok(key));
        }
    }

    /// The name is the last part and is taken as it is, so whatever it
    /// holds, a mark of the head among it, the key reads one way.
    #[test]
    fn a_name_that_holds_the_marks_of_the_head_still_reads_one_way() {
        for name in [
            "",
            "/tmp/a.mode:b",
            "user@1000.service",
            "dev-disk-by\\x2dpath-pci\\x2d0000:00:1f.2.device",
            "web:8080",
            "a b\nc",
            // A Windows path, whose drive brings a `:` of its own.
            r"C:\Users\ada\notes\motd.txt",
        ] {
            let plain = AtomKey::new("file", name);
            let aspect = AtomKey::new("file", name).with_aspect("mode");
            let scoped = AtomKey::new("file", name).in_scope(Scope::User);
            assert_ne!(plain, aspect);
            assert_ne!(plain, scoped);
            for key in [plain, aspect, scoped] {
                let read: AtomKey = key.to_string().parse().expect("a written key is a key");
                assert_eq!(read.name(), name);
                assert_eq!(read, key);
            }
        }
    }

    #[test]
    fn a_read_key_gives_its_type_its_scope_its_aspect_and_its_name() {
        let key: AtomKey = "flatpak-remote@user.mode:blog:2"
            .parse()
            .expect("the test's key is one");
        assert_eq!(key.resource_type(), "flatpak-remote");
        assert_eq!(key.scope(), Scope::User);
        assert_eq!(key.aspect(), Some("mode"));
        assert_eq!(key.name(), "blog:2");

        let key: AtomKey = "apt:curl".parse().expect("the test's key is one");
        assert_eq!(key.scope(), Scope::System);
        assert_eq!(key.aspect(), None);
    }

    #[test]
    fn a_string_with_no_colon_or_with_a_head_the_rule_refuses_is_no_key() {
        let no_name = |key: &str| AtomKeyError::NoName { key: key.into() };
        let resource_type = |key: &str, found: &str| AtomKeyError::ResourceType {
            key: key.into(),
            found: found.into(),
        };
        let scope = |key: &str, found: &str| AtomKeyError::Scope {
            key: key.into(),
            found: found.into(),
        };
        let aspect = |key: &str, found: &str| AtomKeyError::Aspect {
            key: key.into(),
            found: found.into(),
        };
        let refused = [
            ("", no_name("")),
            ("curl", no_name("curl")),
            ("web/nginx/conf", no_name("web/nginx/conf")),
            (":curl", resource_type(":curl", "")),
            ("Apt:curl", resource_type("Apt:curl", "Apt")),
            ("-apt:curl", resource_type("-apt:curl", "-apt")),
            ("web/apt:curl", resource_type("web/apt:curl", "web/apt")),
            (
                "apt_repo:docker",
                resource_type("apt_repo:docker", "apt_repo"),
            ),
            ("systemd@system:a", scope("systemd@system:a", "system")),
            ("systemd@:a", scope("systemd@:a", "")),
            (
                "systemd@user@user:a",
                scope("systemd@user@user:a", "user@user"),
            ),
            ("file.:/a", aspect("file.:/a", "")),
            (
                "file.mode.user:/a",
                aspect("file.mode.user:/a", "mode.user"),
            ),
            (
                "file.mode@user:/a",
                aspect("file.mode@user:/a", "mode@user"),
            ),
        ];
        for (text, error) in refused {
            assert_eq!(text.parse::<AtomKey>(), Err(error), "{text:?}");
        }
    }

    #[test]
    fn a_key_goes_on_the_wire_as_its_written_form() {
        let key = AtomKey::new("file", "/etc/hosts").with_aspect("mode");
        let wire = serde_json::to_value(&key).expect("a key serializes");
        assert_eq!(wire, serde_json::json!("file.mode:/etc/hosts"));
        assert_eq!(serde_json::from_value::<AtomKey>(wire).ok(), Some(key));
        assert!(serde_json::from_value::<AtomKey>(serde_json::json!("web/conf")).is_err());
    }
}
