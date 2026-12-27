//! The managed set a run keeps on its machine, by its name. See the crate
//! README, "The managed set".
//!
//! An entry of `lusid.toml` names its set, as `set = "wormfarm"`, and every
//! way in tells the worker that name, as `--set`. Entries that write one
//! name are one description: nothing else tells two apart. A name is the
//! machine's to keep unique, as a package's name is.
//!
//! A set is one file of the machine's own, `/var/lib/lusid/sets/<name>.json`
//! on Linux and `/Library/Application Support/lusid/sets/<name>.json` on a
//! Mac ([`machines_sets_dir`]), whoever the worker runs as
//! and wherever its state directory is: every worker of one description reads one file, and a
//! worker in a root writes it on the root's disk. It is root's, and a set
//! says what a removal may delete, so one that anyone but root could have
//! written is refused, and never read as no set.
//!
//! An apply is the one writer of its machine's sets for as long as it runs
//! ([`Kept`]): it holds a lock on the sets' directory itself, which leaves
//! no file behind, whatever ends the writer. Every
//! write puts the whole set in a new file beside it and renames that over
//! it, so a set is whole on disk at every instant, and a run that is
//! killed leaves the set as its last whole write made it.
//!
//! On Windows a set rests on other things, and the code that makes,
//! checks, locks and writes one is still this one, with a case of each
//! thin part:
//!
//! - **Where.** A user's own sets lie under that user's state directory,
//!   as on every system. The machine's lie in `lusid\sets` in the
//!   directory `%ProgramData%` names. A user's run reads them, and an
//!   administrator's writes them itself: a worker there starts no
//!   `sudo`, so no start of itself keeps a set for it.
//! - **Whose.** A directory and a set in it are held by their owner and
//!   their access list (`written_by` in `alone.rs`): the owner is one
//!   of the set's writers, and the list allows any other account to
//!   read alone. A user's writers are that account, the system and the
//!   administrators, and the machine's are the last two.
//!   `%ProgramData%` lets every user add a directory, so one planted
//!   there is another account's and is refused, never read. `lusid`,
//!   the directory above the machine's sets, is held to the same
//!   writers: whoever owns it could take `sets` out of it.
//! - **Made.** The machine's two directories and each set in them are
//!   made the administrators' own, with a list that takes nothing from
//!   above: the system and the administrators write, and every
//!   signed-in user reads. A user's own take their list from the
//!   directory they are made in.
//! - **Through what was opened.** Windows opens nothing through a
//!   directory's handle. The directory is held open with no delete
//!   shared, which keeps it and each directory above it from being
//!   renamed, and each file is opened under the path the system gives
//!   for that handle, which holds no link.
//! - **One writer.** A directory's handle takes no lock there, so the
//!   writer holds a lock on a file in the directory, `write.lock`,
//!   which it makes and leaves. The lock goes with the writer's
//!   process: Windows frees it once that process has ended, however it
//!   ended, with no time promised.
//! - **Whole.** A new file beside the set, renamed over it. A reader
//!   that holds the set open reads to the end what it opened. Where
//!   another program holds the set open and shares no delete, the
//!   rename is refused, and the set stays as it was.
//!
//! A set holds an entry for each atom an apply has applied ([`Entry`]),
//! with what lusid did first to the thing. An apply records an epoch's
//! entries once the epoch's changes are approved and before its first
//! operation starts ([`Kept::record`]), so a run that fails, is stopped or
//! is killed leaves what it did. A removal reads them.
//!
//! A run reads its set against its plan before its first probe, and an
//! apply forgets what the plan stopped naming that lusid only found or
//! changed ([`Kept::forget`]): the entry goes, and the thing stays. The
//! run made that reading before it became the set's writer, so it names
//! each entry whole, and the writer forgets only a set that still holds
//! each as named.
//!
//! An apply removes a thing lusid made that the plan stopped naming, and
//! deletes only on a reading made while it is the sets' one writer
//! ([`Sets::read_again`]): its own set held to the entries it first read,
//! and the other sets as they are by then.
//!
//! A machine may hold other sets than the run's, of other descriptions,
//! and a thing one of them still holds is never this run's to remove. So
//! a run reads every set of its sets' directory ([`Sets::others`]) at the
//! point it reads its own, and the keys they hold ([`Others`]) go to the
//! core with its own entries. Another set that cannot be read refuses the
//! run as its own would: read as a set that holds nothing, it would let a
//! removal delete what it holds.
//!
//! A set says of a file of a secret's content only that it is one, and
//! every user of the machine reads the set. What lusid wrote of each such
//! file, the digest of its bytes, is in a file beside the set,
//! `<name>.secrets` ([`SecretsWrote`]), which is the set's owner's and
//! which nobody else reads: a guess at a secret can be checked against
//! its digest. The set's writer writes it with the set, and a removal
//! reads it ([`Sets::secrets_wrote`]), a worker that is not root by a
//! start of itself under `sudo` ([`say_secrets_wrote`]).
//!
//! A worker that is not root reads the machine's set itself, and keeps it
//! as root: it starts its own binary under `sudo`
//! ([`Sets::keep_as_root`]), and that start is the writer, for as long as
//! the worker holds its stdin open ([`keep_until_let_go`]). The worker
//! writes each epoch's entries down that stdin as one line, and reads one
//! line back once they are on disk, so no entry costs a `sudo`. So one
//! piece of code makes, checks, locks and writes a set, whoever the worker
//! is.

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env::VarError,
    fmt,
    fs::{File, TryLockError},
    future::Future,
    io::{self, BufRead as _, Read as _, Write as _},
    path::{Path, PathBuf},
    pin::Pin,
    process::ExitStatus,
    str::FromStr,
};

#[cfg(unix)]
use nix::{
    dir::Dir,
    errno::Errno,
    fcntl::{OFlag, openat, renameat},
    libc,
    sys::stat::Mode,
    unistd::{UnlinkatFlags, unlinkat},
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    process::{ChildStdin, ChildStdout},
};
use tracing::{debug, info};

use lusid_apply_stdio::AnotherPlan;
use lusid_cmd::{Command, CommandError, CommandOutput};
use lusid_ctx::{Paths, PathsError};
use lusid_plan::{ItemId, ItemIdError, PlanPath};
use lusid_resource::apt_repo::AptRepo;
use lusid_resource::{AtomKey, Did, First, ResourceType, Wrote};
use lusid_system::{NoWindowsCase, OsKind};

#[cfg(windows)]
use crate::alone::{NotKept, Writers};
use crate::side::Side;

/// Where a machine of the system `os` keeps its sets, on the machine and
/// in a root alike: `sets` in the directory that is the machine's own
/// state and no user's. A user's own sets lie in `sets` under that
/// user's state directory on every system ([`Sets::of_a_user`]).
///
/// On Linux and on a Mac it is a constant, root's state directory there
/// (`Paths` in `lusid-ctx`), and `var` is not asked: the place is never
/// read from the worker's state directory or from the environment, since
/// a way into a root hands the worker a state directory on the builder's
/// disk, and the set has to stay in the root.
///
/// On Windows it is `lusid\sets` in the directory `%ProgramData%` names,
/// which `var` reads ([`Paths::windows_machines_dir`]): Windows has no
/// one path for it, and no root to build into. The variable is refused
/// by its name where it is not set or is no path from a drive's root.
pub fn machines_sets_dir(
    os: OsKind,
    var: impl Fn(&str) -> Result<String, VarError>,
) -> Result<PathBuf, PathsError> {
    match os {
        OsKind::Linux => Ok(PathBuf::from("/var/lib/lusid/sets")),
        OsKind::Macos => Ok(PathBuf::from("/Library/Application Support/lusid/sets")),
        OsKind::Windows => {
            let lusid = Paths::windows_machines_dir(var)?;
            // Joined as text, as that directory is.
            let lusid = lusid.to_string_lossy();
            Ok(PathBuf::from(format!("{lusid}\\sets")))
        }
    }
}

/// What a build for Windows refuses the file beside a set with, the one
/// that holds what lusid wrote of each secret's file: only its owner may
/// read it, and no resource type for Windows writes a secret's file yet.
#[cfg(windows)]
const A_SETS_SECRETS: NoWindowsCase = NoWindowsCase {
    piece: "the file beside a set that holds what lusid wrote of its secrets' files",
};

/// The file a writer of a Windows sets' directory holds its lock on, in
/// that directory. It ends as no set does, so no run lists it as one.
/// The writer makes it and leaves it: the lock is the writer's, and
/// goes with its process.
#[cfg(windows)]
const WRITERS_LOCK: &str = "write.lock";

/// The version a set opens with. A set of a later one is refused: what it
/// holds may mean something this worker does not know.
///
/// A set of an earlier one says nothing another way, so it is read as it
/// is, and written as this version by the apply that reads it: one of
/// version 1 held no entries, an entry of version 2 held nothing of
/// what lusid wrote ([`Entry::wrote`]), and neither did the entry of a
/// file of a secret's content of version 3. Each reads as an entry of
/// this version that holds none. An entry of a package before version 5
/// held none of the packages its install added ([`Entry::added`]), and
/// reads as one of that package alone: never as one that holds no
/// package. An apt repository's reading of made before version 6 was of
/// its sources file alone, and said nothing of its key file, so such an
/// entry reads as changed ([`READ_ALONE_BEFORE`]): its undo would delete
/// a key file lusid may not have made. An entry of an apt repository
/// before version 7 held nothing of the key file lusid wrote
/// ([`Entry::key_file`]), and reads as one that holds none: its removal
/// leaves both files where the key file is there.
pub const SET_VERSION: u32 = 7;

/// The first version whose entries of an apt repository read as made
/// only where lusid made both its files. An entry of an earlier set that
/// says made reads as changed, so dropping its item leaves both files.
const READ_ALONE_BEFORE: u32 = 6;

/// The first version of a set.
const FIRST_VERSION: u32 = 1;

/// What a set's file name ends in, after the set's name: the file holds
/// one JSON object.
const SET_SUFFIX: &str = ".json";

/// What the name of the file a set is written whole into ends in, before
/// it is renamed over the set.
const NEW_SUFFIX: &str = ".json.new";

/// What the name of the file beside a set ends in that holds what lusid
/// wrote of each secret's file. It ends as no set does, so no run lists
/// it as one.
const SECRETS_SUFFIX: &str = ".secrets";

/// What the name of the file that one is written whole into ends in,
/// before it is renamed over it.
#[cfg(unix)]
const NEW_SECRETS_SUFFIX: &str = ".secrets.new";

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

/// What a set holds, as its file says it: one JSON object, the version
/// first. It names no machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Set {
    /// The version of this file's shape, [`SET_VERSION`].
    pub version: u32,

    /// The name the set was made under. A file that says another name
    /// than the one a run asked by was copied or renamed by hand, and is
    /// no set of that run's.
    pub name: String,

    /// The plan file that last wrote the set, by its name in the project.
    /// A fact a person reads, and no part of what tells sets apart.
    pub plan: String,

    /// An entry for each atom an apply of this set has applied, in the
    /// order the atoms were first applied in. A removal reads the order
    /// to undo in from each entry's `requires`, which a later apply
    /// rewrites, and from this order only between entries that no such
    /// edge orders.
    #[serde(default)]
    pub entries: Vec<Entry>,
}

/// What a set holds of one atom an apply applied: what no probe can read
/// back. The key says the thing's type, its name and whether it is the
/// user's own, as a unit's `user` is, so an entry holds none of the three
/// beside it.
///
/// On disk:
/// `{"key":"file:/etc/motd","paths":["web/motd"],"requires":[],"sudo":true,"first":{"thing":"made"},"wrote":{"bytes":{"sha256":"5891…be03","len":6}}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// What the atom is on the machine. A set holds one entry of a key.
    pub key: AtomKey,

    /// The path of each plan item that declared the atom, as the apply
    /// that last applied it read the plan.
    pub paths: Vec<PlanPath>,

    /// The keys of the atoms this one required directly, in that apply.
    pub requires: Vec<AtomKey>,

    /// Whether the atom was probed under `sudo` in that apply: by its
    /// item's own word, `sudo: true`, which is the one thing an undo
    /// needs that neither the key nor a probe says, or by its type, as
    /// a `pacman-upgrade` atom is always, whose undo reads no entry.
    pub sudo: bool,

    /// What lusid did first to the thing: the reading of the first apply
    /// that applied the atom, which no later one writes over.
    pub first: First,

    /// What the apply that applied the atom last leaves written of the
    /// thing, where its type says ([`Wrote`]): a file's bytes by their
    /// digest, that it is a link, or that it is a secret's bytes. A
    /// removal deletes a file only where it is this still. A set holds
    /// no digest of a secret, since every user of the machine reads it:
    /// that one is in the file beside the set ([`SecretsWrote`]). `None`
    /// for a thing of another type, for an entry written before version
    /// 3, and for a file of a secret's content written before version 4.
    /// A file whose entry holds none is never deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrote: Option<Wrote>,

    /// For an apt repository: the key file lusid last wrote, by its
    /// digest, read as the download's operation ended. A removal deletes
    /// the repository's two files only where the key file is this still,
    /// as it holds the sources file to `wrote`. An apply that finds the
    /// key file there downloads none, and the entry keeps what an earlier
    /// apply recorded. `None` for a thing of another type, for a key file
    /// lusid has not written, and for an entry written before version 7:
    /// a key file whose entry holds none is never deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_file: Option<Wrote>,

    /// For a package: the packages an install of lusid's added, the
    /// package itself and those pulled in with it, as the probe before
    /// that install read them from a simulation of it. A removal of the
    /// package takes those of them that nothing left needs. An apply
    /// that finds the package installed adds none, and takes none away:
    /// the entry keeps each an earlier apply recorded. Empty for a thing
    /// of another type, for a package no install of lusid's added, for one whose
    /// simulation said nothing, and for an entry written before version
    /// 5: a removal of such an entry's package takes that package alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
}

impl Set {
    /// Record `entries`, the atoms an apply is about to apply, each as
    /// this run read it. An atom the set holds keeps its first reading
    /// ([`First::kept_beside`]) and its place, and takes the rest from
    /// this run: its paths, what it requires, its `sudo` and what lusid
    /// wrote. The packages its installs added are those the set holds,
    /// then each more that this run adds. The key file lusid wrote is
    /// this run's where it gives one, and else the one the set holds. An
    /// atom the set does not hold is added after every entry it holds,
    /// in the order given.
    pub fn record(&mut self, entries: Vec<Entry>) {
        let mut held: HashMap<AtomKey, usize> = HashMap::new();
        for (place, entry) in self.entries.iter().enumerate() {
            held.insert(entry.key.clone(), place);
        }
        for entry in entries {
            match held.get(&entry.key) {
                Some(&place) => {
                    let first = self.entries[place].first.kept_beside(entry.first);
                    let mut added = std::mem::take(&mut self.entries[place].added);
                    for package in entry.added {
                        if !added.contains(&package) {
                            added.push(package);
                        }
                    }
                    let key_file = entry
                        .key_file
                        .clone()
                        .or_else(|| self.entries[place].key_file.take());
                    self.entries[place] = Entry {
                        first,
                        added,
                        key_file,
                        ..entry
                    };
                }
                None => {
                    held.insert(entry.key.clone(), self.entries.len());
                    self.entries.push(entry);
                }
            }
        }
        debug_assert_eq!(
            held.len(),
            self.entries.len(),
            "a set holds one entry of a key"
        );
    }

    /// Forget `entries`: drop each from the set, with nothing done to
    /// the thing it names. Each is named whole, as a run read it before
    /// it held the set's lock, and all are dropped or none: where the
    /// set holds one of them otherwise, or not at all, another run wrote
    /// the set since that read, and `Err` holds the first such key. The
    /// entries that stay keep their places.
    pub fn forget(&mut self, entries: &[Entry]) -> Result<(), AtomKey> {
        self.holds_as_read(entries)?;
        let forgotten: HashSet<&AtomKey> = entries.iter().map(|entry| &entry.key).collect();
        self.entries.retain(|entry| !forgotten.contains(&entry.key));
        Ok(())
    }

    /// Whether the set holds each of `entries` whole, as a run read it
    /// before it held the set's lock. `Err` holds the first key the set
    /// holds otherwise, or not at all: another run wrote the set since
    /// that read.
    pub fn holds_as_read(&self, entries: &[Entry]) -> Result<(), AtomKey> {
        let held: HashMap<&AtomKey, &Entry> = self
            .entries
            .iter()
            .map(|entry| (&entry.key, entry))
            .collect();
        let not_as_read = |entry: &&Entry| held.get(&entry.key) != Some(entry);
        match entries.iter().find(not_as_read) {
            Some(entry) => Err(entry.key.clone()),
            None => Ok(()),
        }
    }

    /// What a run of the plan file `plan` says of this set where the set
    /// names another plan file as the last that wrote it, and `None`
    /// where it names `plan`.
    pub fn names_another(self, plan: &str) -> Option<AnotherPlan> {
        (self.plan != plan).then(|| AnotherPlan {
            set: self.name,
            named: self.plan,
            plan: plan.to_owned(),
        })
    }
}

/// What lusid wrote of each secret's file of one set, by the file's key:
/// the digest and the count of its bytes, as a [`Wrote::Bytes`]. A
/// removal holds a dropped secret's file against it, and deletes the file
/// only where it is that still.
///
/// A guess at a secret can be checked against its digest, so this is
/// held in a file beside the set that is the set's owner's and that
/// nobody else reads, `<name>.secrets`, as
/// `{"version":7,"name":"web","wrote":{"file:/etc/token":{"bytes":{"sha256":"…","len":7}}}}`.
/// It is never part of a set, an event, a change set or a record, and
/// shows nothing of what it holds where it is printed.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretsWrote(BTreeMap<AtomKey, Wrote>);

impl fmt::Debug for SecretsWrote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretsWrote({} held)", self.0.len())
    }
}

impl SecretsWrote {
    /// What lusid wrote of the secret's file `key`, where this holds it.
    pub fn of(&self, key: &AtomKey) -> Option<&Wrote> {
        self.0.get(key)
    }

    /// Hold `wrote` as what lusid wrote of the secret's file `key`.
    pub fn hold(&mut self, key: AtomKey, wrote: Wrote) {
        self.0.insert(key, wrote);
    }

    /// Take out what this holds of the secret's file `key`.
    pub fn take(&mut self, key: &AtomKey) -> Option<Wrote> {
        self.0.remove(key)
    }
}

/// What the file beside a set holds, as the file says it.
#[cfg(unix)]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretsFile {
    /// The version of the set the file lies beside, [`SET_VERSION`].
    version: u32,

    /// The name of that set.
    name: String,

    wrote: SecretsWrote,
}

/// The keys the other sets of a machine hold, and for each the names of
/// the sets that hold it: what a run is handed beside its own set's
/// entries, so that a key another description still wants is dropped from
/// the run's set and never removed. The run's own set is none of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Others {
    holders: HashMap<AtomKey, Vec<String>>,
}

