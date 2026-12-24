//! What an atom fetches from outside the machine, and whether a locked
//! machine takes it.

use std::fmt;

/// The answer a resource type gives for what one of its atoms fetches.
///
/// It is a pure function of the atom: nothing is read off the machine.
/// The worker of a locked machine asks each atom its run covers, before
/// any probe, and refuses the run where one answers
/// [`Fetch::NotPinned`]. A machine that floats asks nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetch {
    /// The atom fetches nothing: what it wants is made from the plan and
    /// the machine alone, or it wants a thing gone.
    Nothing,

    /// What the atom fetches is one thing whenever it is fetched: the
    /// atom names it by its content, as a commit's full id, or holds it
    /// to a digest or a fingerprint, or the machine's lock holds it.
    Pinned,

    /// The atom fetches what nothing pins, and a locked machine takes it
    /// all the same: its type is none a lock refuses yet.
    Floats,

    /// The atom fetches what nothing pins, and a locked machine refuses
    /// the run that covers it.
    NotPinned(NotPinned),
}

/// Why an atom's fetch is not pinned, and what would pin it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotPinned {
    /// A git checkout whose `version` is no commit's full id: a branch,
    /// a tag or a shortened id, each of which can come to name another
    /// commit, or none, which follows the repository's default branch.
    GitVersion { version: Option<String> },

    /// An apt repository whose key is trusted as `key_url` serves it,
    /// with no fingerprint to hold it to.
    KeyWithNoFingerprints,

    /// A package of a type no lock holds yet: a pacman, an AUR, a
    /// Homebrew or a winget package. An upgrade of every package
    /// Homebrew holds, pacman holds or winget holds in one scope
    /// answers so too: a lock written
    /// again holds none of them, so no new lock updates them. And so
    /// does a refresh of Homebrew, which fetches what that upgrade
    /// reads.
    PackageOfNoLock,

    /// An upgrade of every package apt holds, which takes each to the
    /// newest version apt's lists hold. A locked machine holds each
    /// package to its lock's version, and is updated by a new lock.
    Upgrade,

    /// A refresh of apt's lists, which brings them to what apt's sources
    /// hold now. No lock holds a list, and a locked machine's install
    /// reads the lists again itself.
    Refresh,
}

impl fmt::Display for NotPinned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NotPinned::GitVersion { version: None } => write!(
                f,
                "it names no `version`, so it follows the repository's default branch: name a \
                 commit by its full id, 40 hex digits"
            ),
            NotPinned::GitVersion {
                version: Some(version),
            } => write!(
                f,
                "its `version`, {version:?}, is no commit's full id, and a branch, a tag or a \
                 shortened id can come to name another commit: name the commit by its full id, \
                 40 hex digits"
            ),
            NotPinned::KeyWithNoFingerprints => write!(
                f,
                "its key is trusted as `key_url` serves it: name the key's fingerprints, as \
                 `key_fingerprints`"
            ),
            NotPinned::PackageOfNoLock => write!(
                f,
                "a lock holds no package of its type yet: leave the item out of a locked \
                 machine's plan"
            ),
            NotPinned::Upgrade => write!(
                f,
                "an upgrade takes each package to the newest version apt's lists hold, and a \
                 locked machine holds each to its lock's version: an update of a locked machine \
                 is a new lock. Write the lock again, with `lusid preview <machine> \
                 --write-lock`, and leave the item out of a locked machine's plan"
            ),
            NotPinned::Refresh => write!(
                f,
                "a refresh brings apt's lists to what its sources hold now, which no lock holds. \
                 A locked machine's install reads apt's lists again itself, in its download, and \
                 holds each package to the lock: leave the item out of a locked machine's plan"
            ),
        }
    }
}
