//! A machine's list: the file on the machine that says which kinds of
//! change the machine takes.
//!
//! `docs/reference/list.md` has the format. A [`List`] is the file as
//! read, and [`List::parse`] is the one reading. A machine that holds
//! the file is listed, and one with no file there is not. A list only
//! allows: [`List::off`] gives what a change set holds that the list
//! does not allow, with no IO, and the core refuses a run that holds any
//! (`Run::listed`).
//!
//! The worker reads the file at [`LIST_PATH`] and no other
//! ([`List::of_the_machine`]). No argument, no variable of the
//! environment and no word of whoever started the worker names another
//! file. A worker told its machine is not booted reads none: a build
//! applies the whole description.

use std::{io, path::Path};

use serde::Deserialize;
use thiserror::Error;

use lusid_apply_stdio::{Answer, ChangeSet, FiredHandler, OffTheList};
use lusid_resource::{
    AtomKey, AtomKeyError, ChangeKind, ResourceChange, ResourceType, command::Command, is_key_type,
};

/// Where a machine's list lies. A constant of the worker.
pub const LIST_PATH: &str = "/etc/lusid/list.toml";

/// The version of the list's format this lusid reads.
pub const LIST_VERSION: u32 = 1;

/// A machine's list: each kind of change the machine takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct List {
    kinds: Vec<Kind>,
}

/// One kind of change: a change of `change` at `key`, a key written out
/// whole. The key says the resource type, the scope and the aspect.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Kind {
    key: AtomKey,
    change: ChangeKind,
}

/// The file as it is written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    version: u32,
    #[serde(default, rename = "kind")]
    kinds: Vec<WrittenKind>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenKind {
    key: String,
    change: WrittenChange,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum WrittenChange {
    Added,
    Removed,
    Modified,
}

/// Why a file is no list.
#[derive(Debug, Error)]
pub enum NotAList {
    /// The text is no TOML, or holds a key a list does not, or lacks one
    /// it needs, or a `change` that is none of the three.
    #[error("{0}")]
    Toml(#[from] toml::de::Error),

    /// The file is of a version this lusid does not read.
    #[error("it is of version {found}, and this lusid reads version {LIST_VERSION}")]
    Version { found: u32 },

    /// A kind's `key` is no key.
    #[error("{0}")]
    Key(#[from] AtomKeyError),

    /// A kind's `key` is of no resource type of lusid's.
    #[error("the key {key} is of the type {found:?}, which is no resource type of lusid's")]
    KeyType { key: String, found: String },

    /// A kind's `key` holds a pattern in its name. A list holds each
    /// key written out whole.
    #[error(
        "the key {key} holds `*` or `?` in its name: a list holds no pattern, so write each key out whole"
    )]
    Pattern { key: String },
}

/// Why a machine's list cannot be used. A file that is there and cannot
/// be used refuses every run: it is never read as no list.
#[derive(Debug, Error)]
pub enum ListError {
    /// The file is there and could not be read.
    #[error(
        "the machine's list, {LIST_PATH}, cannot be read, so nothing says which changes the machine takes and the run is refused: {source}"
    )]
    Read {
        #[source]
        source: io::Error,
    },

    /// The file reads, and is no list.
    #[error(
        "the machine's list, {LIST_PATH}, is no list, so nothing says which changes the machine takes and the run is refused: {reason}"
    )]
    NotAList {
        #[source]
        reason: NotAList,
    },
}

impl List {
    /// A list of `kinds`, for a test.
    #[cfg(test)]
    pub(crate) fn of(kinds: &[(&str, ChangeKind)]) -> Self {
        Self {
            kinds: kinds
                .iter()
                .map(|(key, change)| Kind {
                    key: key.parse().expect("a test writes a key"),
                    change: *change,
                })
                .collect(),
        }
    }

    /// Read `text` as a list.
    pub fn parse(text: &str) -> Result<Self, NotAList> {
        let Written { version, kinds } = toml::from_str(text)?;
        if version != LIST_VERSION {
            return Err(NotAList::Version { found: version });
        }
        let kinds = kinds
            .into_iter()
            .map(|WrittenKind { key, change }| {
                let parsed: AtomKey = key.parse()?;
                if !is_key_type(parsed.resource_type()) {
                    return Err(NotAList::KeyType {
                        found: parsed.resource_type().to_owned(),
                        key,
                    });
                }
                if parsed.name().contains(['*', '?']) {
                    return Err(NotAList::Pattern { key });
                }
                Ok(Kind {
                    key: parsed,
                    change: match change {
                        WrittenChange::Added => ChangeKind::Added,
                        WrittenChange::Removed => ChangeKind::Removed,
                        WrittenChange::Modified => ChangeKind::Modified,
                    },
                })
            })
            .collect::<Result<Vec<Kind>, NotAList>>()?;
        Ok(Self { kinds })
    }