impl Others {
    /// The keys `sets` hold, whatever lusid did first to each thing. A
    /// key's sets are named in the order `sets` gives them.
    pub fn of(sets: impl IntoIterator<Item = Set>) -> Self {
        let mut others = Self::default();
        for set in sets {
            others.hold(set.name, set.entries);
        }
        others
    }

    /// Hold each key of `entries` as one the set said as `name` holds.
    fn hold(&mut self, name: String, entries: Vec<Entry>) {
        for entry in entries {
            let names = self.holders.entry(entry.key).or_default();
            // A set that was written by hand may hold a key twice.
            if names.last() != Some(&name) {
                names.push(name.clone());
            }
        }
    }

    /// The names of the other sets that hold `key`, and none where no
    /// other set does.
    pub fn holding(&self, key: &AtomKey) -> &[String] {
        self.holders.get(key).map_or(&[], Vec::as_slice)
    }
}

/// Whose a sets' directory and the sets in it have to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// Root's: the machine's own directory.
    Root,

    /// The worker's own user's: a directory a test handed it, and a
    /// user's own sets.
    ThisUser,
}

#[cfg(unix)]
impl Owner {
    fn uid(self) -> u32 {
        match self {
            Owner::Root => 0,
            Owner::ThisUser => nix::unistd::geteuid().as_raw(),
        }
    }
}

/// Windows's case: who may write what is this owner's, where no uid
/// says it. `account` is the one this worker runs as.
#[cfg(windows)]
impl Owner {
    fn writers(self, account: &str) -> Writers<'_> {
        match self {
            Owner::Root => Writers::TheMachine,
            Owner::ThisUser => Writers::ThisAccount(account),
        }
    }
}

/// A sets' directory: where it is, and whose it has to be. A user's own
/// holds the machine's beside it, to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sets {
    dir: PathBuf,
    owner: Owner,
    /// The machine's sets, for a user's own ([`Sets::of_a_user`]): such
    /// a run reads each of them beside the other sets of its own
    /// directory ([`Sets::others`]), and writes none.
    machines: Option<Box<Sets>>,
}

/// What a set of the machine's is said as among the sets that hold a
/// key, in a user's run: no set's name holds a space, so it is no name
/// of a set of the user's own.
fn said_as_the_machines(name: &str) -> String {
    format!("{name} (the machine's)")
}

/// What the directory above the machine's sets fails by, on Windows
/// ([`SetError::AboveNotHeld`]). Each reads on after that directory's
/// name.
#[derive(Error, Debug)]
pub enum NotHeldAbove {
    /// A link, a junction among them, or a file stands there.
    #[error("is no real directory: a link or a file stands there. Move it away")]
    NotReal,

    /// It is there and cannot be opened or looked at.
    #[error("cannot be read: {0}")]
    Unread(#[source] io::Error),

    /// It is another account's, or one that another account can write.
    /// Whoever can write it can take the sets out of it.
    #[error(
        "is not the system's and the administrators' alone to write: {0}. Whoever can write it can take the sets out of it, so nothing under it is read or written: an administrator removes it, once it is known to hold nothing of lusid's"
    )]
    NotKept(#[source] crate::alone::NotKept),
}

/// Why a run's set could not be read or kept. Each names the directory or
/// the set's file.
#[derive(Error, Debug)]
pub enum SetError {
    #[error(transparent)]
    NoWindowsCase(#[from] NoWindowsCase),

    /// Where the machine's sets lie cannot be read from the environment:
    /// on Windows it is under the directory `%ProgramData%` names.
    #[error("where this machine's sets lie cannot be said: {0}")]
    Place(#[from] PathsError),

    /// On Windows: the account this worker runs as could not be read
    /// from its token, so the sets' directory is held to nobody.
    #[error(
        "the account this run is as cannot be read, which the sets' directory {} is held to: {source}", dir.display()
    )]
    Account {
        /// The sets' directory.
        dir: PathBuf,
        #[source]
        source: io::Error,
    },

    /// On Windows: the sets' directory is another account's, or one
    /// that another account can write: a set in it could have been
    /// written by them. `why` names the account.
    #[error("the sets' directory {} is not its writers' alone to write: {why}", dir.display())]
    DirNotHeld {
        /// The sets' directory.
        dir: PathBuf,
        /// What its owner or its access list fails by.
        #[source]
        why: crate::alone::NotKept,
    },

    /// On Windows: `lusid`, the directory the machine's sets lie in,
    /// is not held as the sets are. Whoever can write it can take the
    /// sets out of it, so no set is read or written under it.
    #[error("the directory above the machine's sets, {}, {why}", dir.display())]
    AboveNotHeld {
        /// The directory above the machine's sets.
        dir: PathBuf,
        /// What it fails by.
        #[source]
        why: NotHeldAbove,
    },

    /// On Windows: the set's file is another account's, or one that
    /// another account can write: they could have written it. `why`
    /// names the account.
    #[error("the set {} is not its writers' alone to write: {why}", path.display())]
    NotHeld {
        /// The set's file.
        path: PathBuf,
        /// What its owner or its access list fails by.
        #[source]
        why: crate::alone::NotKept,
    },

    /// The run was told it is a user's own, and the worker is root:
    /// root's run is the machine's, and root keeps no set of a user's.
    #[error(
        "this run was told it is a user's own (`--side user`), and its worker is root, whose run is the machine's: take `side` out of the machine's entry, or run as the user"
    )]
    UsersRunAsRoot,

    /// The run was told a side, and that its machine is not booted: a
    /// build into a root applies the whole description as the
    /// machine's, and its set lies in the root.
    #[error(
        "this run was told a side (`--side {side}`) and that its machine is not booted (`--offline`): a run into a root applies the whole description, and is told no side"
    )]
    SideOffline {
        /// The side the run was told.
        side: Side,
    },

    /// The worker is not root, and writes the machine's sets itself:
    /// it was told its machine is not booted, where nothing runs under
    /// `sudo`, or it is the start that keeps a set for a worker and was
    /// not started as root. Run the apply as root.
    #[error(
        "this worker is not root (uid {uid}), and the sets' directory {} is root's alone to write", dir.display()
    )]
    NotRoot {
        /// The sets' directory.
        dir: PathBuf,
        /// The user this worker runs as.
        uid: u32,
    },

    /// The machine's sets are root's to write, and this worker, which is
    /// not root, could not keep the run's set as root. `why` says which
    /// of two it was: `sudo` granted it nothing, or the start of itself
    /// that `sudo` ran as root was refused the set, as where another run
    /// writes one. Where it was `sudo`, the fix is on the machine: this
    /// user may run a command as root, with the password or without.
    #[error(
        "the set {} cannot be kept: the sets' directory {} is root's alone to write, and this worker (uid {uid}) did not come to write there as root under sudo. A user with no admin rights keeps a set of their own, of what needs no root, by `side = \"user\"` in the machine's entry. What came of sudo: {why}", path.display(), dir.display()
    )]
    NotKeptAsRoot {
        /// The set's file.
        path: PathBuf,
        /// The sets' directory.
        dir: PathBuf,
        /// The user this worker runs as.
        uid: u32,
        /// What `sudo`, or the start it ran, said.
        why: String,
    },

    /// The start of this worker that keeps the set as root did not do
    /// what it was asked, to record entries or to forget them: `why` is
    /// what it said, as the words of [`SetError::NotAsRead`], or that it
    /// has gone. The run goes no further: no operation starts that the
    /// set does not name.
    #[error(
        "the set {} was not written by the start of this worker that keeps it as root: {why}", path.display()
    )]
    NotWrittenAsRoot {
        /// The set's file.
        path: PathBuf,
        /// What that start said, or how it went.
        why: String,
    },

    /// The sets' directory, or one above it, is not there and cannot be
    /// made.
    #[error("the sets' directory {} cannot be made: {source}", dir.display())]
    MakeDir {
        /// The sets' directory.
        dir: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The sets' directory is there and cannot be opened or looked at.
    #[error("the sets' directory {} cannot be read: {source}", dir.display())]
    ReadDir {
        /// The sets' directory.
        dir: PathBuf,
        #[source]
        source: io::Error,
    },

    /// What stands at the sets' directory is no directory: a link or a
    /// file. Move it away.
    #[error("the sets' directory {} is no real directory: a link or a file stands there", dir.display())]
    DirNotReal {
        /// The sets' directory.
        dir: PathBuf,
    },

    /// The sets' directory is another user's, or one that others can
    /// write: a set in it could have been written by them. Give it to
    /// `wanted` with mode `0755`.
    #[error(
        "the sets' directory {} is not one that uid {wanted} alone can write: its owner is uid {owner} and its mode is {mode:o}", dir.display()
    )]
    DirNotKept {
        /// The sets' directory.
        dir: PathBuf,
        /// The user it has to be.
        wanted: u32,
        /// The user that owns it.
        owner: u32,
        /// Its permission bits.
        mode: u32,
    },

    /// What stands under the set's name is no file: a link or a
    /// directory. Move it away.
    #[error("the set {} is no real file: a link or a directory stands there", path.display())]
    NotReal {
        /// The set's file.
        path: PathBuf,
    },

    /// The set's file is another user's, or one that others can write:
    /// they could have written it. Give it to `wanted` with mode `0644`.
    #[error(
        "the set {} is not a file that uid {wanted} alone can write: its owner is uid {owner} and its mode is {mode:o}", path.display()
    )]
    NotKept {
        /// The set's file.
        path: PathBuf,
        /// The user it has to be.
        wanted: u32,
        /// The user that owns it.
        owner: u32,
        /// Its permission bits.
        mode: u32,
    },

    /// The set's file cannot be opened or read.
    #[error("the set {} cannot be read: {source}", path.display())]
    Read {
        /// The set's file.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The set's file holds no set this worker can read.
    #[error("the set {} does not read as a set: {source}", path.display())]
    NotASet {
        /// The set's file.
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    /// The set opens with a version this worker does not know: a newer
    /// lusid wrote it. Run that lusid.
    #[error(
        "the set {} is of version {found}, and this worker reads the versions {FIRST_VERSION} to {SET_VERSION} alone", path.display()
    )]
    OtherVersion {
        /// The set's file.
        path: PathBuf,
        /// The version it opens with.
        found: u64,
    },

    /// The set says another name than the one the run asked by: the file
    /// was copied or renamed by hand, and is no set of this run's.
    #[error(
        "the set {} says it is the set {says:?}, and the run asked for the set {asked:?}: a set is never renamed by hand", path.display()
    )]
    OtherName {
        /// The set's file.
        path: PathBuf,
        /// The name the file holds.
        says: String,
        /// The name the run asked by.
        asked: SetName,
    },

    /// A file of the sets' directory ends as a set's does, and what
    /// stands before that is no set's name: no run wrote it, and no run
    /// can say what it holds. Move it out of the directory.
    #[error(
        "the file {} is in the sets' directory and named as a set is, and {error}: no run wrote it, so move it out of the directory", path.display()
    )]
    NotNamedAsASet {
        /// The file.
        path: PathBuf,
        /// What its name fails the rule on a set's name by.
        #[source]
        error: SetNameError,
    },

    /// One of the machine's other sets is refused, for what `source`
    /// says, which names its file. A run reads them all: a key another
    /// set holds is never removed, and a set that cannot be read might
    /// hold any key. Mend that set, or move it away if no description
    /// writes it any more.
    #[error(
        "a run reads every set of its machine, since a thing another set still holds is never removed, and one of them is refused: {source}"
    )]
    Other {
        /// Why that set is refused.
        #[source]
        source: Box<SetError>,
    },

    /// The directory is locked: another run writes a set of it now, and a
    /// machine's sets have one writer at a time. Wait for that run to
    /// end. Any process that holds the directory open can hold the lock.
    #[error(
        "the set {} cannot be written while the sets' directory {} is locked, as by another run that writes a set there: a machine's sets have one writer at a time", path.display(), dir.display()
    )]
    Written {
        /// The set's file.
        path: PathBuf,
        /// The sets' directory, whose lock the other run holds.
        dir: PathBuf,
    },

    /// The lock of the sets' one writer cannot be taken on the directory.
    #[error("the sets' directory {} cannot be locked for its one writer: {source}", dir.display())]
    Lock {
        /// The sets' directory.
        dir: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The set cannot be written.
    #[error("the set {} cannot be written: {source}", path.display())]
    Write {
        /// The set's file.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The file beside a set that holds what lusid wrote of each secret's
    /// file is refused, for what `source` says, which names the file. It
    /// is held to what a set is held to, and to one thing more
    /// ([`SetError::SecretsNotKept`]). A removal of a secret's file reads
    /// it. Mend it, or move it away: each secret's file the set names is
    /// then left on the machine when its item is dropped.
    #[error(
        "the file beside a set that holds what lusid wrote of each secret's file is read as a set is, and is refused: {source}"
    )]
    Secrets {
        /// Why the file is refused.
        #[source]
        source: Box<SetError>,
    },

    /// The file beside a set that holds what lusid wrote of each secret's
    /// file is another user's, or one that another user can read or
    /// write: a guess at a secret can be checked against what it holds.
    /// Give it to `wanted` with mode `0600`.
    #[error(
        "{} is not a file that uid {wanted} alone can read and write: its owner is uid {owner} and its mode is {mode:o}", path.display()
    )]
    SecretsNotKept {
        /// The file.
        path: PathBuf,
        /// The user it has to be.
        wanted: u32,
        /// The user that owns it.
        owner: u32,
        /// Its permission bits.
        mode: u32,
    },

    /// The file that holds what lusid wrote of each secret's file is
    /// root's alone to read, and this worker, which is not root, could
    /// not read it as root: `why` is what `sudo`, or the start of this
    /// worker it ran, said. `keys` are the secrets' files the run was to
    /// remove, or as a preview to read, each of which is held against
    /// what that file says. Nothing was probed, removed or changed.
    #[error(
        "{} is root's alone to read, and this worker (uid {uid}) did not come to read it as root under sudo, which the removal of a secret's file the description stopped naming needs ({}): {why}", path.display(), keys.iter().map(AtomKey::to_string).collect::<Vec<_>>().join(", ")
    )]
    SecretsNotReadAsRoot {
        /// The file.
        path: PathBuf,
        /// The user this worker runs as.
        uid: u32,
        /// The secrets' files that were to be removed.
        keys: Vec<AtomKey>,
        /// What `sudo`, or the start it ran, said.
        why: String,
    },

    /// The set under its writer's lock does not hold an entry as the run
    /// read it before it took the lock: another run wrote the set
    /// between the two. None of the entries named with it was forgotten,
    /// and nothing was removed: where it is a removal's entry, what the
    /// run forgot before it stays forgotten. Run again.
    #[error(
        "the set {} does not hold {key} as this run read it before it became the set's writer: another run wrote the set in between, so none of the entries named with it was forgotten and nothing was removed, and a new run reads the set as it is now", path.display()
    )]
    NotAsRead {
        /// The set's file.
        path: PathBuf,
        /// The first key the set holds otherwise, or no more.
        key: AtomKey,
    },
}

impl Sets {
    /// The machine's own sets, where [`machines_sets_dir`] says for the
    /// system this worker was built for ([`OsKind::BUILT_FOR`]), the one
    /// system it runs on. They are root's, and on Windows the system's
    /// and the administrators'.
    pub fn of_the_machine() -> Result<Self, PathsError> {
        Ok(Self {
            dir: machines_sets_dir(OsKind::BUILT_FOR, |name| std::env::var(name))?,
            owner: Owner::Root,
            machines: None,
        })
    }

    /// A user's own sets: in `sets` under `state_dir`, the worker's
    /// state directory, and the worker's own user's, held to the three
    /// things the machine's are held to as root's. `machines` are the
    /// machine's sets, which a run of these reads beside them.
    pub fn of_a_user(state_dir: &Path, machines: Sets) -> Self {
        Self {
            dir: state_dir.join("sets"),
            owner: Owner::ThisUser,
            machines: Some(Box::new(machines)),
        }
    }

    /// The sets of a run told `side`, by a worker that is root or is
    /// not, `is_root`, and was told `offline`: the machine's for a run told no side and
    /// for one told the machine's, and a user's own for a user's
    /// ([`Sets::of_a_user`]). `handed` is
    /// the directory a test handed the worker in place of the machine's
    /// own, and `state_dir` the worker's state directory.
    ///
    /// Two runs are refused by name. A user's run is refused a worker
    /// that is root, whose run is the machine's. A run told either side
    /// is refused a worker told its machine is not booted, which applies
    /// the whole description.
    pub fn of_a_run(
        side: Option<Side>,
        handed: Option<PathBuf>,
        state_dir: &Path,
        is_root: bool,
        offline: bool,
    ) -> Result<Self, SetError> {
        let machines = match handed {
            Some(dir) => Sets::handed(dir),
            None => Sets::of_the_machine()?,
        };
        match side {
            None => Ok(machines),
            Some(Side::User) if is_root => Err(SetError::UsersRunAsRoot),
            Some(side) if offline => Err(SetError::SideOffline { side }),
            Some(Side::Machine) => Ok(machines),
            Some(Side::User) => Ok(Sets::of_a_user(state_dir, machines)),
        }
    }

    /// The sets in `dir`, a directory a test handed the worker, which are
    /// the worker's own user's.
    pub fn handed(dir: PathBuf) -> Self {
        Self {
            dir,
            owner: Owner::ThisUser,
            machines: None,
        }
    }

    /// The set a file of the sets' directory named `file_name` is, by
    /// its name alone: `None` for a file that does not end as a set
    /// does, which is no set. One that ends so under no set's name is
    /// refused as another set is ([`SetError::Other`]).
    fn set_named_by(&self, file_name: &str) -> Result<Option<SetName>, SetError> {
        let Some(stem) = file_name.strip_suffix(SET_SUFFIX) else {
            return Ok(None);
        };
        let name = stem.parse().map_err(|error| SetError::Other {
            source: Box::new(SetError::NotNamedAsASet {
                path: self.dir.join(file_name),
                error,
            }),
        })?;
        Ok(Some(name))
    }

    fn set_path(&self, name: &SetName) -> PathBuf {
        self.dir.join(format!("{name}{SET_SUFFIX}"))
    }

    fn secrets_path(&self, name: &SetName) -> PathBuf {
        self.dir.join(format!("{name}{SECRETS_SUFFIX}"))
    }

    /// Read what lusid wrote of each secret's file of the set `name`,
    /// from the file beside the set, as its owner. None where there is
    /// no sets' directory, or no such file in it. Nothing is made.
    ///
    /// This holds no lock, as [`Sets::others`] holds none: the file is
    /// written whole and renamed into place.
    pub fn secrets_wrote(&self, name: &SetName) -> Result<SecretsWrote, SetError> {
        match self.open()? {
            Some(dir) => self.read_secrets_in(&dir, name),
            None => Ok(SecretsWrote::default()),
        }
    }

