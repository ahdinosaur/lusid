//! The record of a run: every line of its stream, kept on the machine the
//! run is on, in a file only the user the worker runs as can read. See the
//! crate README, "The record".
//!
//! A run holds a lock on its record for as long as its process lives, which
//! is what says a run is in flight ([`in_flight`]): a run that was killed
//! holds none, with no mark left to clear. The lock is `flock`'s, which is
//! the open file's and not the process's, so two runs of one test process
//! hold two.

use std::{
    fs::{Metadata, TryLockError},
    io,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

use jiff::Timestamp;
use lusid_apply_stdio::{NoLaterName, RunKind, RunName};
use lusid_ctx::Paths;
use nix::{
    errno::Errno,
    fcntl::{OFlag, openat},
    libc,
    sys::stat::Mode,
};
use thiserror::Error;
use tokio::{
    fs::{DirBuilder, File, OpenOptions},
    io::AsyncWriteExt,
};
use tracing::{debug, info};

/// How many records of each kind are kept: of the applies, of the previews
/// and of the parses. A run that begins drops the oldest records of its own
/// kind beyond this count, its own among those kept.
///
/// Each kind has its count, so a preview or a parse, which an agent may
/// start freely, drops no apply's record.
pub const RECORDS_KEPT: usize = 100;

/// What a record's file name ends in, after the run's name: the file holds
/// one JSON object a line.
const RECORD_SUFFIX: &str = ".jsonl";

/// The file in the records' directory whose lock a run holds while it
/// begins, and a listing while it reads which runs are in flight. It holds
/// nothing. Its name is no record's, so nothing drops it.
const BEGIN_LOCK: &str = "begin.lock";

/// The directory the records of this machine's runs are kept in, as the
/// user the worker runs as.
pub(crate) fn records_dir(paths: &Paths) -> PathBuf {
    paths.state_dir().join("runs")
}

/// The file the record of the run `name` is kept in, in `dir`. The path is
/// built from a [`RunName`] alone, never from a text that was not read as
/// one, so it is a file of `dir` itself.
pub(crate) fn record_path(dir: &Path, name: &RunName) -> PathBuf {
    dir.join(record_name(name))
}

/// The name of the file the record of the run `name` is kept in.
fn record_name(name: &RunName) -> String {
    format!("{name}{RECORD_SUFFIX}")
}

/// Why a run's record could not be kept. Each names the directory, or the
/// file in it.
#[derive(Error, Debug)]
pub enum RecordError {
    /// The directory, or one above it, is not there and cannot be made:
    /// the user of this run may not write where it would stand, or a file
    /// stands in its way. Make it for that user, or free its place.
    #[error("the directory for the records of runs, {}, cannot be made: {source}", dir.display())]
    MakeDir {
        /// The records' directory.
        dir: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The directory is there and cannot be read, or looked at.
    #[error("the directory for the records of runs, {}, cannot be read: {source}", dir.display())]
    ReadDir {
        /// The records' directory.
        dir: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The directory was there, and is not one the worker made: a record
    /// written into it could be read, or replaced, by another user. Give
    /// it to the user of this run with mode `0700`, or move it away.
    #[error(
        "the directory for the records of runs, {}, is not a directory that only the user of this run (uid {uid}) can read and write: its owner is uid {owner} and its mode is {mode:o}",
        dir.display()
    )]
    NotPrivate {
        /// The records' directory.
        dir: PathBuf,
        /// The user this run is as.
        uid: u32,
        /// The user that owns what stands at `dir`.
        owner: u32,
        /// The permission bits of what stands at `dir`.
        mode: u32,
    },

    /// The run's own file cannot be created in the directory: the disk
    /// is full, or read-only.
    #[error("the record of this run, {}, cannot be created: {source}", path.display())]
    Create {
        /// The record's file.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// No run can be named after a record in the directory, which holds
    /// the last millisecond a run's name can: a clock or a file put it far
    /// ahead. The run does not begin. Remove every record named ahead of
    /// the clock, `path` among them.
    #[error("no run can be named after the record {}, which is named at the last millisecond a run's name can hold: remove every record named ahead of the clock", path.display())]
    NoName {
        /// The record whose name stands in the way.
        path: PathBuf,
    },

    /// The lock a run begins under cannot be made or taken in the
    /// directory, so the run does not begin: it could not hold the count
    /// kept, nor tell whether an apply is in flight.
    #[error("the lock a run begins under, {}, cannot be taken: {source}", path.display())]
    BeginLock {
        /// The lock's file.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Whether an apply is in flight cannot be read, so an apply does not
    /// begin: the record of an earlier one cannot be opened, or its lock
    /// cannot be tried.
    #[error("whether the run of the record {} is in flight cannot be read: {source}", path.display())]
    InFlightUnread {
        /// The record's file.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// An apply is in flight on this machine, as this user, and two
    /// applies do not run at once. The apply that was to begin does not,
    /// and keeps no record. Wait for `run` to end, or stop it with a
    /// signal to its worker's process.
    #[error(
        "the apply {run} is in flight on this machine as this user, whose record is {}, and two applies do not run at once: wait for it to end, or stop it with a signal to its worker's process",
        path.display()
    )]
    ApplyInFlight {
        /// The apply in flight.
        run: RunName,
        /// Its record.
        path: PathBuf,
    },

    /// The run's own file was created, and its lock cannot be taken: the
    /// file system refuses a lock, or something else holds one on a file
    /// this run has just made. The run does not begin, and the file is
    /// taken away again.
    #[error("the record of this run, {}, cannot be locked: {source}", path.display())]
    Lock {
        /// The record's file.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// A line cannot be written to the run's record, mid-run: the disk
    /// filled up, or went away. The run ends there.
    #[error("the record of this run, {}, cannot be written: {source}", path.display())]
    Write {
        /// The record's file.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// A line was not written to the run's record, since a write to it
    /// failed before: the record ends where that write failed.
    #[error("the record of this run, {}, ended where a write to it failed, and takes no later line", path.display())]
    Ended {
        /// The record's file.
        path: PathBuf,
    },

    /// A record beyond the count kept cannot be removed, so the bound
    /// would not hold. The run does not begin, and keeps no record of its
    /// own. Remove what stands at `path`.
    #[error("the record of an older run, {}, cannot be dropped: {source}", path.display())]
    Drop {
        /// The older record's file.
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// The record of the run in flight: the file its lines are written to.
#[derive(Debug)]
pub(crate) struct Record {
    path: PathBuf,
    file: File,

    /// Whether a write to the record failed. It then takes no later line,
    /// so a line torn by that write is its last, and no whole line follows
    /// it.
    failed: bool,
}

impl Record {
    /// Begin the record of a run of `kind` that begins at `now`, in `dir`,
    /// and return the run's name with it.
    ///
    /// - `dir` is made where it is not there, for this user alone, and
    ///   refused where it is there and is not this user's alone.
    /// - One run begins at a time: the rest is done under the lock of
    ///   [`BEGIN_LOCK`], so the count kept is exact, and no reader that
    ///   takes the lock sees a record its run does not yet hold.
    /// - An apply does not begin while an apply is in flight
    ///   ([`RecordError::ApplyInFlight`]). A preview and a parse begin
    ///   beside one, and an apply beside them.
    /// - The name is the first that sorts after every record in `dir` and
    ///   that no other run has taken ([`RunName::after`]). The file is
    ///   created under it, and never opened where one is there. Where no
    ///   name sorts after a record's, the run does not begin.
    /// - The run takes the lock on its record, and holds it until the
    ///   record is dropped: for a worker, until its process ends.
    /// - Then the oldest records of `kind` are dropped, so that `keep` of
    ///   them are left, this one among them, and beside them every older
    ///   one whose run is in flight: no run in flight loses its record.
    ///   Where one cannot be dropped the run does not begin, and its own
    ///   file is taken away again: a run that reads nothing of the plan
    ///   leaves no empty record.
    pub(crate) async fn begin(
        dir: &Path,
        kind: RunKind,
        now: Timestamp,
        keep: usize,
    ) -> Result<(RunName, Record), RecordError> {
        make_private_dir(dir).await?;
        let _beginning = begin_lock(dir).await?;
        let kept = kept_in(dir).await?;
        let of_kind: Vec<&RunName> = kept.iter().filter(|kept| kept.kind() == kind).collect();

        if kind == RunKind::Apply {
            for apply in of_kind.iter().rev() {
                let path = record_path(dir, apply);
                match in_flight(&path) {
                    Ok(false) => {}
                    Ok(true) => {
                        return Err(RecordError::ApplyInFlight {
                            run: (*apply).clone(),
                            path,
                        });
                    }
                    Err(source) => return Err(RecordError::InFlightUnread { path, source }),
                }
            }
        }

        let no_name = |no_later: NoLaterName| RecordError::NoName {
            path: record_path(dir, &no_later.newest),
        };
        let mut name = RunName::after(kept.last(), now, kind).map_err(no_name)?;
        let (record, file) = loop {
            let path = record_path(dir, &name);
            let created = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .await;
            match created {
                Ok(file) => break (path, file),
                // A file stands under the name that is listed as no
                // record of this directory's: one made since the listing.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    name = name.later(kind).map_err(no_name)?;
                }
                Err(source) => return Err(RecordError::Create { path, source }),
            }
        };
        // The record is this run's from here to the end of its process.
        // Nothing else has opened a file made under the begin lock, so the
        // lock is free.
        let file = file.into_std().await;
        if let Err(refused) = file.try_lock() {
            let source = match refused {
                TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
                TryLockError::Error(source) => source,
            };
            let _ = tokio::fs::remove_file(&record).await;
            return Err(RecordError::Lock {
                path: record,
                source,
            });
        }
        let file = File::from_std(file);
        info!(run = %name, record = %record.display(), "keeping the run's record");

        // One more than those listed is kept now: this run's own.
        let beyond = (of_kind.len() + 1).saturating_sub(keep).min(of_kind.len());
        for oldest in &of_kind[..beyond] {
            let path = record_path(dir, oldest);
            let dropped = match in_flight(&path) {
                Ok(true) => {
                    debug!(run = %oldest, "kept the record of an older run, which is in flight");
                    continue;
                }
                Ok(false) => tokio::fs::remove_file(&path).await,
                Err(source) => Err(source),
            };
            match dropped {
                Ok(()) => debug!(run = %oldest, "dropped the record of an older run"),
                // It was taken away by hand meanwhile.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(source) => {
                    // The refusal is the drop's, whatever becomes of this.
                    let _ = tokio::fs::remove_file(&record).await;
                    return Err(RecordError::Drop { path, source });
                }
            }
        }

        Ok((
            name,
            Record {
                path: record,
                file,
                failed: false,
            },
        ))
    }

    /// Write `line`, one whole line of the stream with its newline, as the
    /// record's next line. Refused, with nothing written, once a write has
    /// failed.
    pub(crate) async fn write_line(&mut self, line: &[u8]) -> Result<(), RecordError> {
        if self.failed {
            return Err(RecordError::Ended {
                path: self.path.clone(),
            });
        }
        let written = async {
            self.file.write_all(line).await?;
            // A tokio file hands a write to another thread, and the flush
            // waits for it: an error of the write comes back here.
            self.file.flush().await
        };
        written.await.map_err(|source| {
            self.failed = true;
            RecordError::Write {
                path: self.path.clone(),
                source,
            }
        })
    }
}

/// Whether the run of the record at `path` is in flight: its worker holds
/// the record's lock, which it does from the record's first moment under
/// its name, less the instant [`Record::begin`] takes it in, to the end of
/// its process. A caller that must not meet that instant holds the
/// listing's lock ([`listing_lock`]).
///
/// So `false` is a run that is over: it ended, or was killed. A record
/// that is not there is no run in flight.
///
/// Three system calls, none of which waits.
pub(crate) fn in_flight(path: &Path) -> io::Result<bool> {
    match std::fs::File::open(path) {
        Ok(record) => locked_by_its_run(&record),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(source),
    }
}

/// Whether a run holds its lock on `record`, which was opened to ask.
fn locked_by_its_run(record: &std::fs::File) -> io::Result<bool> {
    // A shared lock is refused only where the run holds its own, and is
    // given back as `record` closes.
    match record.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(source)) => Err(source),
    }
}

/// Take the begin lock of the records' directory `dir` as `shared` says,
/// waiting for whoever holds it against that: a run's begin, which is a few
/// system calls. It is held until what this returns is dropped. The lock's
/// file is made where there is none.
async fn lock_of_begins(dir: &Path, shared: bool) -> Result<std::fs::File, RecordError> {
    let path = dir.join(BEGIN_LOCK);
    let take = {
        let path = path.clone();
        move || -> io::Result<std::fs::File> {
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&path)?;
            if shared {
                lock.lock_shared()?;
            } else {
                lock.lock()?;
            }
            Ok(lock)
        }
    };
    // The lock may wait on another run's begin, so it is taken off the
    // runtime's own threads.
    let taken = tokio::task::spawn_blocking(take)
        .await
        .unwrap_or_else(|join| Err(io::Error::other(join)));
    taken.map_err(|source| RecordError::BeginLock { path, source })
}

/// The lock a run begins under: no other run begins, and no listing reads,
/// until what this returns is dropped.
async fn begin_lock(dir: &Path) -> Result<std::fs::File, RecordError> {
    lock_of_begins(dir, false).await
}

/// The lock a listing reads under which runs are in flight: any number
/// read at once, and no run begins until what this returns is dropped. So
/// every record the listing finds is its run's from its first moment. It
/// makes the lock's file in `dir` where no run has yet, and nothing else.
pub(crate) async fn listing_lock(dir: &Path) -> Result<std::fs::File, RecordError> {
    lock_of_begins(dir, true).await
}

/// Make `dir`, and what is missing above it, for this user alone, and hold
/// that it is this user's alone where it was there.
async fn make_private_dir(dir: &Path) -> Result<(), RecordError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .await
        .map_err(|source| RecordError::MakeDir {
            dir: dir.to_owned(),
            source,
        })?;
    held_private(dir).await
}

