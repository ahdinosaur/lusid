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
//!
//! The machine's entry in `lusid.toml` may say two things of the list,
//! an [`EntryList`], which every way in hands the worker: that the
//! machine is listed, so that a machine with no file there is refused by
//! name, and the kinds the entry takes, which narrow the list. Neither
//! widens the list or keeps it unread: a run is held to the kinds both
//! hold ([`EntryList::held`]).

use std::{io, path::Path};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_apply_stdio::{Answer, ChangeSet, FiredHandler, OffTheList};
use lusid_resource::{
    AtomKey, AtomKeyError, ChangeKind, ResourceChange, ResourceType, command::Command, is_key_type,
};
use lusid_system::OsKind;

/// Where a machine's list lies, on Linux and on a Mac. A constant of
/// the worker. A Windows machine holds no list ([`EntryList::held_on`]).
pub const LIST_PATH: &str = "/etc/lusid/list.toml";

/// The version of the list's format this lusid reads.
pub const LIST_VERSION: u32 = 1;

/// A machine's list: each kind of change the machine takes.
///
/// It is written two ways. The machine's file is a `version` and a
/// `[[kind]]` for each kind ([`List::parse`]). The kinds an entry of
/// `lusid.toml` takes are the kinds alone, a sequence of a `key` and a
/// `change`, which is how a `List` is read and written through serde.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<WrittenKind>", into = "Vec<WrittenKind>")]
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenKind {
    key: String,
    change: WrittenChange,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum WrittenChange {
    Added,
    Removed,
    Modified,
}

impl TryFrom<Vec<WrittenKind>> for List {
    type Error = NotKinds;

    fn try_from(kinds: Vec<WrittenKind>) -> Result<Self, NotKinds> {
        Self::of_written(kinds).map_err(NotKinds)
    }
}

impl From<List> for Vec<WrittenKind> {
    fn from(list: List) -> Self {
        let written = |Kind { key, change }: Kind| WrittenKind {
            key: key.to_string(),
            change: match change {
                ChangeKind::Added => WrittenChange::Added,
                ChangeKind::Removed => WrittenChange::Removed,
                ChangeKind::Modified => WrittenChange::Modified,
            },
        };
        list.kinds.into_iter().map(written).collect()
    }
}

/// Why the kinds an entry of `lusid.toml` takes are none: one of them is
/// no kind of a list.
#[derive(Debug, Error)]
#[error("`kinds` holds what is no kind of a list: {0}")]
pub struct NotKinds(#[source] NotAList);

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

    /// The machine's entry says the machine is listed, and the machine
    /// holds no list.
    #[error(
        "the machine's entry in `lusid.toml` says the machine is listed, with `listed = true`, and the machine holds no list at {LIST_PATH}, so nothing says which changes the machine takes and the run is refused. Find out why the list is gone, then put it back, as a new image does. Only an entry whose machine is meant to hold no list leaves `listed` out"
    )]
    Missing,

    /// The machine's entry says the machine is listed, and the machine
    /// is a Windows machine, which holds no list.
    #[error(
        "the machine's entry in `lusid.toml` says the machine is listed, with `listed = true`, and a Windows machine holds no list: lusid reads none there, so nothing on the machine says which changes it takes and the run is refused. Take `listed` out of the entry. Its `kinds` still hold a run to the kinds the entry takes"
    )]
    ListedOnWindows,

    /// The kinds the worker was told its machine's entry takes, as
    /// `--kinds`, do not read.
    #[error(
        "the kinds the machine's entry takes, which the worker was handed as `--kinds`, do not read, so the run is refused: {reason}"
    )]
    Kinds {
        #[source]
        reason: serde_json::Error,
    },
}

/// What the machine's entry in `lusid.toml` says of the machine's list.
/// The default says nothing, and leaves a run as the machine's own list
/// has it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntryList {
    /// The entry says the machine is listed, as `listed = true`: a run
    /// that finds no list on the machine is refused by name.
    pub listed: bool,

    /// The kinds the entry takes, its `kinds`, and `None` for an entry
    /// that writes none. With some, a run is held to them beside the
    /// machine's list.
    pub kinds: Option<List>,
}

/// What a run is held to: the machine's list, the entry's kinds, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldBy {
    /// The machine's list alone.
    Machine,
    /// The machine's list, narrowed by the entry's kinds.
    Both,
    /// The entry's kinds alone, on a machine with no list.
    Entry,
}