    /// [`Sets::secrets_wrote`], for whoever the worker is. One that may
    /// not read the machine's own file starts its own binary under
    /// `sudo` ([`Command::sudo`]) as what says it
    /// ([`say_secrets_wrote`]), and reads the one line that start
    /// writes down a pipe of their own. On a machine that is not booted
    /// nothing runs under `sudo`, `offline`, and the worker reads as
    /// itself, or is refused by the file's name.
    ///
    /// `keys` are the secrets' files the run holds against what this
    /// gives, for the refusal to name.
    pub async fn read_secrets_wrote(
        &self,
        name: &SetName,
        offline: bool,
        keys: &[AtomKey],
    ) -> Result<SecretsWrote, SetError> {
        if offline || !self.need_root() {
            return self.secrets_wrote(name);
        }
        let not_read = |why: String| self.secrets_not_read_as_root(name, keys, why);
        let helper = crate::askpass::helper().map_err(|error| not_read(error.to_string()))?;
        let mut says = Command::new(helper);
        says.arg(SECRETS_OF).arg(name.as_str());
        let said = says
            .sudo()
            .run()
            .await
            .map_err(|error| not_read(error.to_string()))?;
        // Not the parser's own words, which can quote what was said.
        serde_json::from_slice(&said).map_err(|error| {
            not_read(format!(
                "what it said is no answer, at column {}",
                error.column()
            ))
        })
    }

    /// What a worker that is not root says where it was not granted root
    /// to read what lusid wrote of the secrets' files `keys` of the set
    /// `name`: `why` is what `sudo` said, or the run's own words for how
    /// its `sudo` ended.
    pub fn secrets_not_read_as_root(
        &self,
        name: &SetName,
        keys: &[AtomKey],
        why: String,
    ) -> SetError {
        let uid = match lusid_fs::effective_uid() {
            Ok(uid) => uid,
            Err(refused) => return refused.into(),
        };
        SetError::SecretsNotReadAsRoot {
            path: self.secrets_path(name),
            uid,
            keys: keys.to_vec(),
            why,
        }
    }

    /// Read the set `name`, as a run that writes none does. `None` where
    /// there is no sets' directory, or no file of the name in it: the run
    /// has no set. Nothing is made.
    pub fn read(&self, name: &SetName) -> Result<Option<Set>, SetError> {
        match self.open()? {
            Some(dir) => self.read_in(&dir, name),
            None => Ok(None),
        }
    }

    /// Read every set of the directory but `name`, the run's own, for
    /// the keys they hold. None where there is no sets' directory.
    /// Nothing is made.
    ///
    /// The sets are the files `<name>.json`, each read through the
    /// directory as it was opened and checked, and held to the three
    /// things the run's own is ([`Sets::read`]). One that fails them,
    /// does not read, or is named by no set's name refuses the run
    /// ([`SetError::Other`]): it is never read as a set that holds
    /// nothing. A `<name>.json.new` file is a write that has not landed,
    /// and no set, and so is any file that ends another way.
    ///
    /// This holds no lock. Every write of a set is a rename of a whole
    /// file, so a set that another run writes meanwhile is read as it
    /// was or as it is. A set first made while the directory is listed
    /// may be missed, and POSIX leaves open whether a listing under way
    /// shows one that is renamed over.
    ///
    /// A user's own sets ([`Sets::of_a_user`]) give every set of the
    /// machine's too, the one of the run's own name among them, each
    /// read as the machine's are and said as the machine's: a thing the
    /// machine's description holds is never a user's run to remove.
    pub fn others(&self, name: &SetName) -> Result<Others, SetError> {
        let mut others = Others::of(self.every_but(Some(name))?);
        if let Some(machines) = &self.machines {
            for set in machines.every_but(None)? {
                others.hold(said_as_the_machines(&set.name), set.entries);
            }
        }
        Ok(others)
    }

    /// Every set of the directory but `name`, in the order of their
    /// names, so a key's sets are named in one order from run to run.
    /// None where there is no sets' directory.
    fn every_but(&self, name: Option<&SetName>) -> Result<Vec<Set>, SetError> {
        let Some(dir) = self.open()? else {
            return Ok(Vec::new());
        };
        let other = |source: SetError| SetError::Other {
            source: Box::new(source),
        };
        let mut names = self.names_in(&dir)?;
        names.retain(|listed| Some(listed) != name);
        names.sort();
        let mut sets = Vec::new();
        for listed in &names {
            // One that went since it was listed is no set any more.
            sets.extend(self.read_in(&dir, listed).map_err(other)?);
        }
        Ok(sets)
    }

    /// The name of every set in `dir`, the directory as it was opened
    /// and checked: of each file that ends as a set does. A file that
    /// ends so under no set's name is refused as another set is
    /// ([`SetError::Other`]), and a directory that cannot be listed as
    /// the directory ([`SetError::ReadDir`]).
    #[cfg(unix)]
    fn names_in(&self, dir: &File) -> Result<Vec<SetName>, SetError> {
        let unread = |error: Errno| SetError::ReadDir {
            dir: self.dir.clone(),
            source: error.into(),
        };
        // Opened anew through the directory, so the listing starts at
        // its first entry whatever else read it.
        let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
        let mut listing = Dir::openat(dir, ".", flags, Mode::empty()).map_err(unread)?;
        let mut names = Vec::new();
        for entry in listing.iter() {
            let entry = entry.map_err(unread)?;
            let file_name = entry.file_name().to_string_lossy();
            names.extend(self.set_named_by(&file_name)?);
        }
        Ok(names)
    }

    /// Read the sets again for a run that is their one writer by now,
    /// before it removes the things of `entries`: its first reading
    /// held no lock, so another run may have written a set since. The
    /// set `name`, the run's own, is held to `entries`, each whole as
    /// the run first read it ([`SetError::NotAsRead`]), and the other
    /// sets are read as [`Sets::others`] reads them.
    ///
    /// The caller holds the lock on the sets' directory, itself or by
    /// the start of itself that keeps its set as root, so no set of it
    /// is written between this reading and the end of the run but by
    /// the run: what this gives is what a removal may delete on. A
    /// user's run holds no lock on the machine's sets, which it reads
    /// here too: one the machine's run writes after this is not seen.
    pub fn read_again(&self, name: &SetName, entries: &[Entry]) -> Result<Others, SetError> {
        let as_read = match self.read(name)? {
            Some(set) => set.holds_as_read(entries),
            // A set that has gone holds none of them.
            None => entries
                .first()
                .map_or(Ok(()), |entry| Err(entry.key.clone())),
        };
        as_read.map_err(|key| SetError::NotAsRead {
            path: self.set_path(name),
            key,
        })?;
        self.others(name)
    }

    /// Become the one writer of the set `name` and write it, with `plan`
    /// as the plan file that wrote it, over the name an earlier plan file
    /// left. The directory and the one above it are made where they are
    /// missing, at `0755`, and the set at `0644`. Any directory missing
    /// above those two is made as the umask has it: it is none of
    /// lusid's, and on a machine it is there: `/var/lib` on Linux.
    ///
    /// A set that is there is read first, and refused as [`Sets::read`]
    /// refuses it. Its entries stay as they were. Refused too where
    /// another run writes a set of this directory, and where this worker
    /// may not write the machine's sets ([`Sets::may_be_kept`]).
    pub fn keep(&self, name: &SetName, plan: &str) -> Result<Kept, SetError> {
        self.may_be_kept()?;
        let unmade = |source| SetError::MakeDir {
            dir: self.dir.clone(),
            source,
        };
        let made_above = || {
            // A path of one part has an empty one above it, which is the
            // directory the worker stands in.
            let named = |dir: &&Path| !dir.as_os_str().is_empty();
            if let Some(above) = self.dir.parent().filter(named) {
                if let Some(higher) = above.parent().filter(named) {
                    std::fs::create_dir_all(higher)?;
                }
                self.make_dir(above)?;
            }
            Ok(())
        };
        made_above().map_err(unmade)?;
        // Before anything is made in it: a directory that stood there
        // already is held to its writers first, where its system holds
        // one.
        self.above_is_held()?;
        self.make_dir(&self.dir).map_err(unmade)?;
        let dir = self.open()?.ok_or_else(|| SetError::ReadDir {
            dir: self.dir.clone(),
            source: io::ErrorKind::NotFound.into(),
        })?;
        let path = self.set_path(name);
        // Held on the directory as this run opened it, to the end of the
        // run, and never waited for: whoever holds it is the writer.
        let lock = match writer_s_lock(&dir) {
            Ok(lock) => lock,
            Err(TryLockError::WouldBlock) => {
                return Err(SetError::Written {
                    path,
                    dir: self.dir.clone(),
                });
            }
            Err(TryLockError::Error(source)) => {
                return Err(SetError::Lock {
                    dir: self.dir.clone(),
                    source,
                });
            }
        };
        // Under the lock, so what is read is what the write goes over.
        let (was, entries) = match self.read_in(&dir, name)? {
            Some(found) => (Some(found.plan), found.entries),
            None => (None, Vec::new()),
        };
        let secrets = self.read_secrets_in(&dir, name)?;
        let kept = Kept {
            dir,
            _lock: lock,
            path,
            secrets_path: self.secrets_path(name),
            secrets,
            name: name.clone(),
            #[cfg(windows)]
            owner: self.owner,
            set: Set {
                version: SET_VERSION,
                name: name.to_string(),
                plan: plan.to_owned(),
                entries,
            },
        };
        kept.write()?;
        match was {
            Some(was) if was != plan => {
                info!(set = %name, %was, now = %plan, "the set was last written by another plan file, and holds this one's name now");
            }
            Some(_) => debug!(set = %name, "the set is kept"),
            None => info!(set = %name, path = %kept.path.display(), "made the set"),
        }
        Ok(kept)
    }

    /// Whether these sets are root's and this worker is not: an apply then
    /// keeps its set by [`Sets::keep_as_root`], which is a step of the
    /// run under `sudo`, whatever its plan holds.
    pub fn need_root(&self) -> bool {
        self.may_be_kept().is_err()
    }

    /// What a worker that is not root says where it was not granted root
    /// to keep the set `name`: `why` is what `sudo` said, or the run's own
    /// words for how its `sudo` ended.
    pub fn not_kept_as_root(&self, name: &SetName, why: String) -> SetError {
        let uid = match lusid_fs::effective_uid() {
            Ok(uid) => uid,
            Err(refused) => return refused.into(),
        };
        SetError::NotKeptAsRoot {
            path: self.set_path(name),
            dir: self.dir.clone(),
            uid,
            why,
        }
    }

    /// Keep the set `name` as [`Sets::keep`] does, as root, for a worker
    /// that is not: start this worker's own binary under `sudo`
    /// ([`Command::sudo`]) as what keeps a set until it is let go
    /// ([`keep_until_let_go`]), and wait for its word that the set is
    /// written and held. That start is the one writer of the machine's
    /// sets until the [`KeptAsRoot`] is let go or dropped. These are the
    /// machine's own sets: that start takes no directory.
    ///
    /// The run has authenticated to `sudo` by now, so `sudo` asks nothing
    /// here. Where it wants a password all the same, its helper gives
    /// none, and this is refused with what `sudo` said.
    ///
    /// The binary is named as the helper `sudo` asks is
    /// (`askpass::helper`): on Linux by the link the system keeps to this
    /// process's program, since a newer worker that is renamed over this
    /// one's path mid-run is another version's, and on macOS by the path
    /// the worker was started from.
    pub async fn keep_as_root(&self, name: &SetName, plan: &str) -> Result<KeptAsRoot, SetError> {
        let not_kept = |why: String| self.not_kept_as_root(name, why);
        let helper = crate::askpass::helper().map_err(|error| not_kept(error.to_string()))?;
        let mut keeper = Command::new(helper);
        keeper
            .arg(KEEP_SET)
            .arg(name.as_str())
            .arg(OF_PLAN)
            .arg(plan);
        let CommandOutput {
            id: _,
            stdout,
            stderr,
            stdin,
            status,
        } = keeper
            .sudo()
            .output()
            .await
            .map_err(|error| not_kept(error.to_string()))?;
        // Read beside the stdout, so that neither waits on the other's
        // pipe, and to the keeper's end, so that it never waits on this.
        let said = tokio::spawn(async move {
            let mut said = Vec::new();
            let mut stderr = stderr.take(SAID_MAX);
            let _ = stderr.read_to_end(&mut said).await;
            let _ = tokio::io::copy(stderr.get_mut(), &mut tokio::io::sink()).await;
            String::from_utf8_lossy(&said).trim_end().to_owned()
        });
        let mut line = String::new();
        let mut stdout = BufReader::new(stdout);
        let read = stdout.read_line(&mut line).await;
        if read.is_ok() && line.trim_end() == kept_line(name) {
            info!(set = %name, "the set is kept, by a start of this worker as root");
            return Ok(KeptAsRoot {
                path: self.set_path(name),
                stdin,
                stdout,
                status,
            });
        }
        // No word that the set is kept: `sudo` ran nothing, or what it ran
        // was refused the set. Each has said which, and has ended or ends
        // as its stdin does.
        drop(stdin);
        let _ = status.await;
        let said = said
            .await
            .unwrap_or_else(|error| format!("what it said could not be read: {error}"));
        Err(not_kept(said))
    }

    /// Whether this worker may write these sets, which rests on who it
    /// runs as alone: nothing is read or made. An apply asks before it
    /// asks anyone for a password.
    ///
    /// A worker's own sets it may always write, and who it runs as is
    /// not read for them.
    #[cfg(unix)]
    pub fn may_be_kept(&self) -> Result<(), SetError> {
        match self.owner {
            Owner::ThisUser => Ok(()),
            Owner::Root => self.may_be_written_by(lusid_fs::effective_uid()?),
        }
    }

    /// Windows's case: always. A process there has no uid to read, and
    /// a worker starts no `sudo` to keep a set as another. The run that
    /// keeps the machine's sets is one its worker's rights gave the
    /// machine's side (`rights::side_by`), an administrator's, and any
    /// other keeps sets of its own. A worker that holds no such rights
    /// and is handed the machine's sets all the same is refused by the
    /// system, by name, as it makes the directory or writes the set.
    #[cfg(windows)]
    pub fn may_be_kept(&self) -> Result<(), SetError> {
        Ok(())
    }

    /// Whether a worker that runs as `uid` may write these sets: the
    /// machine's own are root's alone to write.
    #[cfg(any(unix, test))]
    fn may_be_written_by(&self, uid: u32) -> Result<(), SetError> {
        match self.owner {
            Owner::Root if uid != 0 => Err(SetError::NotRoot {
                dir: self.dir.clone(),
                uid,
            }),
            Owner::Root | Owner::ThisUser => Ok(()),
        }
    }

    /// Unix's case: nothing above the sets is held, and the answer is
    /// that it is there. The directory above the machine's is made
    /// under one that only root writes, `/var/lib` on Linux, and any
    /// other directory lies under what is its user's already.
    #[cfg(unix)]
    fn above_is_held(&self) -> Result<bool, SetError> {
        Ok(true)
    }

    /// Make the directory `dir` at mode `0755`, whatever the umask, where
    /// nothing stands there. What stands there is left as it is.
    #[cfg(unix)]
    fn make_dir(&self, dir: &Path) -> io::Result<()> {
        match std::fs::create_dir(dir) {
            Ok(()) => std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Open the directory and hold it to the three things a set rests on:
    /// it is a real directory, it is its owner's, and nobody else can
    /// write it. `None` where nothing stands there. A link is not
    /// followed: whoever put it there chose where it leads.
    #[cfg(unix)]
    fn open(&self) -> Result<Option<File>, SetError> {
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.dir);
        let dir = match opened {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
                return Err(SetError::DirNotReal {
                    dir: self.dir.clone(),
                });
            }
            Err(source) => {
                return Err(SetError::ReadDir {
                    dir: self.dir.clone(),
                    source,
                });
            }
        };
        // Of the open directory (fstat(2)), not of the path.
        let found = dir.metadata().map_err(|source| SetError::ReadDir {
            dir: self.dir.clone(),
            source,
        })?;
        let (wanted, mode) = (self.owner.uid(), found.mode() & 0o7777);
        if found.uid() != wanted || mode & 0o022 != 0 {
            return Err(SetError::DirNotKept {
                dir: self.dir.clone(),
                wanted,
                owner: found.uid(),
                mode,
            });
        }
        Ok(Some(dir))
    }

    /// Read the set `name` through `dir`, the directory as it was opened
    /// and checked, and hold its file to the same three things. `None`
    /// where no file of the name is there.
    #[cfg(unix)]
    fn read_in(&self, dir: &File, name: &SetName) -> Result<Option<Set>, SetError> {
        let path = self.set_path(name);
        let unread = |source: io::Error| SetError::Read {
            path: path.clone(),
            source,
        };
        // No wait on a FIFO, which is refused below as no real file.
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
        let file_name = format!("{name}{SET_SUFFIX}");
        let mut file: File = match openat(dir, file_name.as_str(), flags, Mode::empty()) {
            Ok(file) => file.into(),
            Err(Errno::ENOENT) => return Ok(None),
            Err(Errno::ELOOP) => return Err(SetError::NotReal { path }),
            Err(error) => return Err(unread(error.into())),
        };
        let found = file.metadata().map_err(unread)?;
        if !found.is_file() {
            return Err(SetError::NotReal { path });
        }
        let (wanted, mode) = (self.owner.uid(), found.mode() & 0o7777);
        if found.uid() != wanted || mode & 0o022 != 0 {
            return Err(SetError::NotKept {
                path,
                wanted,
                owner: found.uid(),
                mode,
            });
        }
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(unread)?;
        read_set(&text, name, &path).map(Some)
    }