/// Hold that `dir` is a directory of this user's alone: a record written
/// into any other could be read, or replaced, by another user, and a
/// record read out of one may be no record of a run. A `dir` that is not
/// there is refused as one that cannot be read.
pub(crate) async fn held_private(dir: &Path) -> Result<(), RecordError> {
    // The link itself is read, not what it leads to: a link another user
    // put in the directory's place is theirs.
    let found = tokio::fs::symlink_metadata(dir)
        .await
        .map_err(|source| RecordError::ReadDir {
            dir: dir.to_owned(),
            source,
        })?;
    private(dir, &found)
}

/// Hold that `found`, which was read of what stands or stood at `dir`, is
/// a directory of this user's with no bit for its group or for others.
fn private(dir: &Path, found: &Metadata) -> Result<(), RecordError> {
    let uid = nix::unistd::geteuid().as_raw();
    let mode = found.mode() & 0o7777;
    if !found.is_dir() || found.uid() != uid || mode & 0o077 != 0 {
        return Err(RecordError::NotPrivate {
            dir: dir.to_owned(),
            uid,
            owner: found.uid(),
            mode,
        });
    }
    Ok(())
}

/// The records' directory, held open, and checked as what is held.
///
/// [`held_private`] reads what stands at a path, and a later open by that
/// path may reach another directory: a user who can write a directory
/// above this one can move it away and put their own in its place. What is
/// opened through a `Held` is in the directory that was checked, whatever
/// has become of its path since. A run's road is made, opened and removed
/// so, and a reading worker attaches to one so
/// ([`Road`](crate::answers::Road), [`attach`](crate::answers::attach)).
///
/// Note(cc): a run's record and the begin lock are still opened by the
/// path. They move here when a run is to hold its record in the directory
/// it checked.
#[derive(Debug)]
pub(crate) struct Held {
    dir: std::fs::File,