impl EntryList {
    /// The words that hand this to the worker, after its other
    /// arguments: `--listed`, and `--kinds` with the kinds as JSON. None
    /// for an entry that says nothing.
    pub fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.listed {
            args.push("--listed".to_owned());
        }
        if let Some(kinds) = &self.kinds {
            args.push("--kinds".to_owned());
            let json = serde_json::to_string(kinds);
            args.push(json.expect("a sequence of a key and a word each is written as JSON"));
        }
        args
    }

    /// What the worker was told, read: `listed` is its `--listed`, and
    /// `kinds` the word after its `--kinds`.
    pub fn told(listed: bool, kinds: Option<&str>) -> Result<Self, ListError> {
        let kinds = kinds
            .map(serde_json::from_str)
            .transpose()
            .map_err(|reason| ListError::Kinds { reason })?;
        Ok(Self { listed, kinds })
    }

    /// What a run on a machine of `os` is held to, by this entry and the
    /// machine's own list, which `read` reads where a machine of that
    /// system holds one.
    ///
    /// Linux and macOS: the file at [`LIST_PATH`], as [`EntryList::held`]
    /// has it.
    ///
    /// Windows: no file is read, and an entry that says the machine is
    /// listed is refused by name. `/etc/lusid/list.toml` names no place
    /// there that only an administrator writes: it is a path from the
    /// root of whichever drive the worker was started on. The entry's
    /// kinds still narrow a run, as on a machine with no list.
    ///
    /// Note(cc): a list on Windows wants a directory held to the
    /// administrators, as the machine's sets do. Trigger: the first
    /// description of a Windows machine that is to be listed.
    pub fn held_on(
        &self,
        os: OsKind,
        read: impl FnOnce() -> Result<Option<List>, ListError>,
    ) -> Result<Option<(List, HeldBy)>, ListError> {
        match os {
            OsKind::Linux | OsKind::Macos => self.held(read()?),
            OsKind::Windows if self.listed => Err(ListError::ListedOnWindows),
            OsKind::Windows => self.held(None),
        }
    }

    /// What a run is held to on a machine whose own list is `machine`,
    /// `None` where it has no file, with no IO. `None` where the run is
    /// held to nothing: a machine with no list, under an entry that says
    /// nothing.
    ///
    /// - An entry that says the machine is listed refuses a machine with
    ///   no list.
    /// - The entry's kinds narrow the machine's list: the run is held to
    ///   the kinds both hold. A kind the entry holds and the machine's
    ///   list does not is not allowed.
    /// - On a machine with no list the run is held to the entry's kinds.
    pub fn held(&self, machine: Option<List>) -> Result<Option<(List, HeldBy)>, ListError> {
        match (machine, &self.kinds) {
            (None, _) if self.listed => Err(ListError::Missing),
            (None, None) => Ok(None),
            (None, Some(kinds)) => Ok(Some((kinds.clone(), HeldBy::Entry))),
            (Some(machine), None) => Ok(Some((machine, HeldBy::Machine))),
            (Some(machine), Some(kinds)) => Ok(Some((machine.narrowed(kinds), HeldBy::Both))),
        }
    }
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
        Self::of_written(kinds)
    }

    /// The list of `kinds` as written, each held to what a kind is.
    fn of_written(kinds: Vec<WrittenKind>) -> Result<Self, NotAList> {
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

    /// This list with each kind taken away that `entry` does not hold.
    /// It only takes away: a kind of `entry` that this list does not
    /// hold is not in what it gives.
    fn narrowed(mut self, entry: &List) -> Self {
        self.kinds
            .retain(|kind| entry.allows(&kind.key, kind.change));
        self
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
///
/// The name is held to the rule a key's path is written by, Linux's
/// (`parse_target_path` in `lusid-params`), and never to this build's:
/// a build whose own rule calls `/etc` no absolute path would let a
/// change to the list through.
fn is_at_the_list(key: &AtomKey) -> bool {
    let name = key.name();
    lusid_system::is_absolute(lusid_system::OsKind::Linux, name)
        && Path::new(LIST_PATH).starts_with(name)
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

    /// What the removal of a package at `key` leaves off the list a run
    /// is held to, where the machine's list is `machine` and its entry
    /// says `entry`.
    fn a_removal_held(machine: Option<List>, entry: &EntryList, key: &str) -> Vec<OffTheList> {
        use lusid_resource::apt::AptChange;
        let change = ResourceChange::Apt(AptChange::Remove {
            packages: Vec::new(),
            takes: Vec::new(),
        });
        let (held, _) = entry
            .held(machine)
            .expect("the entry does not say the machine is listed")
            .expect("the run is held to a list");
        let mut off = Vec::new();
        held.change_off(&key.parse().expect("a key"), &change, false, &mut off);
        off
    }

    fn kinds(kinds: &[(&str, ChangeKind)]) -> EntryList {
        EntryList {
            listed: false,
            kinds: Some(List::of(kinds)),
        }
    }

    #[test]
    fn a_change_the_machine_s_list_allows_and_the_entry_does_not_is_off_what_the_run_is_held_to() {
        let machine = List::of(&[
            ("apt:curl", ChangeKind::Removed),
            ("apt:wget", ChangeKind::Removed),
        ]);
        let entry = kinds(&[("apt:wget", ChangeKind::Removed)]);
        let off = a_removal_held(Some(machine.clone()), &entry, "apt:curl");
        let curl = OffTheList::Change {
            key: "apt:curl".parse().expect("a key"),
            kind: ChangeKind::Removed,
        };
        assert_eq!(off, [curl]);
        // The kind both hold is allowed.
        assert_eq!(a_removal_held(Some(machine), &entry, "apt:wget"), []);
        // An entry whose kinds are none allows nothing.
        let (none, by) = kinds(&[])
            .held(Some(List::of(&[("apt:curl", ChangeKind::Removed)])))
            .expect("not said to be listed")
            .expect("held");
        assert!(none.is_empty());
        assert_eq!(by, HeldBy::Both);
    }

    #[test]
    fn a_kind_the_entry_names_and_the_machine_s_list_does_not_is_still_off_the_list() {
        let machine = List::of(&[("apt:wget", ChangeKind::Removed)]);
        // The entry names the kind at `apt:curl`, and the same key as
        // another change than the machine's list holds it.
        let entry = kinds(&[
            ("apt:curl", ChangeKind::Removed),
            ("apt:wget", ChangeKind::Removed),
            ("apt:wget", ChangeKind::Modified),
        ]);
        let off = a_removal_held(Some(machine.clone()), &entry, "apt:curl");
        assert_eq!(off.len(), 1, "{off:?}");
        // What the run is held to is no more than the machine's list.
        let (held, by) = entry.held(Some(machine.clone())).unwrap().unwrap();
        assert_eq!(held, machine);
        assert_eq!(by, HeldBy::Both);
        // Nor does an entry widen a list that allows nothing.
        let (held, _) = entry.held(Some(List::of(&[]))).unwrap().unwrap();
        assert!(held.is_empty());
    }

    #[test]
    fn an_entry_that_says_the_machine_is_listed_refuses_a_machine_with_no_list_by_name() {
        let listed = EntryList {
            listed: true,
            kinds: None,
        };
        let refused = listed.held(None).expect_err("no list is there");
        assert!(matches!(refused, ListError::Missing), "{refused}");
        let said = refused.to_string();
        assert!(said.contains(LIST_PATH), "{said}");
        assert!(said.contains("`listed = true`"), "{said}");
        // Its kinds do not stand in for the list that is gone.
        let both = EntryList {
            listed: true,
            ..kinds(&[("apt:curl", ChangeKind::Removed)])
        };
        assert!(matches!(both.held(None), Err(ListError::Missing)));
        // With a list there, the word changes nothing.
        let machine = List::of(&[("apt:curl", ChangeKind::Removed)]);
        let held = listed.held(Some(machine.clone())).expect("a list is there");
        assert_eq!(held, Some((machine, HeldBy::Machine)));
    }

    #[test]
    fn a_windows_run_reads_no_list_of_its_machine_refuses_an_entry_that_says_it_is_listed_and_is_held_to_the_entry_s_kinds()
     {
        let no_read = || -> Result<Option<List>, ListError> {
            panic!("a Windows machine's list is read, and it holds none")
        };
        let listed = EntryList {
            listed: true,
            kinds: None,
        };
        let refused = listed
            .held_on(OsKind::Windows, no_read)
            .expect_err("a Windows machine holds no list");
        assert!(matches!(refused, ListError::ListedOnWindows), "{refused}");
        let said = refused.to_string();
        assert!(said.contains("a Windows machine holds no list"), "{said}");
        assert!(said.contains("`listed = true`"), "{said}");
        // Its kinds do not stand in for a list.
        let both = EntryList {
            listed: true,
            ..kinds(&[("apt:curl", ChangeKind::Removed)])
        };
        assert!(matches!(
            both.held_on(OsKind::Windows, no_read),
            Err(ListError::ListedOnWindows)
        ));

        // An entry that says neither is held to nothing, and one that
        // gives kinds to those, as on a machine with no list.
        let neither = EntryList::default();
        assert_eq!(neither.held_on(OsKind::Windows, no_read).unwrap(), None);
        let narrowed = kinds(&[("apt:curl", ChangeKind::Removed)]);
        let held = narrowed.held_on(OsKind::Windows, no_read).unwrap();
        let entry_s = List::of(&[("apt:curl", ChangeKind::Removed)]);
        assert_eq!(held, Some((entry_s, HeldBy::Entry)));
    }

    #[test]
    fn a_linux_and_a_macos_run_are_held_to_what_the_read_of_the_machine_s_list_gives() {
        let machine = List::of(&[("apt:curl", ChangeKind::Removed)]);
        for os in [OsKind::Linux, OsKind::Macos] {
            let held = EntryList::default()
                .held_on(os, || Ok(Some(machine.clone())))
                .expect("nothing refuses");
            assert_eq!(held, Some((machine.clone(), HeldBy::Machine)), "{os}");

            let listed = EntryList {
                listed: true,
                kinds: None,
            };
            let refused = listed.held_on(os, || Ok(None)).expect_err("no list");
            assert!(matches!(refused, ListError::Missing), "{os}: {refused}");
        }
    }

    #[test]
    fn an_entry_that_says_neither_leaves_a_run_held_to_its_machine_s_list_alone() {
        let neither = EntryList::default();
        assert_eq!(neither.args(), [] as [&str; 0]);
        assert_eq!(neither.held(None).expect("nothing refuses"), None);
        let machine = List::of(&[("apt:curl", ChangeKind::Removed)]);
        let held = neither
            .held(Some(machine.clone()))
            .expect("nothing refuses");
        assert_eq!(held, Some((machine, HeldBy::Machine)));
    }

    #[test]
    fn the_kinds_of_an_entry_hold_a_run_on_a_machine_with_no_list() {
        let entry = kinds(&[("apt:wget", ChangeKind::Removed)]);
        let (held, by) = entry.held(None).unwrap().expect("held to the kinds");
        assert_eq!(by, HeldBy::Entry);
        assert_eq!(Some(held), entry.kinds);
        assert_eq!(a_removal_held(None, &entry, "apt:curl").len(), 1);
    }

    #[test]
    fn what_an_entry_says_of_the_list_reads_back_from_the_words_that_hand_it_to_the_worker() {
        let entry = EntryList {
            listed: true,
            ..kinds(&[
                ("file:/etc/motd", ChangeKind::Modified),
                ("apt.lock:packages", ChangeKind::Removed),
            ])
        };
        let args = entry.args();
        assert_eq!(args[0], "--listed");
        assert_eq!(args[1], "--kinds");
        assert_eq!(
            args[2],
            r#"[{"key":"file:/etc/motd","change":"modified"},{"key":"apt.lock:packages","change":"removed"}]"#
        );
        assert_eq!(args.len(), 3);
        let told = EntryList::told(true, Some(&args[2])).expect("the kinds read");
        assert_eq!(told, entry);

        // Kinds are held to what a kind of a list is, as they are read.
        for (kinds, named) in [
            (
                r#"[{"key":"file:/etc/*","change":"added"}]"#,
                "write each key out whole",
            ),
            (
                r#"[{"key":"motd:/etc/motd","change":"added"}]"#,
                "no resource type",
            ),
            (
                r#"[{"key":"file:/a","change":"added","deny":true}]"#,
                "deny",
            ),
            (r#"{"version":1}"#, "sequence"),
            ("nonsense", "expected"),
        ] {
            let refused = EntryList::told(false, Some(kinds)).expect_err("no kinds");
            assert!(matches!(refused, ListError::Kinds { .. }), "{refused}");
            let said = refused.to_string();
            assert!(said.contains("`--kinds`"), "{said}");
            assert!(said.contains(named), "{named}: {said}");
        }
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