    /// Read what lusid wrote of each secret's file of the set `name`
    /// through `dir`, the directory as it was opened and checked. None
    /// where no such file is there. The file is held to the three things
    /// a set's is, and to a fourth: nobody but its owner reads it. Each
    /// refusal names the file ([`SetError::Secrets`]).
    #[cfg(unix)]
    fn read_secrets_in(&self, dir: &File, name: &SetName) -> Result<SecretsWrote, SetError> {
        let path = self.secrets_path(name);
        let refused = |source: SetError| SetError::Secrets {
            source: Box::new(source),
        };
        let unread = |source: io::Error| {
            refused(SetError::Read {
                path: path.clone(),
                source,
            })
        };
        // Not the parser's own words, which can quote what the file
        // holds: where it reads no further is enough to mend it by.
        let not_read = |error: serde_json::Error| {
            unread(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "it does not read as what lusid wrote of a set's secrets, at line {} column {}",
                    error.line(),
                    error.column()
                ),
            ))
        };
        // No wait on a FIFO, which is refused below as no real file.
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
        let file_name = format!("{name}{SECRETS_SUFFIX}");
        let mut file: File = match openat(dir, file_name.as_str(), flags, Mode::empty()) {
            Ok(file) => file.into(),
            Err(Errno::ENOENT) => return Ok(SecretsWrote::default()),
            Err(Errno::ELOOP) => return Err(refused(SetError::NotReal { path })),
            Err(error) => return Err(unread(error.into())),
        };
        let found = file.metadata().map_err(unread)?;
        if !found.is_file() {
            return Err(refused(SetError::NotReal { path }));
        }
        let (wanted, mode) = (self.owner.uid(), found.mode() & 0o7777);
        if found.uid() != wanted || mode & 0o077 != 0 {
            return Err(SetError::SecretsNotKept {
                path,
                wanted,
                owner: found.uid(),
                mode,
            });
        }
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(unread)?;
        let SecretsFile {
            version,
            name: says,
            wrote,
        } = serde_json::from_str(&text).map_err(not_read)?;
        // No set before version 4 had this file, and one that says an
        // earlier version of a set says nothing another way.
        if !(FIRST_VERSION..=SET_VERSION).contains(&version) {
            return Err(refused(SetError::OtherVersion {
                path,
                found: version.into(),
            }));
        }
        if says != name.as_str() {
            return Err(refused(SetError::OtherName {
                path,
                says,
                asked: name.clone(),
            }));
        }
        Ok(wrote)
    }
}

/// Take the lock of the one writer of the sets in `dir`, the directory
/// as it was opened and checked, with no wait. Unix's case: the lock is
/// on the directory itself, so nothing more is held, and no file is
/// left.
#[cfg(unix)]
fn writer_s_lock(dir: &File) -> Result<Option<File>, TryLockError> {
    dir.try_lock().map(|()| None)
}

/// Windows's case: the lock is on the file [`WRITERS_LOCK`] in the
/// directory, which is returned to be held as long as the writer
/// writes. A directory's handle takes no lock there: read on Windows 11
/// 26H2 on 2026-12-23, `LockFileEx` on one failed with the system's
/// error 87, and on a file a second handle's try was refused until the
/// first was closed.
// Note(cc): in the machine's sets every signed-in user may open this
// file to read, and `LockFileEx`'s page asks only for a handle opened
// to read or to write. So a user's program can likely hold the
// machine's one writer out, as any user on Linux can with `flock` on
// the directory. Inferred from the page, and run on no machine. A list
// of its own for this one file, when a slice holds the machine's sets
// against a user who means to stop a run.
#[cfg(windows)]
fn writer_s_lock(dir: &File) -> Result<Option<File>, TryLockError> {
    let lock = crate::alone::lies_at(dir)
        .and_then(|dir| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.join(WRITERS_LOCK))
        })
        .map_err(TryLockError::Error)?;
    lock.try_lock()?;
    Ok(Some(lock))
}

/// Open what stands at `path` itself, a directory or a file, to read,
/// and never what a link there leads to.
#[cfg(windows)]
fn open_itself(path: &Path, share: Option<u32>) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(crate::record::OPENS_THE_DIRECTORY_ITSELF);
    if let Some(share) = share {
        options.share_mode(share);
    }
    options.open(path)
}

/// Windows's case of what opens, lists and reads a sets' directory.
/// Nothing is opened through a directory's handle there, so each file is
/// opened under the path the system gives for the handle
/// ([`lies_at`](crate::alone::lies_at)), which holds no link, and the
/// handle shares no delete, which keeps the directory where it was
/// checked.
#[cfg(windows)]
impl Sets {
    /// Windows's case: make the directory `dir` where nothing stands
    /// there. What stands there is left as it is, and held to its
    /// writers once it is opened.
    ///
    /// A directory of the worker's own takes its access list from the
    /// directory above it, so it is its account's where that one is,
    /// as under a user's `%LOCALAPPDATA%`. One of the machine's is made
    /// the administrators' own, with a list that takes nothing from
    /// above ([`THE_MACHINE_S_DIRECTORY`](crate::alone::THE_MACHINE_S_DIRECTORY)):
    /// `%ProgramData%` would hand it an entry by which every user adds
    /// to what is in it.
    fn make_dir(&self, dir: &Path) -> io::Result<()> {
        let made = match self.owner {
            Owner::ThisUser => std::fs::create_dir(dir),
            Owner::Root => crate::alone::make_dir_as(dir, crate::alone::THE_MACHINE_S_DIRECTORY),
        };
        match made {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
            _ => Ok(()),
        }
    }

    /// Hold the directory above the machine's sets, `lusid`, to the
    /// machine's writers, and say whether it is there: `false` where
    /// nothing stands at it, and so no set of the machine's is there.
    ///
    /// Whoever owns that directory can rename `sets` out of it, and a
    /// read would then find no set where an administrator kept one. Any
    /// user can make it first in `%ProgramData%`. So one that is there
    /// and is not the system's or the administrators' alone to write
    /// is refused by its name ([`SetError::AboveNotHeld`]), as a link
    /// there is, before `sets` is opened and before a writer makes
    /// `sets` in it. A directory a test handed the worker, and a user's own,
    /// lie under what is that account's already, and nothing above
    /// either is read.
    fn above_is_held(&self) -> Result<bool, SetError> {
        let named = |dir: &&Path| !dir.as_os_str().is_empty();
        let above = match (self.owner, self.dir.parent().filter(named)) {
            (Owner::Root, Some(above)) => above,
            (Owner::ThisUser, _) | (Owner::Root, None) => return Ok(true),
        };
        let not_held = |why| SetError::AboveNotHeld {
            dir: above.to_owned(),
            why,
        };
        let unread = |source| not_held(NotHeldAbove::Unread(source));
        let opened = match open_itself(above, None) {
            Ok(opened) => opened,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(source) => return Err(unread(source)),
        };
        let found = opened.metadata().map_err(unread)?;
        if found.file_type().is_symlink() || !found.is_dir() {
            return Err(not_held(NotHeldAbove::NotReal));
        }
        self.held_to_its_writers(&opened, unread)?
            .map_err(|why| not_held(NotHeldAbove::NotKept(why)))?;
        Ok(true)
    }

    /// Hold that `opened`, the directory or a file of it, is its
    /// writers' alone to write, by its owner and its access list
    /// ([`written_by`](crate::alone::written_by)): the worker's own
    /// account's for its own sets, and the system's and the
    /// administrators' for the machine's.
    ///
    /// `unread` makes the error of an owner or a list that cannot be
    /// read, which names what was opened.
    fn held_to_its_writers(
        &self,
        opened: &File,
        unread: impl FnOnce(io::Error) -> SetError,
    ) -> Result<Result<(), NotKept>, SetError> {
        let security = crate::alone::security_of(opened).map_err(unread)?;
        let account = crate::alone::this_account().map_err(|source| SetError::Account {
            dir: self.dir.clone(),
            source,
        })?;
        Ok(crate::alone::written_by(
            &security,
            self.owner.writers(&account),
        ))
    }

    /// Open the directory and hold it to what a set rests on: it is a
    /// real directory, it is its owner's, and no other account can write
    /// it. `None` where nothing stands there. A link, a junction among
    /// them, is opened itself and refused: whoever put it there chose
    /// where it leads. The directory above the machine's is held first
    /// ([`Sets::above_is_held`]).
    fn open(&self) -> Result<Option<File>, SetError> {
        if !self.above_is_held()? {
            return Ok(None);
        }
        let unread = |source| SetError::ReadDir {
            dir: self.dir.clone(),
            source,
        };
        let dir = match open_itself(&self.dir, Some(crate::record::SHARES_NO_DELETE)) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(unread(source)),
        };
        // Each of the open handle, not of the path.
        let found = dir.metadata().map_err(unread)?;
        if found.file_type().is_symlink() || !found.is_dir() {
            return Err(SetError::DirNotReal {
                dir: self.dir.clone(),
            });
        }
        self.held_to_its_writers(&dir, unread)?
            .map_err(|why| SetError::DirNotHeld {
                dir: self.dir.clone(),
                why,
            })?;
        Ok(Some(dir))
    }

    /// The name of every set in `dir`, the directory as it was opened
    /// and checked, as Unix's case gives them.
    fn names_in(&self, dir: &File) -> Result<Vec<SetName>, SetError> {
        let unread = |source| SetError::ReadDir {
            dir: self.dir.clone(),
            source,
        };
        let lies_at = crate::alone::lies_at(dir).map_err(unread)?;
        let mut names = Vec::new();
        for entry in std::fs::read_dir(lies_at).map_err(unread)? {
            let file_name = entry.map_err(unread)?.file_name();
            let file_name = file_name.to_string_lossy();
            names.extend(self.set_named_by(&file_name)?);
        }
        Ok(names)
    }

    /// Read the set `name` in `dir`, the directory as it was opened and
    /// checked, and hold its file to what the directory is held to.
    /// `None` where no file of the name is there. A file keeps the
    /// owner and the access list it was made with when it is renamed
    /// over the set: its directory's for a set of the worker's own, and
    /// the ones the worker gave it for a set of the machine's
    /// ([`Kept::write_whole`]).
    fn read_in(&self, dir: &File, name: &SetName) -> Result<Option<Set>, SetError> {
        let path = self.set_path(name);
        let unread = |source: io::Error| SetError::Read {
            path: path.clone(),
            source,
        };
        let lies_at = crate::alone::lies_at(dir).map_err(unread)?;
        let opened = open_itself(&lies_at.join(format!("{name}{SET_SUFFIX}")), None);
        let mut file = match opened {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(unread(error)),
        };
        let found = file.metadata().map_err(unread)?;
        if found.file_type().is_symlink() || !found.is_file() {
            return Err(SetError::NotReal { path });
        }
        if let Err(why) = self.held_to_its_writers(&file, unread)? {
            return Err(SetError::NotHeld { path, why });
        }
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(unread)?;
        read_set(&text, name, &path).map(Some)
    }

    /// What lusid wrote of each secret's file of the set `name`: none
    /// where no such file is in `dir`, which no worker built for
    /// Windows writes. One that is there is refused by name, never read
    /// as holding nothing.
    fn read_secrets_in(&self, dir: &File, name: &SetName) -> Result<SecretsWrote, SetError> {
        let path = self.secrets_path(name);
        let refused = |source: SetError| SetError::Secrets {
            source: Box::new(source),
        };
        let unread = |source: io::Error| {
            refused(SetError::Read {
                path: path.clone(),
                source,
            })
        };
        let lies_at = crate::alone::lies_at(dir).map_err(unread)?;
        match std::fs::symlink_metadata(lies_at.join(format!("{name}{SECRETS_SUFFIX}"))) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(SecretsWrote::default()),
            Err(error) => Err(unread(error)),
            Ok(_) => Err(unread(io::Error::from(A_SETS_SECRETS))),
        }
    }
}

/// Windows's case of what writes a set that is kept.
#[cfg(windows)]
impl Kept {
    /// The file beside the set is never written on Windows, where no
    /// resource type writes a secret's file yet: anything to write into
    /// it is refused by name. [`Sets::keep`] has refused a file of it
    /// that was there.
    fn write_secrets(&self) -> Result<(), SetError> {
        if self.secrets == SecretsWrote::default() {
            return Ok(());
        }
        Err(SetError::Secrets {
            source: Box::new(SetError::Write {
                path: self.secrets_path.clone(),
                source: io::Error::from(A_SETS_SECRETS),
            }),
        })
    }

    /// Write `text` into the new file `new` of the sets' directory and
    /// rename it over `over`. A set of the worker's own takes its
    /// access list from the directory. One of the machine's is made the
    /// administrators' own, with the list its directory hands on
    /// ([`THE_MACHINE_S_FILE`](crate::alone::THE_MACHINE_S_FILE)): the
    /// next read holds it to that owner, whoever the system would have
    /// given a file this process makes. `mode` says nothing there.
    ///
    /// The rename replaces a set that a reader holds open, and that
    /// reader reads on what it opened. Read on Windows 11 26H2 on
    /// 2026-12-23: with the set held open as Rust opens a file, which
    /// shares deleting, the rename went through, the holder read the
    /// old bytes to their end and a new open read the new ones. With it
    /// held open and no delete shared the rename failed with the
    /// system's error 5, and the set read as it was. No page of
    /// Microsoft's calls the rename atomic.
    fn write_whole(&self, text: &str, new: &str, over: &str, _mode: u32) -> io::Result<()> {
        let dir = crate::alone::lies_at(&self.dir)?;
        let new = dir.join(new);
        // One a killed writer left is no part of anything.
        match std::fs::remove_file(&new) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut file = match self.owner {
            Owner::ThisUser => std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&new)?,
            Owner::Root => crate::alone::make_file_as(&new, crate::alone::THE_MACHINE_S_FILE)?,
        };
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&new, dir.join(over))
    }
}

/// Read `text`, what the file at `path` holds, as the set `asked`: the
/// version first, so a set of another version is refused as that, whatever
/// else it holds.
fn read_set(text: &str, asked: &SetName, path: &Path) -> Result<Set, SetError> {
    #[derive(Deserialize)]
    struct Versioned {
        version: u64,
    }
    let not_a_set = |source| SetError::NotASet {
        path: path.to_owned(),
        source,
    };
    let Versioned { version } = serde_json::from_str(text).map_err(not_a_set)?;
    if !(u64::from(FIRST_VERSION)..=u64::from(SET_VERSION)).contains(&version) {
        return Err(SetError::OtherVersion {
            path: path.to_owned(),
            found: version,
        });
    }
    let mut set: Set = serde_json::from_str(text).map_err(not_a_set)?;
    if version < u64::from(READ_ALONE_BEFORE) {
        for entry in &mut set.entries {
            if entry.key.resource_type() == AptRepo::ID && entry.first.made() {
                entry.first = First::Thing(Did::Changed);
            }
        }
    }
    if set.name != asked.as_str() {
        return Err(SetError::OtherName {
            path: path.to_owned(),
            says: set.name,
            asked: asked.clone(),
        });
    }
    Ok(set)
}

/// A set as its one writer holds it, from the apply's first write of it to
/// the end of the run. No other run writes a set of its directory until
/// this is dropped: the lock is on the directory this holds open, or on
/// Windows on a file in it, and goes with it.
#[derive(Debug)]
pub struct Kept {
    /// The sets' directory, as it was opened and checked, and locked:
    /// every write goes through it, whatever stands at its path by then.
    dir: File,

    /// The file the writer's lock is on, where it is not on the
    /// directory itself: on Windows, held open for as long as this is.
    _lock: Option<File>,

    /// Where the set is, for a message alone.
    path: PathBuf,

    /// Where the file beside the set is that holds what lusid wrote of
    /// each secret's file, for a message alone.
    secrets_path: PathBuf,

    name: SetName,

    /// Whose the set is, which on Windows says what its file is made
    /// with. Unix's write is told a mode.
    #[cfg(windows)]
    owner: Owner,

    /// What the set holds, as its last write left it.
    set: Set,

    /// What lusid wrote of each secret's file the set names, as the last
    /// write of the file beside the set left it.
    secrets: SecretsWrote,
}

impl Kept {
    /// What the set holds.
    pub fn set(&self) -> &Set {
        &self.set
    }

    /// Write the set whole: into a new file beside it, for its owner to
    /// write and everyone to read, which is then renamed over it. A
    /// reader finds the set as it was or as it is, and never a part.
    fn write(&self) -> Result<(), SetError> {
        let unwritten = |source: io::Error| SetError::Write {
            path: self.path.clone(),
            source,
        };
        let mut text = serde_json::to_string(&self.set).map_err(|error| unwritten(error.into()))?;
        text.push('\n');
        let new = format!("{}{NEW_SUFFIX}", self.name);
        let set = format!("{}{SET_SUFFIX}", self.name);
        self.write_whole(&text, &new, &set, 0o644)
            .map_err(unwritten)
    }

    /// Write the file beside the set whole, as the set is written, for
    /// its owner alone to read and write. Where it holds nothing, no
    /// file is left there: a set that names no secret's file has nothing
    /// beside it.
    #[cfg(unix)]
    fn write_secrets(&self) -> Result<(), SetError> {
        let unwritten = |source: io::Error| SetError::Secrets {
            source: Box::new(SetError::Write {
                path: self.secrets_path.clone(),
                source,
            }),
        };
        let new = format!("{}{NEW_SECRETS_SUFFIX}", self.name);
        let secrets = format!("{}{SECRETS_SUFFIX}", self.name);
        if self.secrets == SecretsWrote::default() {
            return match unlinkat(&self.dir, secrets.as_str(), UnlinkatFlags::NoRemoveDir) {
                Ok(()) | Err(Errno::ENOENT) => Ok(()),
                Err(error) => Err(unwritten(error.into())),
            };
        }
        let file = SecretsFile {
            version: SET_VERSION,
            name: self.name.to_string(),
            wrote: self.secrets.clone(),
        };
        let mut text = serde_json::to_string(&file).map_err(|error| unwritten(error.into()))?;
        text.push('\n');
        self.write_whole(&text, &new, &secrets, 0o600)
            .map_err(unwritten)
    }

    /// Write `text` into the new file `new` of the sets' directory, at
    /// `mode` from its first byte, whatever the umask, and rename it
    /// over `over`.
    #[cfg(unix)]
    fn write_whole(&self, text: &str, new: &str, over: &str, mode: u32) -> io::Result<()> {
        // One a killed writer left is no part of anything.
        match unlinkat(&self.dir, new, UnlinkatFlags::NoRemoveDir) {
            Ok(()) | Err(Errno::ENOENT) => {}
            Err(error) => return Err(error.into()),
        }
        let flags = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC;
        // Made for its owner alone, so that nobody else reads it before
        // its mode is set.
        let mut file: File = openat(&self.dir, new, flags, Mode::from_bits_truncate(0o600))?.into();
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        renameat(&self.dir, new, &self.dir, over)?;
        Ok(())
    }

    /// Record `entries` in the set ([`Set::record`]) and write it. They
    /// are on disk once this returns.
    ///
    /// `secrets` holds what lusid wrote of each of them that is a
    /// secret's file ([`Wrote::Secret`]), and goes into the file beside
    /// the set, which is written first: at no instant does the set name
    /// a secret's file of this apply with the digest of an earlier one
    /// beside it. An entry that is recorded with none there has none
    /// kept, so its file is left when it is dropped.
    pub fn record(
        &mut self,
        entries: Vec<Entry>,
        mut secrets: SecretsWrote,
    ) -> Result<(), SetError> {
        let mut kept = self.secrets.clone();
        for entry in &entries {
            let wrote = secrets
                .take(&entry.key)
                .filter(|_| entry.wrote == Some(Wrote::Secret));
            match wrote {
                Some(wrote) => kept.hold(entry.key.clone(), wrote),
                None => drop(kept.take(&entry.key)),
            }
        }
        self.keep_secrets(kept)?;
        self.set.record(entries);
        self.write()
    }