    /// The path it was opened by, for a message alone: nothing is opened
    /// by it again.
    path: PathBuf,
}

impl Held {
    /// Open `dir`, and hold that what was opened is a directory of this
    /// user's alone. A link at `dir` is refused, as [`held_private`]
    /// refuses one, and so is a `dir` that is not there: each as a
    /// directory that cannot be read.
    pub(crate) fn open(dir: &Path) -> Result<Self, RecordError> {
        let unread = |source| RecordError::ReadDir {
            dir: dir.to_owned(),
            source,
        };
        let held = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)
            .map_err(unread)?;
        // Of the open directory (fstat(2)), not of the path.
        let found = held.metadata().map_err(unread)?;
        private(dir, &found)?;
        Ok(Self {
            dir: held,
            path: dir.to_owned(),
        })
    }

    /// The path this directory was opened by, to name it in a message.
    /// What stands there now may be another.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// As [`in_flight`], of the record of the run `name` in this
    /// directory.
    pub(crate) fn in_flight(&self, name: &RunName) -> io::Result<bool> {
        let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC;
        match openat(self, record_name(name).as_str(), flags, Mode::empty()) {
            Ok(record) => locked_by_its_run(&record.into()),
            Err(Errno::ENOENT) => Ok(false),
            Err(source) => Err(source.into()),
        }
    }
}