    /// The machine's list, read from [`LIST_PATH`], and `None` for a
    /// machine with no file there, which is not listed.
    pub fn of_the_machine() -> Result<Option<Self>, ListError> {
        match std::fs::read_to_string(LIST_PATH) {
            Ok(text) => Self::parse(&text)
                .map(Some)
                .map_err(|reason| ListError::NotAList { reason }),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(ListError::Read { source }),
        }
    }

    /// How many kinds the list holds.
    pub fn len(&self) -> usize {
        self.kinds.len()
    }

    /// Whether the list holds no kind, and so allows no change.
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// Whether the list holds the kind of `change` at `key`. Keys are
    /// compared as equal.
    fn allows(&self, key: &AtomKey, change: ChangeKind) -> bool {
        self.kinds
            .iter()
            .any(|kind| kind.key == *key && kind.change == change)
    }

    /// What `change_set` holds that the list does not allow: each
    /// answer that is a change off the list, unknown or a `command`
    /// atom's, each handler that would fire, and each removal off the
    /// list. In the change set's order: the answers, the handlers, the
    /// removals. Empty for a change set the list allows whole.
    pub fn off(&self, change_set: &ChangeSet) -> Vec<OffTheList> {
        let mut off = Vec::new();
        for answer in change_set.answers() {
            if is_a_command(&answer.atom) {
                off.push(OffTheList::Command {
                    key: answer.atom.clone(),
                });
                continue;
            }
            match &answer.answer {
                Answer::NoChange {} => {}
                Answer::Change { kind: _, change } => {
                    self.change_off(&answer.atom, change, false, &mut off)
                }
                Answer::Unknown { waits_on } => off.push(OffTheList::Unknown {
                    key: answer.atom.clone(),
                    waits_on: waits_on.clone(),
                }),
                Answer::Failed { error: _ } => off.push(OffTheList::Unknown {
                    key: answer.atom.clone(),
                    waits_on: Vec::new(),
                }),
            }
        }
        off.extend(change_set.handlers().iter().map(handlers_off));
        for removal in change_set.removals() {
            self.change_off(&removal.key, &removal.change, true, &mut off);
        }
        off
    }

    /// Hold one change to the list: `change` at `key`, of an atom or,
    /// where `removal`, of a thing the plan stopped naming. Pushes onto
    /// `off` what the list does not allow of it. A change is held under
    /// its own key by its kind, and under each key it takes as removed.
    /// A change at the list's own file, or at a directory above it, is
    /// off every list.
    pub(crate) fn change_off(
        &self,
        key: &AtomKey,
        change: &ResourceChange,
        removal: bool,
        off: &mut Vec<OffTheList>,
    ) {
        use lusid_resource::ResourceChangeTrait as _;
        let kind = change.kind();
        if is_at_the_list(key) {
            off.push(OffTheList::ListFile { key: key.clone() });
        } else if !self.allows(key, kind) {
            let key = key.clone();
            off.push(match removal {
                true => OffTheList::Removal { key, kind },
                false => OffTheList::Change { key, kind },
            });
        }
        for taken in change.takes() {
            if taken != *key && !self.allows(&taken, ChangeKind::Removed) {
                off.push(OffTheList::Taken {
                    key: taken,
                    by: key.clone(),
                });
            }
        }
    }
}

/// Handlers that would fire, as what no list allows.
pub(crate) fn handlers_off(fired: &FiredHandler) -> OffTheList {
    OffTheList::Handlers {
        item: fired.item.clone(),
        atoms: fired.atoms.clone(),
    }
}

/// Whether `key` is of a `command` atom, which a listed machine's run
/// refuses unprobed.
pub(crate) fn is_a_command(key: &AtomKey) -> bool {
    key.resource_type() == Command::ID
}