    /// Forget `entries` ([`Set::forget`]) and write the set: all of them,
    /// or none where the set does not hold each as named, which is
    /// refused. The set is on disk without them once this returns, and
    /// then the file beside it without what lusid wrote of each.
    pub fn forget(&mut self, entries: &[Entry]) -> Result<(), SetError> {
        self.set
            .forget(entries)
            .map_err(|key| SetError::NotAsRead {
                path: self.path.clone(),
                key,
            })?;
        self.write()?;
        let mut kept = self.secrets.clone();
        for entry in entries {
            kept.take(&entry.key);
        }
        self.keep_secrets(kept)
    }

    /// Hold `secrets` as what lusid wrote of each secret's file, and
    /// write the file beside the set where that differs from what it
    /// holds.
    fn keep_secrets(&mut self, secrets: SecretsWrote) -> Result<(), SetError> {
        if secrets == self.secrets {
            return Ok(());
        }
        self.secrets = secrets;
        self.write_secrets()
    }
}

/// What a worker that is not root asks of the start that keeps its set,
/// as one line of JSON down that start's stdin:
/// `{"record":{"entries":[...],"secrets":{...}}}`, the entries of an epoch
/// to record with what lusid wrote of each secret's file among them, or
/// `{"forget":[...]}`, entries to forget, each whole as the worker read
/// it. The line goes down a pipe of the two alone, and is logged nowhere.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Asked {
    Record {
        entries: Vec<Entry>,
        #[serde(default)]
        secrets: SecretsWrote,
    },
    Forget(Vec<Entry>),
}

/// What the start that keeps a set answers a line with, as one line of
/// JSON: `{"recorded":2}` or `{"forgotten":2}`, how many entries it was
/// handed, once the set is on disk with them or without them, or
/// `{"not_done":"<why>"}`, with the set as it was.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    Recorded(usize),
    Forgotten(usize),
    NotDone(String),
}

/// Do in `kept` what `line` asks, an [`Asked`], and give the answer to
/// write back.
///
/// Root writes here what a worker that is not root hands it, as that
/// worker read its plan: a line of any length, and entries held to their
/// shape alone. A removal deletes on such an entry, and that gives the
/// worker nothing it lacked: `sudo` granted it root to start this, so it
/// could delete the thing itself, and the removal of an entry under
/// `sudo` is that worker's own `sudo` again. Nobody whom `sudo` grants
/// nothing reaches this line.
fn answer_line(kept: &mut Kept, line: &str) -> Answer {
    let asked: Asked = match serde_json::from_str(line) {
        Ok(asked) => asked,
        // Not the parser's own words, which can quote the line, and a
        // line may hold what lusid wrote of a secret.
        Err(error) => {
            return Answer::NotDone(format!(
                "the line asks for nothing: it reads no further than column {}",
                error.column()
            ));
        }
    };
    let done = match asked {
        Asked::Record { entries, secrets } => {
            let count = entries.len();
            kept.record(entries, secrets)
                .map(|()| Answer::Recorded(count))
        }
        Asked::Forget(entries) => kept
            .forget(&entries)
            .map(|()| Answer::Forgotten(entries.len())),
    };
    done.unwrap_or_else(|error| Answer::NotDone(error.to_string()))
}

/// The argument that starts the worker's binary as what keeps a set for a
/// worker that is not root, with the set's name.
const KEEP_SET: &str = "--keep-set";

/// The argument that starts the worker's binary as what says what lusid
/// wrote of each secret's file of a set, for a worker that is not root,
/// with the set's name.
const SECRETS_OF: &str = "--secrets-of";

/// Whether `args`, the arguments after the program's name, start the
/// worker's binary as what keeps a set ([`keep_until_let_go`]) or as what
/// says a set's secrets ([`say_secrets_wrote`]), for a worker that is not
/// root. `main` asks before it asks whether `sudo` started it as its
/// helper: each such start is under `sudo` too, which hands it the
/// helper's mark where the machine's sudoers keeps the environment.
pub fn starts_as_root_for_a_worker(args: &[std::ffi::OsString]) -> bool {
    args.first()
        .is_some_and(|first| first == KEEP_SET || first == SECRETS_OF)
}

/// Say what lusid wrote of each secret's file of the machine's set
/// `name`, as [`Sets::secrets_wrote`] reads it: one line of JSON on
/// stdout, an object that holds each by its key. Returns the code the
/// worker exits with: `0`, or `2`, with nothing on stdout and the
/// refusal as one line on stderr, where the file could not be read.
///
/// This is what a worker that is not root starts as root
/// ([`Sets::read_secrets_wrote`]), which reads the line down a pipe of
/// the two alone. One that is not root itself cannot read the file.
pub fn say_secrets_wrote(name: &SetName) -> i32 {
    let wrote = Sets::of_the_machine()
        .map_err(SetError::from)
        .and_then(|sets| sets.secrets_wrote(name));
    match wrote {
        Ok(wrote) => {
            let line = serde_json::to_string(&wrote).expect("what lusid wrote is written as JSON");
            let mut stdout = io::stdout().lock();
            // Where nobody takes the line the worker has gone.
            let _ = writeln!(stdout, "{line}").and_then(|()| stdout.flush());
            0
        }
        Err(error) => {
            // A stderr that has gone changes no exit.
            let _ = writeln!(io::stderr().lock(), "lusid-apply: {error}");
            2
        }
    }
}

/// The argument that gives such a start the name of the plan file that
/// writes the set.
const OF_PLAN: &str = "--of-plan";

/// The most of what `sudo`, or the start it ran, wrote on stderr that an
/// error holds.
const SAID_MAX: u64 = 8 * 1024;

/// The line a start that keeps the set `name` writes on its stdout once
/// the set is written and held, with no line end: one JSON value, as
/// everything the worker writes there is.
fn kept_line(name: &SetName) -> String {
    serde_json::json!({ "kept": name.as_str() }).to_string()
}

/// Keep the machine's set `name`, with `plan` as the plan file that wrote
/// it, as [`Sets::keep`] does, and hold it until stdin ends: whoever
/// started this has let go, or has gone. Until then each line of stdin
/// asks for entries to be recorded or forgotten ([`KeptAsRoot::record`],
/// [`KeptAsRoot::forget`]), answered with one line on stdout once the set
/// is written. Returns the code the worker exits
/// with: `0` once it has let the set go, and `2`, with nothing on stdout
/// and the refusal as one line on stderr, where the set could not be kept.
/// Neither is 1, which `sudo` exits with where it ran nothing.
///
/// This is what a worker that is not root starts as root
/// ([`Sets::keep_as_root`]). The first line of stdout is `{"kept":"<name>"}`,
/// once the set is written. One that is not root itself is refused as any
/// worker that writes the machine's sets is.
///
/// The read of stdin blocks this thread, which runs nothing else.
pub fn keep_until_let_go(name: &SetName, plan: &str) -> i32 {
    let kept = Sets::of_the_machine()
        .map_err(SetError::from)
        .and_then(|sets| sets.keep(name, plan));
    let mut kept = match kept {
        Ok(kept) => kept,
        Err(error) => {
            // A stderr that has gone changes no exit.
            let _ = writeln!(io::stderr().lock(), "lusid-apply: {error}");
            return 2;
        }
    };
    let mut stdout = io::stdout().lock();
    // Where nobody takes the line the worker has gone, and stdin ends.
    let _ = writeln!(stdout, "{}", kept_line(name)).and_then(|()| stdout.flush());
    // A read that fails is a stdin that has ended, and so is an answer
    // nobody takes.
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let answer = answer_line(&mut kept, &line);
        let answer = serde_json::to_string(&answer).expect("an answer is written as JSON");
        if writeln!(stdout, "{answer}")
            .and_then(|()| stdout.flush())
            .is_err()
        {
            break;
        }
    }
    drop(kept);
    0
}

/// A set as a worker that is not root holds it: a start of the worker's
/// own binary as root, under `sudo`, is its one writer
/// ([`keep_until_let_go`]), from the apply's first write of the set until
/// this is let go, or dropped, which ends that start's stdin.
pub struct KeptAsRoot {
    /// Where the set is, for a message alone.
    path: PathBuf,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    status: Pin<Box<dyn Future<Output = Result<ExitStatus, CommandError>> + Send>>,
}

impl fmt::Debug for KeptAsRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeptAsRoot").finish_non_exhaustive()
    }
}

impl KeptAsRoot {
    /// Let the set go, and wait until the start that held it has ended,
    /// so the machine's sets take a writer again once this returns.
    /// Dropping this lets go too, and waits for nothing.
    pub async fn let_go(self) {
        let Self { stdin, status, .. } = self;
        drop(stdin);
        let _ = status.await;
    }

    /// Record `entries` as [`Kept::record`] does, with `secrets`, by the
    /// start that keeps the set: one line down its stdin, and its answer
    /// back once the set is on disk.
    pub async fn record(
        &mut self,
        entries: Vec<Entry>,
        secrets: SecretsWrote,
    ) -> Result<(), SetError> {
        let count = entries.len();
        self.ask(Asked::Record { entries, secrets }, Answer::Recorded(count))
            .await
    }

    /// Forget `entries` as [`Kept::forget`] does, by the start that keeps
    /// the set, which holds it under the lock: one line down its stdin,
    /// and its answer back once the set is on disk without them.
    pub async fn forget(&mut self, entries: Vec<Entry>) -> Result<(), SetError> {
        let count = entries.len();
        self.ask(Asked::Forget(entries), Answer::Forgotten(count))
            .await
    }

    /// Write `asked` to the start that keeps the set as one line, and
    /// read its answer, which is `done` where it did what was asked.
    async fn ask(&mut self, asked: Asked, done: Answer) -> Result<(), SetError> {
        let mut line = serde_json::to_string(&asked).expect("what is asked is written as JSON");
        line.push('\n');
        let mut answer = String::new();
        let answered = async {
            self.stdin.write_all(line.as_bytes()).await?;
            self.stdin.flush().await?;
            self.stdout.read_line(&mut answer).await
        };
        let why = match answered.await {
            Ok(0) => "it has gone, with no answer".to_owned(),
            Ok(_) => match serde_json::from_str::<Answer>(&answer) {
                Ok(read) if read == done => return Ok(()),
                Ok(Answer::NotDone(why)) => why,
                Ok(Answer::Recorded(_) | Answer::Forgotten(_)) | Err(_) => {
                    format!("it answered {:?}, which is no answer", answer.trim_end())
                }
            },
            Err(error) => format!("it has gone: {error}"),
        };
        Err(SetError::NotWrittenAsRoot {
            path: self.path.clone(),
            why,
        })
    }
}

/// A set as the apply that writes it holds it, whoever the worker is.
#[derive(Debug)]
pub enum Keeper {
    /// The worker writes the set itself.
    Itself(Kept),
    /// A start of the worker as root writes it.
    AsRoot(KeptAsRoot),
}

impl Keeper {
    /// Record `entries` in the set, and `secrets`, what lusid wrote of
    /// each secret's file among them, in the file beside it
    /// ([`Kept::record`]): they are on disk once this returns.
    pub async fn record(
        &mut self,
        entries: Vec<Entry>,
        secrets: SecretsWrote,
    ) -> Result<(), SetError> {
        match self {
            Keeper::Itself(kept) => kept.record(entries, secrets),
            Keeper::AsRoot(kept) => kept.record(entries, secrets).await,
        }
    }

    /// Forget `entries`, each named whole as the run read it: the set is
    /// on disk without them once this returns, or holds one of them
    /// otherwise and is refused as it was ([`SetError::NotAsRead`]).
    pub async fn forget(&mut self, entries: Vec<Entry>) -> Result<(), SetError> {
        match self {
            Keeper::Itself(kept) => kept.forget(&entries),
            Keeper::AsRoot(kept) => kept.forget(entries).await,
        }
    }