impl AsFd for Held {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.dir.as_fd()
    }
}

/// The names of the records kept in `dir`, oldest first. A file that is
/// not named as a record is not one, and is left as it is.
pub(crate) async fn kept_in(dir: &Path) -> Result<Vec<RunName>, RecordError> {
    let unread = |source| RecordError::ReadDir {
        dir: dir.to_owned(),
        source,
    };
    let mut entries = tokio::fs::read_dir(dir).await.map_err(unread)?;
    let mut kept = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(unread)? {
        let name = entry.file_name();
        let name = name
            .to_str()
            .and_then(|name| name.strip_suffix(RECORD_SUFFIX))
            .and_then(|name| name.parse::<RunName>().ok());
        kept.extend(name);
    }
    kept.sort();
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().expect("the test's time is one")
    }

    /// The names of the files in `dir`, in order, but the begin lock,
    /// which the first run to begin there leaves.
    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read the records' directory")
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != BEGIN_LOCK)
            .collect();
        names.sort();
        names
    }

    /// What is held is checked as it was opened: a directory of this
    /// user's alone is held, and one a group may read, a link to a private
    /// directory, a file and nothing at all are each refused.
    #[test]
    fn a_directory_is_held_only_where_what_was_opened_is_this_user_s_alone() {
        let scratch = TempDir::new().unwrap();
        let private = scratch.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(Held::open(&private).unwrap().path(), private);

        let shared = scratch.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o750)).unwrap();
        let refusal = Held::open(&shared).unwrap_err();
        assert!(
            matches!(&refusal, RecordError::NotPrivate { dir, mode: 0o750, .. } if *dir == shared),
            "{refusal}"
        );

        let linked = scratch.path().join("linked");
        std::os::unix::fs::symlink(&private, &linked).unwrap();
        let file = scratch.path().join("file");
        std::fs::write(&file, "").unwrap();
        let missing = scratch.path().join("missing");
        for dir in [linked, file, missing] {
            let refusal = Held::open(&dir).unwrap_err();
            assert!(
                matches!(&refusal, RecordError::ReadDir { dir: named, .. } if *named == dir),
                "{refusal}"
            );
        }
    }

    /// Whether a run is in flight is read in the directory that is held,
    /// wherever that directory's path leads now.
    #[test]
    fn a_held_directory_reads_a_record_s_lock_where_the_directory_went() {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let run = RunName::after(None, at("2026-12-06T02:36:43.123Z"), RunKind::Apply).unwrap();
        let record = std::fs::File::create(record_path(&dir, &run)).unwrap();
        record.lock().unwrap();
        let held = Held::open(&dir).unwrap();

        let moved = scratch.path().join("moved");
        std::fs::rename(&dir, &moved).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(record_path(&dir, &run), "").unwrap();
        assert!(!in_flight(&record_path(&dir, &run)).unwrap());
        assert!(held.in_flight(&run).unwrap());

        drop(record);
        assert!(!held.in_flight(&run).unwrap());
        let other = run.later(RunKind::Apply).unwrap();
        assert!(!held.in_flight(&other).unwrap(), "no record, so no run");
    }

    #[tokio::test]
    async fn two_runs_that_begin_in_one_instant_have_two_names_and_two_records() {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43.123Z");

        let (first, _) = Record::begin(&dir, RunKind::Apply, now, 10).await.unwrap();
        let (second, _) = Record::begin(&dir, RunKind::Preview, now, 10)
            .await
            .unwrap();
        // A clock that was set back names a run after the newest record
        // all the same.
        let (third, _) = Record::begin(&dir, RunKind::Apply, at("2020-01-01T00:00:00Z"), 10)
            .await
            .unwrap();

        assert_eq!(first.to_string(), "20261206-023643-123-apply");
        assert_eq!(second.to_string(), "20261206-023643-124-preview");
        assert_eq!(third.to_string(), "20261206-023643-125-apply");
        assert_eq!(
            files_in(&dir),
            [
                "20261206-023643-123-apply.jsonl",
                "20261206-023643-124-preview.jsonl",
                "20261206-023643-125-apply.jsonl",
            ]
        );
    }

    #[tokio::test]
    async fn a_run_drops_the_oldest_records_of_its_own_kind_alone_and_no_other_file() {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");
        let (apply, _) = Record::begin(&dir, RunKind::Apply, now, 2).await.unwrap();
        std::fs::write(dir.join("notes.txt"), "not a record").unwrap();

        // Three previews, where two of a kind are kept.
        let mut previews = Vec::new();
        for _ in 0..3 {
            let (name, _) = Record::begin(&dir, RunKind::Preview, now, 2).await.unwrap();
            previews.push(name);
        }

        assert_eq!(
            files_in(&dir),
            [
                format!("{apply}.jsonl"),
                format!("{}.jsonl", previews[1]),
                format!("{}.jsonl", previews[2]),
                "notes.txt".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn a_run_that_begins_with_the_bound_at_one_leaves_the_record_of_a_run_in_flight() {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");
        // A run in flight holds its record, as a worker does to the end
        // of its process.
        let (held, in_flight_run) = Record::begin(&dir, RunKind::Preview, now, 1).await.unwrap();
        assert!(in_flight(&record_path(&dir, &held)).unwrap());

        let (second, _) = Record::begin(&dir, RunKind::Preview, now, 1).await.unwrap();

        // The held run's record is beyond the one kept, and is left.
        assert_eq!(
            files_in(&dir),
            [format!("{held}.jsonl"), format!("{second}.jsonl")]
        );

        // Once the run is over its record is one more beyond the count.
        drop(in_flight_run);
        assert!(!in_flight(&record_path(&dir, &held)).unwrap());
        let (third, _) = Record::begin(&dir, RunKind::Preview, now, 1).await.unwrap();

        assert_eq!(files_in(&dir), [format!("{third}.jsonl")]);
    }

    #[tokio::test]
    async fn an_apply_does_not_begin_while_an_apply_is_in_flight_and_a_preview_and_a_parse_do() {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");
        let (first, in_flight_run) = Record::begin(&dir, RunKind::Apply, now, 10).await.unwrap();
        let first_record = record_path(&dir, &first);

        let refusal = Record::begin(&dir, RunKind::Apply, now, 10)
            .await
            .unwrap_err();

        assert!(
            matches!(
                &refusal,
                RecordError::ApplyInFlight { run, path } if run == &first && path == &first_record
            ),
            "{refusal:?}"
        );
        assert!(
            refusal.to_string().contains(&first.to_string()),
            "{refusal}"
        );
        // The apply that was refused left no record.
        assert_eq!(files_in(&dir), [format!("{first}.jsonl")]);

        // A preview and a parse begin beside the apply.
        let (preview, _) = Record::begin(&dir, RunKind::Preview, now, 10)
            .await
            .unwrap();
        let (parse, _) = Record::begin(&dir, RunKind::Parse, now, 10).await.unwrap();

        // Once the first is over, an apply begins.
        drop(in_flight_run);
        let (second, _) = Record::begin(&dir, RunKind::Apply, now, 10).await.unwrap();

        assert_eq!(
            files_in(&dir),
            [
                format!("{first}.jsonl"),
                format!("{preview}.jsonl"),
                format!("{parse}.jsonl"),
                format!("{second}.jsonl"),
            ]
        );
    }

    #[tokio::test]
    async fn a_record_no_worker_holds_is_a_run_that_is_over_and_so_is_one_that_is_not_there() {
        let scratch = TempDir::new().unwrap();
        // A record a killed run left: a file, with no lock on it.
        let left = scratch.path().join("20261206-023643-000-apply.jsonl");
        std::fs::write(&left, "").unwrap();

        assert!(!in_flight(&left).unwrap());
        assert!(!in_flight(&scratch.path().join("20261206-023643-001-apply.jsonl")).unwrap());
    }

    #[tokio::test]
    async fn a_run_that_cannot_drop_an_older_record_is_refused_and_leaves_no_record_of_its_own() {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");
        Record::begin(&dir, RunKind::Parse, now, 1).await.unwrap();
        std::fs::remove_file(dir.join("20261206-023643-000-parse.jsonl")).unwrap();
        // A directory stands where the older record was, which no removal
        // of a file takes away.
        let stuck = dir.join("20261206-023643-000-parse.jsonl");
        std::fs::create_dir(&stuck).unwrap();

        let refusal = Record::begin(&dir, RunKind::Parse, now, 1)
            .await
            .unwrap_err();

        assert!(
            matches!(&refusal, RecordError::Drop { path, .. } if path == &stuck),
            "{refusal:?}"
        );
        assert_eq!(files_in(&dir), ["20261206-023643-000-parse.jsonl"]);
    }

    #[tokio::test]
    async fn a_run_that_cannot_be_named_after_the_newest_record_is_refused_and_names_it() {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");
        // The newest record holds the last millisecond a timestamp takes.
        Record::begin(&dir, RunKind::Parse, now, 10).await.unwrap();
        let last = dir.join("99991230-220000-999-apply.jsonl");
        std::fs::write(&last, "").unwrap();

        for kind in RunKind::ALL {
            let refusal = Record::begin(&dir, kind, now, 10).await.unwrap_err();

            assert!(
                matches!(&refusal, RecordError::NoName { path } if path == &last),
                "{refusal:?}"
            );
            assert!(
                refusal.to_string().contains(&last.display().to_string()),
                "{refusal}"
            );
        }
        // No run left a record, and none was dropped.
        assert_eq!(
            files_in(&dir),
            [
                "20261206-023643-000-parse.jsonl",
                "99991230-220000-999-apply.jsonl",
            ]
        );
    }

    #[tokio::test]
    async fn after_a_write_to_the_record_fails_no_later_line_is_written_to_it() {
        let scratch = TempDir::new().unwrap();
        let path = scratch.path().join("record.jsonl");
        std::fs::write(&path, "").unwrap();
        // A file opened for reading alone refuses a write.
        let mut record = Record {
            path: path.clone(),
            file: File::open(&path).await.unwrap(),
            failed: false,
        };

        let refusal = record.write_line(b"{\"seq\":0}\n").await.unwrap_err();
        assert!(
            matches!(&refusal, RecordError::Write { path: named, .. } if named == &path),
            "{refusal:?}"
        );

        // The file would now take a line: the record writes none to it.
        record.file = OpenOptions::new().append(true).open(&path).await.unwrap();
        let refusal = record.write_line(b"{\"seq\":1}\n").await.unwrap_err();

        assert!(
            matches!(&refusal, RecordError::Ended { path: named } if named == &path),
            "{refusal:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }

    #[tokio::test]
    async fn a_directory_that_is_not_this_user_s_alone_is_refused_by_name() {
        let scratch = TempDir::new().unwrap();
        let now = at("2026-12-06T02:36:43Z");

        // A directory that others can read, and a link in its place.
        let open = scratch.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        let linked = scratch.path().join("linked");
        let private = scratch.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&private, &linked).unwrap();

        for dir in [&open, &linked] {
            let refusal = Record::begin(dir, RunKind::Apply, now, 10)
                .await
                .unwrap_err();

            assert!(
                matches!(&refusal, RecordError::NotPrivate { dir: named, .. } if named == dir),
                "{refusal:?}"
            );
            assert!(
                refusal.to_string().contains(&dir.display().to_string()),
                "{refusal}"
            );
            assert!(files_in(&private).is_empty(), "a record was written");
        }
    }
}