/// Whether the thing of `key` is the list's own file or lies above it:
/// a key of any type and any aspect whose name is the list's path or a
/// directory on the way to it.
fn is_at_the_list(key: &AtomKey) -> bool {
    let name = Path::new(key.name());
    name.is_absolute() && Path::new(LIST_PATH).starts_with(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_reads_each_kind_as_a_whole_key_and_a_change() {
        let list = List::parse(
            r#"
version = 1

[[kind]]
key = "file:/etc/caddy/Caddyfile"
change = "modified"

[[kind]]
key = "file.mode:/etc/caddy/Caddyfile"
change = "added"

[[kind]]
key = "apt.lock:packages"
change = "removed"
"#,
        )
        .expect("the list reads");
        let expected = List::of(&[
            ("file:/etc/caddy/Caddyfile", ChangeKind::Modified),
            ("file.mode:/etc/caddy/Caddyfile", ChangeKind::Added),
            ("apt.lock:packages", ChangeKind::Removed),
        ]);
        assert_eq!(list, expected);
        // A list with no kind is a list, and allows nothing.
        let empty = List::parse("version = 1\n").expect("a list of no kind reads");
        assert!(empty.is_empty());
    }

    #[test]
    fn a_kind_with_a_pattern_in_its_key_is_refused_when_the_list_is_read() {
        for key in ["file:/etc/caddy/*", "file:/etc/caddy/Caddyfile?"] {
            let text = format!("version = 1\n[[kind]]\nkey = \"{key}\"\nchange = \"modified\"\n");
            let refused = List::parse(&text).expect_err("a pattern is no key of a list");
            assert!(
                matches!(&refused, NotAList::Pattern { key: named } if named == key),
                "{refused}"
            );
            assert!(
                refused.to_string().contains("write each key out whole"),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_list_of_another_version_an_unknown_key_a_change_that_is_none_a_key_of_no_type_and_a_deny_rule_are_each_refused_by_name()
     {
        let refused = |text: &str| List::parse(text).expect_err("no list").to_string();
        assert!(refused("version = 2\n").contains("it is of version 2"));
        assert!(refused("[[kind]]\nkey = \"file:/a\"\nchange = \"added\"\n").contains("version"));
        let kind = |rest: &str| format!("version = 1\n[[kind]]\n{rest}\n");
        let said = refused(&kind("key = \"file:/a\"\nchange = \"added\"\ndeny = true"));
        assert!(said.contains("deny"), "{said}");
        let said = refused(&kind("key = \"file:/a\"\nchange = \"replaced\""));
        assert!(said.contains("replaced"), "{said}");
        let said = refused(&kind("key = \"/etc/motd\"\nchange = \"added\""));
        assert!(said.contains("no \":\""), "{said}");
        let said = refused(&kind("key = \"motd:/etc/motd\"\nchange = \"added\""));
        assert!(said.contains("no resource type of lusid's"), "{said}");
        let said = refused("version = 1\n[[deny]]\nkey = \"file:/a\"\n");
        assert!(said.contains("deny"), "{said}");
    }

    #[test]
    fn a_change_is_refused_where_a_key_it_takes_is_not_on_the_list_as_removed() {
        use lusid_resource::apt::AptChange;
        let change = ResourceChange::Apt(AptChange::Remove {
            packages: vec!["curl".into()],
            takes: vec!["curl".into(), "libcurl4".into()],
        });
        let key: AtomKey = "apt:curl".parse().expect("a key");
        let held = |list: &List| {
            let mut off = Vec::new();
            list.change_off(&key, &change, false, &mut off);
            off
        };
        let taken = OffTheList::Taken {
            key: "apt:libcurl4".parse().expect("a key"),
            by: key.clone(),
        };
        // The change's own key is on the list, and the key it takes is
        // not: there as added or modified is not as removed.
        let own = List::of(&[
            ("apt:curl", ChangeKind::Removed),
            ("apt:libcurl4", ChangeKind::Added),
            ("apt:libcurl4", ChangeKind::Modified),
        ]);
        assert_eq!(held(&own), std::slice::from_ref(&taken));
        assert_eq!(
            taken.to_string(),
            "apt:libcurl4 would be removed with the change at apt:curl"
        );
        let both = List::of(&[
            ("apt:curl", ChangeKind::Removed),
            ("apt:libcurl4", ChangeKind::Removed),
        ]);
        assert_eq!(held(&both), []);
        // The taken key alone leaves the change itself off the list.
        let theirs = List::of(&[("apt:libcurl4", ChangeKind::Removed)]);
        let change_off = OffTheList::Change {
            key: key.clone(),
            kind: ChangeKind::Removed,
        };
        assert_eq!(held(&theirs), [change_off]);
    }

    #[test]
    fn a_key_at_the_list_s_own_file_or_above_it_is_at_the_list_and_one_beside_it_is_not() {
        let at = |key: &str| is_at_the_list(&key.parse().expect("a key"));
        assert!(at("file:/etc/lusid/list.toml"));
        assert!(at("file.mode:/etc/lusid/list.toml"));
        assert!(at("directory:/etc/lusid"));
        assert!(at("directory.keep-only:/etc"));
        assert!(at("directory:/"));
        assert!(!at("file:/etc/lusid/list.toml.bak"));
        assert!(!at("directory:/etc/lusid/sub"));
        assert!(!at("file:/etc/motd"));
        assert!(!at("apt:etc"));
    }
}