    /// Let the set go, so the machine's sets take a writer again once
    /// this returns ([`KeptAsRoot::let_go`]).
    pub async fn let_go(self) {
        match self {
            Keeper::Itself(kept) => drop(kept),
            Keeper::AsRoot(kept) => kept.let_go().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where this build's system keeps a machine's sets, on the machine
    /// the tests run on: Windows's is read from its `%ProgramData%`.
    fn this_system_s() -> PathBuf {
        machines_sets_dir(OsKind::BUILT_FOR, |name| std::env::var(name))
            .expect("this machine says where its sets lie")
    }

    /// The machine's own sets on this build's system.
    fn the_machine_s() -> Sets {
        Sets::of_the_machine().expect("this machine says where its sets lie")
    }

    #[test]
    fn a_set_s_name_is_one_word_of_an_id_s_alphabet() {
        for name in ["wormfarm", "wormfarm-nas", "infra-desk-system", "9", "a-"] {
            let set: SetName = name.parse().unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(set.as_str(), name);
        }
    }

    fn name(name: &str) -> SetName {
        name.parse().expect("a set's name")
    }

    #[test]
    fn where_a_machine_s_sets_lie_is_a_case_of_each_system_and_windows_s_is_under_its_program_data()
    {
        // Linux's and a Mac's are constants, and read no variable.
        let never = |name: &str| -> Result<String, VarError> {
            panic!("{name} is read, and the place is a constant")
        };
        assert_eq!(
            machines_sets_dir(OsKind::Linux, never).unwrap(),
            Path::new("/var/lib/lusid/sets")
        );
        assert_eq!(
            machines_sets_dir(OsKind::Macos, never).unwrap(),
            Path::new("/Library/Application Support/lusid/sets")
        );

        let program_data = |value: &'static str| {
            move |name: &str| match name {
                "ProgramData" => Ok(value.to_owned()),
                other => panic!("{other} is read, and ProgramData alone gives the place"),
            }
        };
        assert_eq!(
            machines_sets_dir(OsKind::Windows, program_data(r"C:\ProgramData")).unwrap(),
            Path::new(r"C:\ProgramData\lusid\sets")
        );
        assert_eq!(
            machines_sets_dir(OsKind::Windows, program_data(r"D:\")).unwrap(),
            Path::new(r"D:\lusid\sets")
        );
        // Refused by the variable's name, and never placed elsewhere.
        let not_set = machines_sets_dir(OsKind::Windows, |_| Err(VarError::NotPresent));
        let refused = not_set.unwrap_err();
        assert!(
            matches!(
                refused,
                PathsError::NotSet {
                    name: "ProgramData"
                }
            ),
            "{refused:?}"
        );
        for value in [
            "",
            "ProgramData",
            "/var/lib",
            r"\ProgramData",
            "C:/ProgramData",
        ] {
            let refused = machines_sets_dir(OsKind::Windows, program_data(value)).unwrap_err();
            assert!(
                matches!(&refused, PathsError::NotFromADrive { name: "ProgramData", value: held } if held == value),
                "ProgramData={value}: {refused:?}"
            );
        }

        // This build's own sets are its own system's case.
        assert_eq!(the_machine_s().dir, this_system_s());
        assert_eq!(the_machine_s().owner, Owner::Root);
    }

    // Rests on `/` as the separator of a path on the machine lusid runs
    // on: each place is put together by `Path::join`.
    #[cfg(unix)]
    #[test]
    fn the_machine_s_sets_and_a_standard_user_s_have_a_place_on_linux_and_on_macos() {
        let home = |home: &'static str| {
            move |name: &str| match name {
                "HOME" => Ok(home.to_owned()),
                _ => Err(VarError::NotPresent),
            }
        };
        let linux = |uid| Paths::linux(home("/home/alice"), uid).expect("Linux's paths");
        let macos = |uid| Paths::macos(home("/Users/alice"), uid).expect("macOS's paths");
        let cases = [
            (
                OsKind::Linux,
                linux(0),
                linux(1000),
                "/var/lib/lusid/sets",
                "/home/alice/.local/state/lusid/sets",
            ),
            (
                OsKind::Macos,
                macos(0),
                macos(501),
                "/Library/Application Support/lusid/sets",
                "/Users/alice/Library/Application Support/lusid/state/sets",
            ),
        ];
        for (os, roots, users, machines, a_users) in cases {
            let read = machines_sets_dir(os, |_| Err(VarError::NotPresent));
            assert_eq!(read.unwrap(), Path::new(machines), "{os}");
            // The machine's sets lie in root's state directory there, so
            // one directory of the machine's holds its sets and root's
            // records.
            assert_eq!(Path::new(machines), roots.state_dir().join("sets"), "{os}");
            let of_a_user = Sets::of_a_user(users.state_dir(), the_machine_s());
            assert_eq!(of_a_user.dir, Path::new(a_users), "{os}");
            assert_eq!(of_a_user.owner, Owner::ThisUser, "{os}");
        }

        assert_eq!(the_machine_s().dir, this_system_s());
    }

    /// Where a run's set lies rests on the side it was told and on
    /// nothing read off the machine: the machine's sets for a run told
    /// none, whoever the worker is, and a directory under the worker's
    /// state directory for a user's, which reads the machine's beside
    /// it. A user's run by root, or into a root, is refused by name.
    #[test]
    fn a_run_told_no_side_keeps_the_machine_s_sets_and_a_user_s_keeps_sets_under_its_state_directory_and_is_refused_as_root_and_offline()
     {
        let state = Path::new("/home/ada/.local/state/lusid");
        let of = |side, handed: Option<&str>, is_root, offline| {
            Sets::of_a_run(side, handed.map(PathBuf::from), state, is_root, offline)
        };
        for is_root in [true, false] {
            assert_eq!(of(None, None, is_root, false).unwrap(), the_machine_s());
            let handed = of(None, Some("/tmp/sets"), is_root, true).unwrap();
            assert_eq!(handed, Sets::handed("/tmp/sets".into()));
        }

        let user_s = of(Some(Side::User), None, false, false).unwrap();
        assert_eq!(user_s.dir, state.join("sets"));
        assert_eq!(user_s.owner, Owner::ThisUser);
        assert_eq!(user_s.machines, Some(Box::new(the_machine_s())));
        assert!(!user_s.need_root(), "a user writes their own sets");
        // A test's door stands in for the machine's sets, and never for
        // the user's own.
        let beside_handed = of(Some(Side::User), Some("/tmp/sets"), false, false).unwrap();
        assert_eq!(beside_handed.dir, state.join("sets"));
        let machines = Some(Box::new(Sets::handed("/tmp/sets".into())));
        assert_eq!(beside_handed.machines, machines);

        let as_root = of(Some(Side::User), None, true, false).unwrap_err();
        assert!(matches!(as_root, SetError::UsersRunAsRoot), "{as_root}");
        let offline = of(Some(Side::User), None, false, true).unwrap_err();
        assert!(matches!(offline, SetError::SideOffline { .. }), "{offline}");
        // The machine's side keeps the machine's sets, as a run told no
        // side does, by root and by any other user, and is refused a
        // machine that is not booted too.
        for is_root in [true, false] {
            let machine_s = of(Some(Side::Machine), None, is_root, false).unwrap();
            assert_eq!(machine_s, the_machine_s());
            let offline = of(Some(Side::Machine), None, is_root, true).unwrap_err();
            assert!(offline.to_string().contains("--side machine"), "{offline}");
        }
    }

    /// A user's run reads every set of the machine's beside the other
    /// sets of its own directory, the machine's set of its own name
    /// among them, each said as the machine's. A set of the machine's
    /// that does not read refuses it, as another set of its own does.
    #[test]
    fn a_user_s_sets_give_the_machine_s_sets_among_the_others_each_said_as_the_machine_s_and_are_refused_one_that_does_not_read()
     {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let machines = Sets::handed(scratch.path().join("machine"));
        let user_s = Sets::of_a_user(&scratch.path().join("state"), machines.clone());
        let entry = |key: &str| Entry {
            key: key.parse().expect("a key"),
            paths: vec!["item".parse().expect("a path")],
            requires: Vec::new(),
            sudo: false,
            first: First::Thing(Did::Made),
            wrote: None,
            key_file: None,
            added: Vec::new(),
        };
        let keep = |sets: &Sets, set: &str, key: &str| {
            let mut kept = sets.keep(&name(set), "plan.lusid").expect("keep the set");
            kept.record(vec![entry(key)], SecretsWrote::default())
                .expect("record the entry");
        };
        keep(&machines, "web", "file:/etc/motd");
        keep(&machines, "infra", "file:/etc/hosts");
        keep(&user_s, "web", "file:/home/ada/.profile");
        keep(&user_s, "dotfiles", "file:/etc/motd");

        let others = user_s.others(&name("web")).expect("read the other sets");
        let holding = |key: &str| others.holding(&key.parse().expect("a key")).to_vec();
        assert_eq!(
            holding("file:/etc/motd"),
            ["dotfiles", "web (the machine's)"]
        );
        assert_eq!(holding("file:/etc/hosts"), ["infra (the machine's)"]);
        assert_eq!(holding("file:/home/ada/.profile"), [] as [&str; 0]);
        // The machine's own run reads no set of a user's.
        let machine_s = machines.others(&name("web")).expect("read the other sets");
        assert_eq!(
            machine_s.holding(&"file:/etc/motd".parse().expect("a key")),
            [] as [&str; 0]
        );

        std::fs::write(scratch.path().join("machine/infra.json"), "no set").expect("write");
        let refused = user_s
            .others(&name("web"))
            .expect_err("a set does not read");
        assert!(
            matches!(&refused, SetError::Other { source } if matches!(**source, SetError::NotASet { .. })),
            "{refused}"
        );
    }

    /// The names of what `dir` holds, in order, but the file a writer
    /// on Windows holds its lock on, which the first writer there makes
    /// and every writer leaves.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read the directory")
            .map(|entry| {
                entry
                    .expect("read an entry")
                    .file_name()
                    .into_string()
                    .expect("UTF-8")
            })
            .collect();
        #[cfg(windows)]
        names.retain(|name| name != WRITERS_LOCK);
        names.sort();
        names
    }

    #[test]
    fn a_set_that_is_kept_reads_back_as_it_was_written_and_one_that_was_never_kept_reads_as_none() {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let sets = Sets::handed(scratch.path().join("sets"));
        assert_eq!(
            sets.read(&name("web")).expect("no directory is no set"),
            None
        );

        let kept = sets
            .keep(&name("web"), "plans/web.lusid")
            .expect("keep the set");

        let wrote = Set {
            version: SET_VERSION,
            name: "web".to_owned(),
            plan: "plans/web.lusid".to_owned(),
            entries: Vec::new(),
        };
        assert_eq!(kept.set(), &wrote);
        // A reader beside the writer finds the set whole.
        assert_eq!(sets.read(&name("web")).expect("read the set"), Some(wrote));
        assert_eq!(sets.read(&name("other")).expect("no file is no set"), None);
    }

    fn entry(key: &str, path: &str, first: First) -> Entry {
        Entry {
            key: key.parse().expect("a key"),
            paths: vec![path.parse().expect("a path")],
            requires: Vec::new(),
            sudo: false,
            first,
            wrote: None,
            key_file: None,
            added: Vec::new(),
        }
    }

    /// An entry the set holds keeps its first reading and its place, and
    /// takes where the plan declares it from the apply that applied it
    /// last. A new entry stands after those the set holds. The next
    /// writer of the set finds them all.
    #[test]
    fn a_recorded_entry_keeps_its_first_reading_and_its_place_and_the_next_writer_keeps_every_entry()
     {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let sets = Sets::handed(scratch.path().join("sets"));
        let (made, found) = (First::Thing(Did::Made), First::Thing(Did::Found));
        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        let first = vec![
            entry("file:/a", "a", made),
            entry("file:/b", "b", found),
            entry("file:/c", "c", made),
        ];
        kept.record(first.clone(), SecretsWrote::default())
            .expect("record the entries");
        drop(kept);

        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        assert_eq!(kept.set().entries, first);
        kept.record(
            vec![
                entry("file:/d", "d", made),
                entry("file:/a", "moved/a", found),
            ],
            SecretsWrote::default(),
        )
        .expect("record the entries");

        let read = sets.read(&name("web")).expect("read the set");
        assert_eq!(
            read.expect("the set is there").entries,
            [
                entry("file:/a", "moved/a", made),
                entry("file:/b", "b", found),
                entry("file:/c", "c", made),
                entry("file:/d", "d", made),
            ]
        );
    }

    /// A set of the version that held no entries says nothing else another
    /// way, so it reads as a set with none. One of a later version is
    /// refused, whatever it holds.
    #[test]
    fn a_set_of_the_version_before_entries_reads_as_one_with_none_and_a_later_version_is_refused() {
        let path = Path::new("/scratch/sets/web.json");
        let read = |text: &str| read_set(text, &name("web"), path);

        let before = read(r#"{"version":1,"name":"web","plan":"web.lusid"}"#).expect("a set");
        assert_eq!(before.entries, []);

        let later = read(r#"{"version":8,"name":"web","plan":"web.lusid","entries":[]}"#);
        let refused = later.expect_err("refused");
        assert!(
            matches!(refused, SetError::OtherVersion { found: 8, .. }),
            "{refused:?}"
        );
        assert!(read(r#"{"version":0,"name":"web","plan":"web.lusid"}"#).is_err());
    }

    /// An entry of a set of version 2 held nothing of what lusid wrote,
    /// and reads as one that holds none, so its file is never deleted. An
    /// entry of this version holds a file's bytes by their digest, or
    /// that it is a link, and one that holds none is written with no
    /// such key.
    #[test]
    fn an_entry_of_a_set_of_the_version_before_reads_as_one_that_holds_nothing_of_what_lusid_wrote()
    {
        let path = Path::new("/scratch/sets/web.json");
        let read = |text: &str| read_set(text, &name("web"), path).expect("a set");
        let made = r#"{"key":"file:/etc/motd","paths":["motd"],"requires":[],"sudo":false,"first":{"thing":"made"}"#;

        let before = read(&format!(
            r#"{{"version":2,"name":"web","plan":"web.lusid","entries":[{made}}}]}}"#
        ));
        assert_eq!(
            before.entries,
            [entry("file:/etc/motd", "motd", First::Thing(Did::Made))]
        );
        assert_eq!(before.entries[0].wrote, None);
        assert_eq!(
            serde_json::to_string(&before.entries[0]).expect("write the entry"),
            format!("{made}}}")
        );

        let wrote = r#""wrote":{"bytes":{"sha256":"00","len":6}}"#;
        let now = read(&format!(
            r#"{{"version":4,"name":"web","plan":"web.lusid","entries":[{made},{wrote}}},{{"key":"file:/etc/link","paths":["link"],"requires":[],"sudo":false,"first":{{"thing":"made"}},"wrote":"link"}},{{"key":"file:/etc/token","paths":["token"],"requires":[],"sudo":false,"first":{{"thing":"made"}},"wrote":"secret"}}]}}"#
        ));
        let sha256 = "00".to_owned();
        assert_eq!(now.entries[0].wrote, Some(Wrote::Bytes { sha256, len: 6 }));
        assert_eq!(now.entries[1].wrote, Some(Wrote::Link));
        assert_eq!(now.entries[2].wrote, Some(Wrote::Secret));
    }

    /// An entry of a package holds the packages its install added, and
    /// an entry recorded again keeps each it held and takes each more:
    /// an apply that finds the package installed adds none, and takes
    /// none away. An entry of a set written before version 5 held none,
    /// and reads as one that holds none: its undo is of the package
    /// alone, and never of no package.
    #[test]
    fn an_entry_of_a_package_keeps_the_packages_its_installs_added_and_one_of_a_set_of_the_version_before_reads_as_holding_none()
     {
        const { assert!(SET_VERSION >= 5) };
        let path = Path::new("/scratch/sets/web.json");
        let read = |text: &str| read_set(text, &name("web"), path).expect("a set");
        let made = r#"{"key":"apt:app","paths":["tools"],"requires":[],"sudo":false,"first":{"thing":"made"}"#;

        let before = read(&format!(
            r#"{{"version":4,"name":"web","plan":"web.lusid","entries":[{made}}}]}}"#
        ));
        assert!(before.entries[0].added.is_empty());
        assert_eq!(
            serde_json::to_string(&before.entries[0]).expect("write the entry"),
            format!("{made}}}")
        );

        let mut now = read(&format!(
            r#"{{"version":5,"name":"web","plan":"web.lusid","entries":[{made},"added":["lib-a","app"]}}]}}"#
        ));
        assert_eq!(now.entries[0].added, ["lib-a", "app"]);

        let again = |added: &[&str]| Entry {
            added: added.iter().map(|package| (*package).to_owned()).collect(),
            ..entry("apt:app", "tools", First::Thing(Did::Found))
        };
        now.record(vec![again(&[])]);
        assert_eq!(now.entries[0].added, ["lib-a", "app"]);
        now.record(vec![again(&["app", "lib-b"])]);
        assert_eq!(now.entries[0].added, ["lib-a", "app", "lib-b"]);
        assert_eq!(now.entries[0].first, First::Thing(Did::Made));
    }

    /// An apt repository a set before version 6 says lusid made was read
    /// as made on its sources file alone, which says nothing of its key
    /// file, so it reads as changed: dropping its item forgets it and
    /// deletes neither file. One of this version is read as it says.
    #[test]
    fn an_apt_repo_a_set_before_version_6_says_lusid_made_reads_as_changed() {
        let path = Path::new("/scratch/sets/web.json");
        let read = |text: &str| read_set(text, &name("web"), path).expect("a set");
        let entries = r#"[{"key":"apt-repo:docker","paths":["docker"],"requires":[],"sudo":false,"first":{"thing":"made"}},{"key":"apt:curl","paths":["curl"],"requires":[],"sudo":false,"first":{"thing":"made"}}]"#;

        let before = read(&format!(
            r#"{{"version":5,"name":"web","plan":"web.lusid","entries":{entries}}}"#
        ));
        assert_eq!(before.entries[0].first, First::Thing(Did::Changed));
        assert_eq!(before.entries[1].first, First::Thing(Did::Made));

        let now = read(&format!(
            r#"{{"version":6,"name":"web","plan":"web.lusid","entries":{entries}}}"#
        ));
        assert_eq!(now.entries[0].first, First::Thing(Did::Made));
    }

    /// An entry of an apt repository of a set of version 6 held nothing
    /// of the key file lusid wrote, and reads as one that holds none
    /// with its reading of made kept, so its undo holds the key file
    /// against nothing and leaves both files. An entry of this version
    /// holds the key file's digest, an apply that downloads no key keeps
    /// it, and one that downloads a key writes over it.
    #[test]
    fn an_apt_repo_s_entry_of_a_set_of_the_version_before_reads_as_one_that_holds_nothing_of_its_key_file()
     {
        use lusid_resource::{Made, Resource, Undo, apt_repo::AptRepoResource};

        const { assert!(SET_VERSION >= 7) };
        let path = Path::new("/scratch/sets/web.json");
        let read = |text: &str| read_set(text, &name("web"), path).expect("a set");
        let made = r#"{"key":"apt-repo:docker","paths":["docker"],"requires":[],"sudo":false,"first":{"thing":"made"},"wrote":{"bytes":{"sha256":"5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03","len":6}}"#;

        let before = read(&format!(
            r#"{{"version":6,"name":"web","plan":"web.lusid","entries":[{made}}}]}}"#
        ));
        assert_eq!(before.entries[0].first, First::Thing(Did::Made));
        assert_eq!(before.entries[0].key_file, None);
        let held = &before.entries[0];
        let undo = Resource::undo(&Made {
            key: &held.key,
            sudo: held.sudo,
            first: held.first,
            wrote: held.wrote.as_ref(),
            key_file: held.key_file.as_ref(),
            added: &held.added,
        });
        let Undo::Remove(Resource::AptRepo(AptRepoResource::Unmade {
            wrote, key_wrote, ..
        })) = undo
        else {
            panic!("an apt repository lusid made has an undo");
        };
        assert!(wrote.is_some());
        assert_eq!(key_wrote, None);

        let key = r#""key_file":{"bytes":{"sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","len":0}}"#;
        let mut now = read(&format!(
            r#"{{"version":7,"name":"web","plan":"web.lusid","entries":[{made},{key}}}]}}"#
        ));
        assert_eq!(now.entries[0].key_file, Some(Wrote::bytes(b"")));
        assert_eq!(
            serde_json::to_string(&now.entries[0]).expect("write the entry"),
            format!("{made},{key}}}")
        );

        let again = |key_file: Option<Wrote>| Entry {
            key_file,
            ..entry("apt-repo:docker", "docker", First::Thing(Did::Found))
        };
        now.record(vec![again(None)]);
        assert_eq!(now.entries[0].key_file, Some(Wrote::bytes(b"")));
        now.record(vec![again(Some(Wrote::bytes(b"a key\n")))]);
        assert_eq!(now.entries[0].key_file, Some(Wrote::bytes(b"a key\n")));
    }

    /// The mode and the text of the file beside the set `web` in `sets`
    /// that holds what lusid wrote of each secret's file, and `None`
    /// where no such file is there.
    // Rests on the file beside a set that holds what lusid wrote of its
    // secrets' files, which no worker built for Windows writes yet.
    #[cfg(unix)]
    fn secrets_file(sets: &Path) -> Option<(u32, String)> {
        let path = sets.join("web.secrets");
        let mode = std::fs::metadata(&path).ok()?.mode() & 0o7777;
        Some((mode, std::fs::read_to_string(&path).expect("read the file")))
    }

    /// The entry of a file of a secret's content, as a set holds it.
    // Rests on the file beside a set that holds what lusid wrote of its
    // secrets' files, which no worker built for Windows writes yet.
    #[cfg(unix)]
    fn secret(key: &str) -> Entry {
        Entry {
            wrote: Some(Wrote::Secret),
            key_file: None,
            ..entry(key, "token", First::Thing(Did::Made))
        }
    }

    /// What a keeper is handed of the secret's file `key`: the digest of
    /// `bytes`.
    // Rests on the file beside a set that holds what lusid wrote of its
    // secrets' files, which no worker built for Windows writes yet.
    #[cfg(unix)]
    fn wrote_of(key: &str, bytes: &[u8]) -> SecretsWrote {
        let mut wrote = SecretsWrote::default();
        wrote.hold(key.parse().expect("a key"), Wrote::bytes(bytes));
        wrote
    }

    /// The keeper's own step. What lusid wrote of a secret's file goes
    /// into a file beside the set that its owner alone reads, whatever
    /// the umask, and never into the set, which everyone reads. An entry
    /// recorded again takes the digest of that apply, one recorded as no
    /// secret, or with no digest handed, keeps none, and one forgotten
    /// has none left. A set that names no secret's file has nothing
    /// beside it.
    // Rests on the file beside a set that holds what lusid wrote of its
    // secrets' files, which no worker built for Windows writes yet.
    #[cfg(unix)]
    #[test]
    fn what_lusid_wrote_of_a_secret_s_file_is_kept_beside_the_set_for_its_owner_alone_and_goes_with_its_entry()
     {
        const TOKEN_DIGEST: &str =
            "3bac1ad3b0b7554c3d2b03081ad58102f03690ee604772eaf63665d073d74949";
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let dir = scratch.path().join("sets");
        let sets = Sets::handed(dir.clone());
        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        let plain = entry("file:/plain", "plain", First::Thing(Did::Made));
        assert_eq!(secrets_file(&dir), None);

        kept.record(
            vec![plain.clone(), secret("file:/token")],
            wrote_of("file:/token", b"pin4827"),
        )
        .expect("record the entries");

        let (mode, text) = secrets_file(&dir).expect("the file is there");
        assert_eq!(mode, 0o600);
        assert_eq!(
            text,
            format!(
                r#"{{"version":7,"name":"web","wrote":{{"file:/token":{{"bytes":{{"sha256":"{TOKEN_DIGEST}","len":7}}}}}}}}{}"#,
                "\n"
            )
        );
        let set = std::fs::read_to_string(dir.join("web.json")).expect("read the set");
        assert!(set.contains(r#""wrote":"secret""#), "{set}");
        assert!(!set.contains(TOKEN_DIGEST), "{set}");
        let read = |sets: &Sets| sets.secrets_wrote(&name("web")).expect("read the file");
        assert_eq!(read(&sets), wrote_of("file:/token", b"pin4827"));
        assert_eq!(format!("{:?}", read(&sets)), "SecretsWrote(1 held)");
        assert_eq!(names_in(&dir), ["web.json", "web.secrets"]);

        // The next writer holds it, and an entry recorded again takes
        // what its apply wrote.
        drop(kept);
        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        kept.record(vec![secret("file:/token")], wrote_of("file:/token", b"new"))
            .expect("record the entry");
        assert_eq!(read(&sets), wrote_of("file:/token", b"new"));

        // A digest handed for an entry that says no secret is not kept,
        // and neither is the one held of an entry that says one no more.
        kept.record(
            vec![entry("file:/token", "token", First::Thing(Did::Made))],
            wrote_of("file:/token", b"new"),
        )
        .expect("record the entry");
        assert_eq!(read(&sets), SecretsWrote::default());
        assert_eq!(secrets_file(&dir), None, "nothing is left beside the set");

        // An entry that says a secret with no digest handed keeps none.
        kept.record(vec![secret("file:/token")], wrote_of("file:/token", b"new"))
            .expect("record the entry");
        kept.record(vec![secret("file:/token")], SecretsWrote::default())
            .expect("record the entry");
        assert_eq!(read(&sets), SecretsWrote::default());

        kept.record(
            vec![secret("file:/token"), secret("file:/other")],
            SecretsWrote(
                [("file:/token", b"one"), ("file:/other", b"two")]
                    .map(|(key, bytes)| (key.parse().expect("a key"), Wrote::bytes(bytes)))
                    .into(),
            ),
        )
        .expect("record the entries");
        kept.forget(&[secret("file:/token")]).expect("forget");
        assert_eq!(read(&sets), wrote_of("file:/other", b"two"));
        assert_eq!(kept.set().entries, [plain, secret("file:/other")]);
    }

    /// The file beside a set is held to what a set is held to, and to
    /// one thing more: nobody but its owner reads it. Each refusal names
    /// the file, and none reads as a file that holds nothing, which
    /// would leave a secret's file with nothing said.
    // Rests on the file beside a set that holds what lusid wrote of its
    // secrets' files, which no worker built for Windows writes yet.
    #[cfg(unix)]
    #[test]
    fn the_file_beside_a_set_is_refused_where_another_user_reads_it_or_it_is_no_file_of_this_set_s()
    {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let dir = scratch.path().join("sets");
        let sets = Sets::handed(dir.clone());
        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        kept.record(
            vec![secret("file:/token")],
            wrote_of("file:/token", b"pin4827"),
        )
        .expect("record the entry");
        drop(kept);
        let path = dir.join("web.secrets");
        let text = std::fs::read_to_string(&path).expect("read the file");
        let refused = |sets: &Sets| {
            let read = sets.secrets_wrote(&name("web")).expect_err("refused");
            let kept = sets.keep(&name("web"), "web.lusid").expect_err("refused");
            assert_eq!(read.to_string(), kept.to_string());
            assert!(read.to_string().contains("web.secrets"), "{read}");
            read
        };

        for mode in [0o640, 0o604, 0o620] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                .expect("set the mode");
            let error = refused(&sets);
            assert!(
                matches!(error, SetError::SecretsNotKept { mode: found, .. } if found == mode),
                "{error}"
            );
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("set the mode");

        for (holds, why) in [
            (
                text.replace(r#""version":7"#, r#""version":8"#),
                "version 8",
            ),
            (
                text.replace(r#""name":"web""#, r#""name":"nas""#),
                "\"nas\"",
            ),
            ("not JSON".to_owned(), "does not read"),
            // What the file holds is in no refusal.
            (
                text.replace(r#""bytes""#, r#""3bac1ad3b0b7554c""#),
                "at line 1 column",
            ),
        ] {
            std::fs::write(&path, holds).expect("write the file");
            let error = refused(&sets);
            assert!(matches!(error, SetError::Secrets { .. }), "{error}");
            assert!(error.to_string().contains(why), "{error}");
        }

        std::fs::remove_file(&path).expect("remove the file");
        std::os::unix::fs::symlink(dir.join("web.json"), &path).expect("link");
        let error = refused(&sets);
        assert!(error.to_string().contains("no real file"), "{error}");
    }

    /// What the start that keeps a set as root answers a line with: how
    /// many entries it recorded or forgot, and for a line that asks for
    /// nothing, why not, with the set left as it was.
    #[test]
    fn a_line_of_entries_is_recorded_or_forgotten_and_answered_with_their_count_and_a_line_that_asks_nothing_is_answered_with_why()
     {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let sets = Sets::handed(scratch.path().join("sets"));
        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        let (a, b) = (
            entry("file:/a", "a", First::Thing(Did::Made)),
            entry("file:/b", "b", First::Thing(Did::Found)),
        );
        let line = |asked: Asked| serde_json::to_string(&asked).expect("write what is asked");
        let record = line(Asked::Record {
            entries: vec![a.clone(), b.clone()],
            secrets: SecretsWrote::default(),
        });
        assert!(
            record.starts_with(r#"{"record":{"entries":[{"key":"file:/a","#),
            "{record}"
        );
        assert!(record.ends_with(r#"],"secrets":{}}}"#), "{record}");

        assert_eq!(answer_line(&mut kept, &record), Answer::Recorded(2));
        let answer = answer_line(&mut kept, "not a line");
        assert!(matches!(&answer, Answer::NotDone(why) if why.contains("asks for nothing")));
        // A list with no word over it asks for nothing.
        let bare = serde_json::to_string(&[&a]).expect("write the entries");
        assert!(matches!(answer_line(&mut kept, &bare), Answer::NotDone(_)));
        let read = || sets.read(&name("web")).expect("read the set");
        assert_eq!(
            read().expect("the set is there").entries,
            [a.clone(), b.clone()]
        );

        let forget = line(Asked::Forget(vec![b.clone()]));
        assert!(
            forget.starts_with(r#"{"forget":[{"key":"file:/b","#),
            "{forget}"
        );
        assert_eq!(answer_line(&mut kept, &forget), Answer::Forgotten(1));
        assert_eq!(read().expect("the set is there").entries, [a]);
        // It is gone, so the set does not hold it as named.
        let again = answer_line(&mut kept, &forget);
        assert!(
            matches!(&again, Answer::NotDone(why) if why.contains("does not hold file:/b as this run read it")),
            "{again:?}"
        );

        let written = |answer: Answer| serde_json::to_string(&answer).expect("write the answer");
        assert_eq!(written(Answer::Recorded(1)), r#"{"recorded":1}"#);
        assert_eq!(written(Answer::Forgotten(2)), r#"{"forgotten":2}"#);
        assert_eq!(
            written(Answer::NotDone("why".into())),
            r#"{"not_done":"why"}"#
        );
    }

    /// A writer forgets the entries it is named, each whole, and leaves
    /// the rest in their places, on disk. Where the set holds one of them
    /// otherwise than named, or no more, another run wrote the set since
    /// the read: nothing is forgotten, and the refusal names the key.
    #[test]
    fn a_writer_forgets_the_entries_it_is_named_and_none_where_the_set_holds_one_otherwise() {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let sets = Sets::handed(scratch.path().join("sets"));
        let (made, found) = (First::Thing(Did::Made), First::Thing(Did::Found));
        let held = vec![
            entry("file:/a", "a", found),
            entry("file:/b", "b", made),
            entry("file:/c", "c", found),
        ];
        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        kept.record(held.clone(), SecretsWrote::default())
            .expect("record the entries");
        let read = || {
            let read = sets.read(&name("web")).expect("read the set");
            read.expect("the set is there").entries
        };

        // `/a` as the run read it, and `/c` as it was before another run
        // recorded it at another path.
        let stale = vec![held[0].clone(), entry("file:/c", "old/c", found)];
        let refused = kept.forget(&stale).expect_err("refused");
        assert!(
            matches!(&refused, SetError::NotAsRead { key, .. } if key.to_string() == "file:/c"),
            "{refused:?}"
        );
        assert_eq!(read(), held, "nothing was forgotten");
        let gone = vec![entry("file:/d", "d", found)];
        let refused = kept.forget(&gone).expect_err("refused");
        assert!(matches!(refused, SetError::NotAsRead { .. }), "{refused:?}");

        kept.forget(&[held[2].clone(), held[0].clone()])
            .expect("forget the entries");
        assert_eq!(read(), [held[1].clone()]);
        assert_eq!(kept.set().entries, [held[1].clone()]);
        kept.forget(&[]).expect("forget nothing");
        assert_eq!(read(), [held[1].clone()]);
    }

    /// The second read of the sets, which a removal deletes on, is made
    /// by the run that holds their lock: it gives what the other sets
    /// hold by then, and refuses where the run's own set no longer
    /// holds an entry as the run first read it. A set written between
    /// the first read and the lock is in it.
    #[test]
    fn the_sets_read_again_by_their_writer_hold_the_run_s_own_to_what_it_first_read_and_give_what_the_others_hold_by_then()
     {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let sets = Sets::handed(scratch.path().join("sets"));
        let made = First::Thing(Did::Made);
        let held = vec![entry("file:/a", "a", made), entry("file:/b", "b", made)];
        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        kept.record(held.clone(), SecretsWrote::default())
            .expect("record the entries");
        drop(kept);
        // The run's first read, with no lock: no other set is there.
        let first = sets.others(&name("web")).expect("read the other sets");
        assert!(first.holding(&held[0].key).is_empty());

        // Another description's apply comes to hold `/a`, and ends.
        let mut other = sets.keep(&name("nas"), "nas.lusid").expect("keep the set");
        other
            .record(vec![held[0].clone()], SecretsWrote::default())
            .expect("record");
        drop(other);

        // The run takes the lock, and reads again.
        let kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        let now = sets.read_again(&name("web"), &held).expect("read again");
        assert_eq!(now.holding(&held[0].key), ["nas"]);
        assert!(now.holding(&held[1].key).is_empty());
        // While it holds the lock no other run writes a set.
        let refused = sets.keep(&name("nas"), "nas.lusid").expect_err("refused");
        assert!(matches!(refused, SetError::Written { .. }), "{refused:?}");

        let stale = vec![entry("file:/b", "old/b", made)];
        let refused = sets.read_again(&name("web"), &stale).expect_err("refused");
        assert!(
            matches!(&refused, SetError::NotAsRead { key, .. } if key.to_string() == "file:/b"),
            "{refused:?}"
        );
        let refused = sets.read_again(&name("gone"), &held).expect_err("refused");
        assert!(matches!(refused, SetError::NotAsRead { .. }), "{refused:?}");
        drop(kept);
    }

    #[test]
    fn a_machine_s_sets_take_one_writer_at_a_time_and_a_writer_leaves_nothing_beside_its_set() {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let dir = scratch.path().join("sets");
        let sets = Sets::handed(dir.clone());
        let first = sets
            .keep(&name("web"), "first.lusid")
            .expect("keep the set");

        // Of the same set, and of another set of the directory.
        for second in ["web", "db"] {
            let refused = sets
                .keep(&name(second), "second.lusid")
                .expect_err("refused");
            assert!(matches!(refused, SetError::Written { .. }), "{refused:?}");
        }
        // The refused writers made and took nothing, and a reader reads
        // beside the one that writes.
        assert_eq!(names_in(&dir), ["web.json"]);
        // On Windows the lock is on a file of the directory, which the
        // writer made and leaves, and which no read lists as a set.
        #[cfg(windows)]
        assert!(dir.join(WRITERS_LOCK).is_file());
        sets.others(&name("db")).expect("read the other sets");
        let read = sets.read(&name("web")).expect("read the set");
        assert_eq!(read.expect("the set is there").plan, "first.lusid");

        drop(first);
        #[cfg(windows)]
        assert!(dir.join(WRITERS_LOCK).is_file(), "the file is left");
        drop(
            sets.keep(&name("web"), "second.lusid")
                .expect("keep the set again"),
        );
        assert_eq!(names_in(&dir), ["web.json"]);
        let read = sets.read(&name("web")).expect("read the set");
        assert_eq!(read.expect("the set is there").plan, "second.lusid");
    }

    /// A writer that was killed mid-write leaves the file it was writing
    /// the set into, and no lock: the file is never read as the set, and
    /// the next writer writes over it.
    #[test]
    fn what_a_killed_writer_left_beside_a_set_stands_in_no_later_writer_s_way() {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let dir = scratch.path().join("sets");
        let sets = Sets::handed(dir.clone());
        drop(
            sets.keep(&name("web"), "first.lusid")
                .expect("keep the set"),
        );
        std::fs::write(dir.join("web.json.new"), "{\"version\":1,\"na").expect("leave a part");

        let read = sets.read(&name("web")).expect("read the set");
        assert_eq!(read.expect("the set is there").plan, "first.lusid");
        drop(
            sets.keep(&name("web"), "second.lusid")
                .expect("keep the set"),
        );

        assert_eq!(names_in(&dir), ["web.json"]);
        let read = sets.read(&name("web")).expect("read the set");
        assert_eq!(read.expect("the set is there").plan, "second.lusid");
    }

    /// A link under a set's name leads where whoever made it chose, and
    /// a directory there is no set: each is refused, and never followed
    /// or read as no set.
    // Rests on a symbolic link, which Unix lets any user make.
    #[cfg(unix)]
    #[test]
    fn a_link_or_a_directory_under_a_set_s_name_is_refused_as_no_real_file() {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let dir = scratch.path().join("sets");
        let sets = Sets::handed(dir.clone());
        drop(sets.keep(&name("web"), "web.lusid").expect("keep the set"));
        std::os::unix::fs::symlink(dir.join("web.json"), dir.join("linked.json"))
            .expect("make the link");
        std::fs::create_dir(dir.join("held.json")).expect("make the directory");

        for refused in ["linked", "held"] {
            let read = sets.read(&name(refused)).expect_err("refused");
            assert!(
                matches!(read, SetError::NotReal { .. }),
                "{refused}: {read:?}"
            );
            let kept = sets.keep(&name(refused), "web.lusid").expect_err("refused");
            assert!(
                matches!(kept, SetError::NotReal { .. }),
                "{refused}: {kept:?}"
            );
        }
        assert_eq!(names_in(&dir), ["held.json", "linked.json", "web.json"]);
    }

    /// A sets' directory in a scratch directory that holds the sets
    /// `web`, with `/web` and `/both`, and `nas`, with `/nas` and `/both`.
    fn two_sets() -> (tempfile::TempDir, Sets) {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let sets = Sets::handed(scratch.path().join("sets"));
        let made = First::Thing(Did::Made);
        for set in ["web", "nas"] {
            let mut kept = sets.keep(&name(set), "plan.lusid").expect("keep the set");
            let own = entry(&format!("file:/{set}"), "own", made);
            kept.record(
                vec![own, entry("file:/both", "both", made)],
                SecretsWrote::default(),
            )
            .expect("record the entries");
        }
        (scratch, sets)
    }

    /// A run reads the keys every other set of its directory holds, with
    /// each set's name, and its own set is none of them. A file a write
    /// has not landed from is no set, and neither is one that ends as no
    /// set does. With no directory there is no other set, and nothing is
    /// made.
    #[test]
    fn the_other_sets_of_a_directory_give_their_keys_with_each_set_s_name_and_a_new_file_is_no_set()
    {
        let (scratch, sets) = two_sets();
        let dir = scratch.path().join("sets");
        std::fs::write(dir.join("nas.json.new"), "half a set").expect("write the file");
        std::fs::write(dir.join("README"), "no set").expect("write the file");
        let key = |key: &str| -> AtomKey { key.parse().expect("a key") };

        let others = sets.others(&name("web")).expect("read the other sets");
        assert_eq!(others.holding(&key("file:/both")), ["nas"]);
        assert_eq!(others.holding(&key("file:/nas")), ["nas"]);
        assert_eq!(others.holding(&key("file:/web")), [] as [&str; 0]);

        // A third description's run reads both, named in one order.
        let others = sets.others(&name("infra")).expect("read the other sets");
        assert_eq!(others.holding(&key("file:/both")), ["nas", "web"]);
        assert_eq!(others.holding(&key("file:/web")), ["web"]);

        let nowhere = Sets::handed(scratch.path().join("no-sets"));
        let none = nowhere.others(&name("web")).expect("no directory");
        assert_eq!(none, Others::default());
        assert!(!scratch.path().join("no-sets").exists());
    }

    /// Another set that cannot be read might hold any key, so it refuses
    /// the run by its file's name and is never read as a set that holds
    /// nothing: one that does not read, one of a later version, one that
    /// says another name than its file's, a link, a file others can
    /// write, and a file named as a set by no set's name. The run's own
    /// set is not read here, whatever it holds.
    // Rests on a symbolic link and a file's mode, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn another_set_that_cannot_be_read_refuses_by_its_file_s_name_and_is_never_read_as_holding_nothing()
     {
        type Spoil = fn(&Path);
        let spoils: [(&str, Spoil, &str); 6] = [
            (
                "nas.json",
                |dir| std::fs::write(dir.join("nas.json"), "{").expect("write"),
                "does not read as a set",
            ),
            (
                "nas.json",
                |dir| {
                    let later = r#"{"version":9,"name":"nas","plan":"p","entries":[]}"#;
                    std::fs::write(dir.join("nas.json"), later).expect("write")
                },
                "is of version 9",
            ),
            (
                "copy.json",
                |dir| {
                    std::fs::copy(dir.join("nas.json"), dir.join("copy.json")).expect("copy");
                },
                "says it is the set \"nas\"",
            ),
            (
                "linked.json",
                |dir| {
                    std::os::unix::fs::symlink(dir.join("nas.json"), dir.join("linked.json"))
                        .expect("link")
                },
                "is no real file",
            ),
            (
                "nas.json",
                |dir| {
                    let open = std::fs::Permissions::from_mode(0o666);
                    std::fs::set_permissions(dir.join("nas.json"), open).expect("chmod")
                },
                "alone can write",
            ),
            (
                "nas.old.json",
                |dir| {
                    std::fs::copy(dir.join("nas.json"), dir.join("nas.old.json")).expect("copy");
                },
                "\"nas.old\" is no set's name",
            ),
        ];
        for (file, spoil, says) in spoils {
            let (scratch, sets) = two_sets();
            let dir = scratch.path().join("sets");
            spoil(&dir);

            let refused = sets.others(&name("web")).expect_err("refused");

            assert!(matches!(refused, SetError::Other { .. }), "{refused:?}");
            let message = refused.to_string();
            let path = dir.join(file).display().to_string();
            assert!(message.contains(&path), "{file} is named: {message}");
            assert!(message.contains(says), "{says:?}: {message}");
        }

        // The run's own set is read by its own road, and not as another.
        let (scratch, sets) = two_sets();
        std::fs::write(scratch.path().join("sets/web.json"), "{").expect("write");
        sets.others(&name("web")).expect("the others read");
    }

    /// The machine's own sets are root's to write, so a worker that is
    /// not root is refused a write of its own by the directory's name,
    /// before it makes or reads anything: an apply by one keeps its set
    /// as root. A directory a test handed the worker is the worker's own.
    #[test]
    fn a_worker_that_is_not_root_may_not_write_the_machine_s_sets_and_the_refusal_names_the_directory()
     {
        let machine = the_machine_s();
        assert!(machine.may_be_written_by(0).is_ok());
        let refused = machine.may_be_written_by(1000).expect_err("refused");
        assert!(
            matches!(&refused, SetError::NotRoot { dir, uid: 1000 } if *dir == this_system_s()),
            "{refused:?}"
        );
        let named = this_system_s().display().to_string();
        assert!(refused.to_string().contains(&named), "{refused}");

        let handed = Sets::handed(PathBuf::from("/scratch/sets"));
        assert!(handed.may_be_written_by(1000).is_ok());
        // Its own sets a worker may always keep, and who it runs as is
        // not read for them.
        assert!(handed.may_be_kept().is_ok());
        assert!(!handed.need_root());
    }

    /// The start that keeps a set, and the one that says a set's
    /// secrets, is told from `sudo`'s helper by its
    /// first argument, whatever its environment holds: a prompt is the
    /// helper's one argument, and a run's first is another flag.
    #[test]
    fn what_a_worker_starts_as_root_is_known_by_its_first_argument_and_what_keeps_a_set_says_the_set_s_name_once_it_is_kept()
     {
        let args =
            |args: &[&str]| -> Vec<std::ffi::OsString> { args.iter().map(Into::into).collect() };
        assert!(starts_as_root_for_a_worker(&args(&[
            "--keep-set",
            "web",
            "--of-plan",
            "web.lusid"
        ])));
        assert!(starts_as_root_for_a_worker(&args(&["--secrets-of", "web"])));
        assert!(!starts_as_root_for_a_worker(&args(&[
            "[sudo] password for me: "
        ])));
        assert!(!starts_as_root_for_a_worker(&args(&[
            "--root",
            ".",
            "--keep-set",
            "web"
        ])));
        assert!(!starts_as_root_for_a_worker(&args(&[])));

        assert_eq!(kept_line(&name("web")), r#"{"kept":"web"}"#);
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

/// What only a Windows machine shows of a sets' directory: its owner
/// and its access list as the system gives them, a junction, a lock on
/// a file and a rename over a file that is held open.
#[cfg(all(test, windows))]
mod windows_tests {
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    /// Run `program`, a tool of Windows's own, with `args`. Panics unless
    /// it succeeds.
    fn ran(program: &str, args: &[&str]) {
        let output = Command::new(program).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{program} {args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The machine's users' group, as every Windows machine names it: a
    /// well-known SID, of which every account a person signs in to is a
    /// member.
    const USERS: &str = "S-1-5-32-545";

    /// Allow every user of the machine to change `path`, and what is
    /// made in it.
    fn let_every_user_write(path: &Path) {
        let grant = format!("*{USERS}:(OI)(CI)M");
        ran("icacls", &[path.to_str().unwrap(), "/grant", &grant]);
    }

    fn name(name: &str) -> SetName {
        name.parse().expect("a set's name")
    }

    /// A directory a test handed the worker is held to the worker's own
    /// account: one that every user of the machine may only read is
    /// read, and one they may write is refused by name, for a read and
    /// for a write, with nothing read from it. So is a set's file they
    /// may write, in a directory that is held.
    #[test]
    fn a_sets_directory_or_a_set_another_account_can_write_is_refused_by_name_and_one_it_only_reads_is_read()
     {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("sets");
        let sets = Sets::handed(dir.clone());
        drop(sets.keep(&name("web"), "web.lusid").expect("keep the set"));

        // Every user reads it, as every user reads a machine's sets.
        let read = format!("*{USERS}:(OI)(CI)RX");
        ran("icacls", &[dir.to_str().unwrap(), "/grant", &read]);
        let found = sets.read(&name("web")).expect("read the set");
        assert_eq!(found.expect("the set is there").plan, "web.lusid");
        drop(sets.keep(&name("web"), "web.lusid").expect("keep the set"));

        // A set's file they may write, though its directory is held.
        let set = dir.join("web.json");
        let grant = format!("*{USERS}:M");
        ran("icacls", &[set.to_str().unwrap(), "/grant", &grant]);
        for refused in [
            sets.read(&name("web")).map(drop).unwrap_err(),
            sets.keep(&name("web"), "web.lusid").map(drop).unwrap_err(),
            sets.others(&name("db")).map(drop).unwrap_err(),
        ] {
            let said = refused.to_string();
            for named in [set.to_str().unwrap(), USERS, "more than to read it"] {
                assert!(said.contains(named), "{named:?} is not in: {said}");
            }
        }

        // The directory itself.
        let_every_user_write(&dir);
        for refused in [
            sets.read(&name("web")).map(drop).unwrap_err(),
            sets.others(&name("db")).map(drop).unwrap_err(),
            sets.keep(&name("db"), "db.lusid").map(drop).unwrap_err(),
        ] {
            assert!(
                matches!(
                    &refused,
                    SetError::DirNotHeld { dir: held, why: NotKept::Writes { allowed, .. } }
                        if *held == dir && allowed == USERS
                ),
                "{refused:?}"
            );
            let said = refused.to_string();
            for named in [dir.to_str().unwrap(), USERS, "more than to read it"] {
                assert!(said.contains(named), "{named:?} is not in: {said}");
            }
        }
        assert!(!dir.join("db.json").exists(), "nothing was written");
    }

    /// The machine's sets in `dir`, as [`Sets::of_the_machine`] makes
    /// them of the machine's own directory.
    fn the_machine_s_in(dir: &Path) -> Sets {
        Sets {
            dir: dir.to_owned(),
            owner: Owner::Root,
            machines: None,
        }
    }

    /// A directory this account made and holds is no directory of the
    /// machine's: the machine's sets and the directory above them are
    /// the system's and the administrators' alone, so one any user
    /// could have made first is refused by that account's name, and
    /// never read as holding no set. The directory above is held first,
    /// since whoever owns it could take the sets out of it.
    #[test]
    fn a_directory_this_account_made_is_refused_as_the_machine_s_sets_or_as_the_one_above_them_by_the_account_s_name()
     {
        let scratch = TempDir::new().unwrap();
        let above = scratch.path().join("lusid");
        let dir = above.join("sets");
        drop(
            Sets::handed(dir.clone())
                .keep(&name("web"), "web.lusid")
                .expect("keep the set"),
        );
        let machines = the_machine_s_in(&dir);

        let account = crate::alone::this_account().unwrap();
        for refused in [
            machines.read(&name("web")).map(drop).unwrap_err(),
            machines.others(&name("db")).map(drop).unwrap_err(),
            machines
                .keep(&name("web"), "web.lusid")
                .map(drop)
                .unwrap_err(),
        ] {
            let SetError::AboveNotHeld {
                dir: held,
                why: NotHeldAbove::NotKept(why),
            } = &refused
            else {
                panic!("{refused:?}");
            };
            assert_eq!(*held, above, "the directory above is held first");
            let names_this_account = match why {
                NotKept::Owner { owner, .. } => *owner == account,
                // What an administrator's session makes is the
                // administrators' group's, with a list that allows the
                // account itself: read on Windows 11 on 2026-12-23.
                NotKept::Writes { allowed, .. } => *allowed == account,
                _ => false,
            };
            assert!(names_this_account, "{refused:?}");
            let said = refused.to_string();
            for named in [
                "the directory above the machine's sets",
                above.to_str().unwrap(),
                "the system's and the administrators' alone to write",
            ] {
                assert!(said.contains(named), "{named:?} is not in: {said}");
            }
        }

        // A junction at the directory above, which any account can
        // make, is opened itself and refused wherever it leads, and so
        // is a file there.
        let linked = scratch.path().join("linked");
        let made = ["/c", "mklink", "/J", linked.to_str().unwrap()];
        ran("cmd", &[&made[..], &[above.to_str().unwrap()]].concat());
        let file = scratch.path().join("file");
        std::fs::write(&file, "").unwrap();
        for at in [&linked, &file] {
            let machines = the_machine_s_in(&at.join("sets"));
            for refused in [
                machines.read(&name("web")).map(drop).unwrap_err(),
                machines.others(&name("db")).map(drop).unwrap_err(),
            ] {
                assert!(
                    matches!(
                        &refused,
                        SetError::AboveNotHeld { dir, why: NotHeldAbove::NotReal } if dir == at
                    ),
                    "{refused:?}"
                );
            }
        }
        // Where nothing stands above, there is no set, and nothing is
        // made.
        let nowhere = the_machine_s_in(&scratch.path().join("no-lusid").join("sets"));
        assert_eq!(nowhere.read(&name("web")).unwrap(), None);
        assert_eq!(nowhere.others(&name("web")).unwrap(), Others::default());
        assert!(!scratch.path().join("no-lusid").exists());
    }

    use crate::alone::{ADMINISTRATORS, SYSTEM};

    /// The signed-in users, as every Windows machine names them: a
    /// well-known SID.
    const SIGNED_IN: &str = "S-1-5-11";

    /// Every right to a file, `FILE_ALL_ACCESS`, as a list holds it.
    const ALL: u32 = 0x1f01ff;

    /// The rights that only read a file or a directory, as a list
    /// holds them: `FILE_GENERIC_READ` with `FILE_GENERIC_EXECUTE`.
    const READS: u32 = 0x1200a9;

    /// What [`security_of`](crate::alone::security_of) reads of `path`
    /// itself.
    fn security_at(path: &Path) -> crate::alone::Security {
        let opened = open_itself(path, None).expect("open what was made");
        crate::alone::security_of(&opened).expect("read its owner and its list")
    }

    /// What the worker makes as the machine's own reads as: the
    /// administrators', with a list of three entries and nothing from
    /// above.
    fn the_machine_s_own() -> crate::alone::Security {
        use crate::alone::Entry::Allows;

        let allows = |account: &str, rights| Allows {
            account: account.to_owned(),
            rights,
        };
        crate::alone::Security {
            owner: ADMINISTRATORS.to_owned(),
            list: Some(vec![
                allows(SYSTEM, ALL),
                allows(ADMINISTRATORS, ALL),
                allows(SIGNED_IN, READS),
            ]),
        }
    }

    /// The machine's sets are made by the worker that first keeps one:
    /// `lusid`, `sets` in it and each set, the administrators' own, with
    /// a list that takes nothing from the directory above. What it made
    /// passes each later read and write, and a user's run reads it as
    /// the machine's. A set's file, the sets' directory or the one
    /// above that another account can write is refused by name, each
    /// with nothing read from it.
    ///
    /// Only an administrator's process may give a thing to the
    /// administrators. So what this test holds rests on the session the
    /// suite runs in: in a standard user's the making is refused by
    /// name with the system's own error, and nothing is made, and in an
    /// administrator's the sets are made and held as above.
    #[test]
    fn the_machine_s_sets_are_made_the_administrators_own_with_a_list_of_their_own_and_what_another_account_can_write_is_refused_by_name()
     {
        let scratch = TempDir::new().unwrap();
        let above = scratch.path().join("lusid");
        let machines = the_machine_s_in(&above.join("sets"));

        let kept = machines.keep(&name("web"), "web.lusid");

        match crate::rights::read().unwrap() {
            crate::rights::Rights::Standard => {
                let refused = kept.map(drop).unwrap_err();
                assert!(
                    matches!(
                        &refused,
                        SetError::MakeDir { dir, source }
                            if *dir == machines.dir && source.raw_os_error() == Some(1307)
                    ),
                    "{refused:?}"
                );
                assert!(!above.exists(), "nothing was made");
            }
            crate::rights::Rights::Administrator => {
                let kept = kept.expect("keep the machine's set");
                made_as_the_machine_s(scratch.path(), &machines, kept);
            }
        }
    }

    /// The part of the test above that an administrator's session
    /// holds: `kept` is the set `web` of `machines`, which lie in
    /// `lusid\sets` under `scratch`, as its first writer holds it.
    fn made_as_the_machine_s(scratch: &Path, machines: &Sets, mut kept: Kept) {
        let above = scratch.join("lusid");
        let dir = above.join("sets");
        let set = dir.join("web.json");
        let mut made = entry("file:/made");
        made.sudo = true;
        kept.record(vec![made.clone()], SecretsWrote::default())
            .expect("record an entry");
        drop(kept);

        // The scratch directory above them lets this account write.
        // None of the three took an entry from it.
        for path in [&above, &dir, &set] {
            assert_eq!(security_at(path), the_machine_s_own(), "{}", path.display());
        }

        // What the worker made passes: a read, the next writer, and a
        // user's run, which reads it as the machine's.
        let read = machines.read(&name("web")).expect("read the set");
        assert_eq!(read.expect("the set is there").entries, [made.clone()]);
        drop(
            machines
                .keep(&name("web"), "web.lusid")
                .expect("keep it again"),
        );
        assert_eq!(
            security_at(&set),
            the_machine_s_own(),
            "after a second write"
        );
        let users = Sets::of_a_user(&scratch.join("state"), machines.clone());
        let others = users.others(&name("web")).expect("read the machine's sets");
        assert_eq!(others.holding(&made.key), ["web (the machine's)"]);

        // A set's file another account can write, in a directory that
        // is held.
        let grant = format!("*{USERS}:M");
        ran("icacls", &[set.to_str().unwrap(), "/grant", &grant]);
        for refused in [
            machines.read(&name("web")).map(drop).unwrap_err(),
            machines
                .keep(&name("web"), "web.lusid")
                .map(drop)
                .unwrap_err(),
            machines.others(&name("db")).map(drop).unwrap_err(),
            users.others(&name("web")).map(drop).unwrap_err(),
        ] {
            let said = refused.to_string();
            for named in [
                set.to_str().unwrap(),
                USERS,
                "more than to read it",
                "only the system and the administrators may write it",
            ] {
                assert!(said.contains(named), "{named:?} is not in: {said}");
            }
        }
        std::fs::remove_file(&set).unwrap();

        // The sets' directory, then the one above it, which is held
        // first.
        let refusals = || {
            [
                machines.read(&name("web")).map(drop).unwrap_err(),
                machines.others(&name("db")).map(drop).unwrap_err(),
                machines
                    .keep(&name("db"), "db.lusid")
                    .map(drop)
                    .unwrap_err(),
            ]
        };
        let_every_user_write(&dir);
        for refused in refusals() {
            assert!(
                matches!(
                    &refused,
                    SetError::DirNotHeld { dir: held, why: NotKept::Writes { allowed, .. } }
                        if *held == dir && allowed == USERS
                ),
                "{refused:?}"
            );
        }
        let_every_user_write(&above);
        for refused in refusals() {
            assert!(
                matches!(
                    &refused,
                    SetError::AboveNotHeld {
                        dir: held,
                        why: NotHeldAbove::NotKept(NotKept::Writes { allowed, .. }),
                    } if *held == above && allowed == USERS
                ),
                "{refused:?}"
            );
        }
        assert!(!dir.join("db.json").exists(), "nothing was written");
    }

    /// A junction, which any account can make, is opened itself and
    /// refused, wherever it leads, and so is a file at the directory's
    /// place and a directory under a set's name.
    #[test]
    fn a_junction_or_a_file_at_the_sets_directory_and_a_directory_under_a_set_s_name_are_no_real_ones()
     {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("sets");
        let sets = Sets::handed(dir.clone());
        drop(sets.keep(&name("web"), "web.lusid").expect("keep the set"));

        let linked = scratch.path().join("linked");
        let made = ["/c", "mklink", "/J", linked.to_str().unwrap()];
        ran("cmd", &[&made[..], &[dir.to_str().unwrap()]].concat());
        let file = scratch.path().join("file");
        std::fs::write(&file, "").unwrap();
        for at in [&linked, &file] {
            let sets = Sets::handed(at.clone());
            for refused in [
                sets.read(&name("web")).map(drop).unwrap_err(),
                sets.keep(&name("web"), "web.lusid").map(drop).unwrap_err(),
            ] {
                assert!(
                    matches!(&refused, SetError::DirNotReal { dir } if dir == at),
                    "{refused:?}"
                );
            }
        }

        std::fs::create_dir(dir.join("held.json")).unwrap();
        for refused in [
            sets.read(&name("held")).map(drop).unwrap_err(),
            sets.keep(&name("held"), "web.lusid").map(drop).unwrap_err(),
        ] {
            assert!(matches!(refused, SetError::NotReal { .. }), "{refused:?}");
        }
    }

    fn entry(key: &str) -> Entry {
        Entry {
            key: key.parse().expect("a key"),
            paths: vec!["item".parse().expect("a path")],
            requires: Vec::new(),
            sudo: false,
            first: First::Thing(Did::Found),
            wrote: None,
            key_file: None,
            added: Vec::new(),
        }
    }

    /// A write is whole or not at all. A reader that holds the set open
    /// as Rust opens a file reads to the end what it opened, while a new
    /// read finds the set as written. Where a program holds the set open
    /// and shares no delete, the write is refused by the set's name and
    /// the set reads as it was, whole, and the next writer writes over
    /// what that write left beside it.
    #[test]
    fn a_set_is_replaced_whole_under_a_reader_that_holds_it_open_and_stays_as_it_was_where_the_rename_is_refused()
     {
        use std::os::windows::fs::OpenOptionsExt;

        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("sets");
        let sets = Sets::handed(dir.clone());
        let set = dir.join("web.json");
        let read = || {
            let read = sets.read(&name("web")).expect("read the set");
            read.expect("the set is there").entries
        };
        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        let empty = std::fs::read_to_string(&set).unwrap();

        let mut holder = File::open(&set).unwrap();
        kept.record(vec![entry("file:/a")], SecretsWrote::default())
            .expect("record under a reader");
        let mut held = String::new();
        holder.read_to_string(&mut held).unwrap();
        assert_eq!(held, empty, "the reader reads on what it opened");
        assert_eq!(read(), [entry("file:/a")]);
        drop(holder);

        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&set)
            .unwrap();
        let refused = kept
            .record(vec![entry("file:/b")], SecretsWrote::default())
            .unwrap_err();
        assert!(
            matches!(&refused, SetError::Write { path, .. } if *path == set),
            "{refused:?}"
        );
        assert_eq!(read(), [entry("file:/a")], "the set is as it was");
        drop(holder);
        drop(kept);
        assert!(
            dir.join("web.json.new").is_file(),
            "the refused write is left"
        );

        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        assert!(!dir.join("web.json.new").exists());
        kept.record(vec![entry("file:/c")], SecretsWrote::default())
            .expect("record the entry");
        assert_eq!(read(), [entry("file:/a"), entry("file:/c")]);
    }

    /// No worker built for Windows keeps the file beside a set that
    /// holds what lusid wrote of its secrets' files: a write of one is
    /// refused by name with the set left as it was, and one that is
    /// there refuses the set's writer by name, never read as holding
    /// nothing.
    #[test]
    fn what_lusid_wrote_of_a_secret_s_file_is_refused_by_name_and_so_is_a_file_of_it_that_is_there()
    {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("sets");
        let sets = Sets::handed(dir.clone());
        let mut kept = sets.keep(&name("web"), "web.lusid").expect("keep the set");
        let mut secret = entry("file:/secret");
        secret.wrote = Some(Wrote::Secret);
        let mut wrote = SecretsWrote::default();
        wrote.hold(
            secret.key.clone(),
            Wrote::Bytes {
                sha256: "0".repeat(64),
                len: 6,
            },
        );

        let refused = kept.record(vec![secret], wrote).unwrap_err();
        let said = refused.to_string();
        for named in [
            "web.secrets",
            "lusid has no Windows case of the file beside a set",
        ] {
            assert!(said.contains(named), "{named:?} is not in: {said}");
        }
        let read = sets.read(&name("web")).expect("read the set");
        assert_eq!(read.expect("the set is there").entries, []);
        drop(kept);

        std::fs::write(dir.join("web.secrets"), "{}").unwrap();
        let refused = sets.keep(&name("web"), "web.lusid").unwrap_err();
        let said = refused.to_string();
        for named in [
            "web.secrets",
            "lusid has no Windows case of the file beside a set",
        ] {
            assert!(said.contains(named), "{named:?} is not in: {said}");
        }
    }
}
