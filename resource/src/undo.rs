//! The undo of a thing lusid made, read from what a managed set holds of it.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{AtomKey, First};

/// What lusid last wrote of a thing, as a managed set's entry holds it:
/// what a removal holds the thing on the machine against, so that it
/// deletes nothing lusid did not write.
///
/// Written as `{"bytes":{"sha256":"<64 hex digits>","len":<bytes>}}`, as
/// `"link"` or as `"secret"`. A set holds no digest of a secret's content:
/// it is read by every user of its machine, who could check a guess
/// against one. That digest is in the file beside the set that only the
/// set's owner reads.
///
/// A [`Wrote::Bytes`] may be of a secret's bytes, where it came of that
/// file, so its digest is shown nowhere this is printed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Wrote {
    /// A regular file of these bytes, by their SHA-256 in hex and their
    /// count. The count bounds what a removal's probe reads of a file:
    /// one that has grown since is read no further than one byte past
    /// what lusid wrote.
    Bytes { sha256: String, len: u64 },
    /// A link. Its target is not held: a link holds no data of its own.
    Link,
    /// A regular file of a secret's bytes. Their digest is not here: the
    /// file beside the set that only the set's owner reads holds it, by
    /// the entry's key, as a [`Wrote::Bytes`].
    Secret,
}

impl std::fmt::Debug for Wrote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Wrote::Bytes { len, .. } => write!(f, "Bytes {{ len: {len}, .. }}"),
            Wrote::Link => f.write_str("Link"),
            Wrote::Secret => f.write_str("Secret"),
        }
    }
}

impl Wrote {
    /// A regular file of `bytes`.
    pub fn bytes(bytes: &[u8]) -> Self {
        let mut sha256 = String::with_capacity(64);
        for byte in Sha256::digest(bytes) {
            write!(sha256, "{byte:02x}").expect("a write to a string does not fail");
        }
        let len = bytes.len() as u64;
        Wrote::Bytes { sha256, len }
    }
}

/// Why a removal left a thing lusid made that is still on the machine:
/// what the undo's probe found is not what lusid wrote, or holds what a
/// removal does not take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WhyLeft {
    /// The thing is not as lusid last wrote it.
    NotAsWritten,
    /// The thing is an apt repository, and its key file is not as lusid
    /// last wrote it. Its sources file is left with it.
    KeyFileNotAsWritten,
    /// The set holds nothing of what lusid wrote, so nothing says that
    /// the thing is as lusid wrote it: an entry written before a set
    /// held this, of any file before version 3 and of a file of a
    /// secret's content before version 4, a secret's file whose digest
    /// is not beside the set, and an apt repository's key file that the
    /// entry holds no digest of, as one of a set before version 7. The
    /// thing was not read.
    NothingRecorded,
    /// The thing is a directory that holds something, which a removal
    /// never deletes: it takes a directory lusid made only where it is
    /// empty, or holds nothing but what the same run removes.
    NotEmpty,
    /// The thing was made as a directory, and what is at its path is no
    /// directory: a link, wherever it leads, or anything else. Nothing
    /// says lusid wrote it.
    NotADirectory,
    /// A package ships the thing, so it may be the package's and not
    /// lusid's: a system Flatpak remote that a file of a `remotes.d`
    /// names.
    Shipped,
}

/// What a managed set's entry says of a thing lusid made, as far as an
/// undo reads it: what no probe can read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Made<'a> {
    /// What the thing is on the machine.
    pub key: &'a AtomKey,

    /// Whether the thing's item reached it under `sudo`, by its own word,
    /// `sudo: true`: the undo reaches it the same way.
    pub sudo: bool,

    /// What lusid did first to the thing, which says which aspect lusid
    /// made where an atom manages two.
    pub first: First,

    /// What lusid last wrote of the thing, where the entry holds it.
    pub wrote: Option<&'a Wrote>,

    /// What lusid last wrote of the key file of an apt repository, where
    /// the thing is one and the entry holds it. `None` for any other
    /// thing.
    pub key_file: Option<&'a Wrote>,

    /// The packages an install of lusid's added, where the thing is a
    /// package and the entry holds them: the package and those pulled in
    /// with it. Empty for any other thing, and for an entry that holds
    /// none.
    pub added: &'a [String],
}

/// A type's answer of what undoes a thing of it that lusid made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undo<R> {
    /// The thing is removed: the atom that wants it gone, which a
    /// removal probes and whose change it makes.
    Remove(R),

    /// The thing is left: lusid never takes a thing of this type back,
    /// since it may hold what lusid did not write. With no probe and no
    /// operation the thing stays as it is, the run says so, and an
    /// apply drops the entry, so lusid tracks the thing no longer.
    Leave,

    /// The entry waits: the type's undo is not built, or the key is of
    /// what is never made, as an aspect of a thing. The thing stays on
    /// the machine and its entry in the set.
    Wait,
}

/// How far the removal of a thing of a type reaches on the machine, as
/// the type says it beside its undo ([`ResourceType::undo_reach`](crate::ResourceType::undo_reach)).
///
/// An apply held to a change set reads it of each removal the change set
/// holds: after a removal that reaches beyond its path, a file the run
/// then writes may hold other bytes than the preview read, by the run's
/// own doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoReach {
    /// The removal changes nothing but the one path the key names,
    /// whatever program takes it: a file's, and an empty directory's.
    PathAlone,

    /// The removal can write or delete a file its key does not name: it
    /// starts a program that does more than take one path, as a package
    /// manager that deletes each file a package shipped, or it takes a
    /// second path.
    Beyond,
}

impl<R> Undo<R> {
    /// The same answer, with the atom of a removal turned into what
    /// `into` makes of it.
    pub fn map<T>(self, into: impl FnOnce(R) -> T) -> Undo<T> {
        match self {
            Undo::Remove(resource) => Undo::Remove(into(resource)),
            Undo::Leave => Undo::Leave,
            Undo::Wait => Undo::Wait,
        }
    }
}
