//! The record of a run: every line of its stream, kept on the machine the
//! run is on, in a file only the user the worker runs as can read. See the
//! crate README, "The record".
//!
//! A run holds a lock on its record for as long as its process lives, which
//! is what says a run is in flight ([`Held::in_flight`]): a run that was killed
//! holds none, with no mark left to clear. The lock is the open file's and
//! not the process's, so two runs of one test process hold two. On Unix it
//! is `flock`'s. On Windows a lock stops every read of the bytes it holds,
//! so it is on one byte far past any a line is written to
//! ([`RUN_LOCK_AT`]).

#[cfg(unix)]
use std::fs::Metadata;
#[cfg(unix)]
use std::os::{
    fd::{AsFd, BorrowedFd},
    unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
};
use std::{
    fs::TryLockError,
    io,
    path::{Path, PathBuf},
};

use jiff::Timestamp;
use lusid_apply_stdio::{NoLaterName, RunKind, RunName};
use lusid_ctx::Paths;
#[cfg(unix)]
use nix::{
    dir::Dir,
    errno::Errno,
    fcntl::{OFlag, openat},
    libc,
    sys::stat::Mode,
    unistd::{UnlinkatFlags, unlinkat},
};
use thiserror::Error;
use tokio::{fs::File, io::AsyncWriteExt};
use tracing::{debug, info};

use crate::alone::NotAlone;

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

/// Make `dir`, and what is missing above it, for this user alone, and
/// refuse one that was there and is not a directory of this user's alone,
/// as a run does of its records' directory: a link and a file among them.
/// For a directory above a records' directory that whoever starts the
/// worker makes, as `lusid` does for the builds of an entry.
pub fn make_private_dir(dir: &Path) -> Result<(), RecordError> {
    Held::make(dir).map(drop)
}

/// The name of the file the record of the run `name` is kept in, in the
/// records' directory. It is built from a [`RunName`] alone, never from a
/// text that was not read as one, so it names a file of that directory
/// itself.
fn record_name(name: &RunName) -> String {
    format!("{name}{RECORD_SUFFIX}")
}

/// The run whose record a file named `file` in a records' directory is,
/// and `None` for a file that is not named as a record.
fn run_named(file: &str) -> Option<RunName> {
    file.strip_suffix(RECORD_SUFFIX)?.parse().ok()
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

    /// Windows's case of [`RecordError::NotPrivate`]: what was opened is
    /// not a directory of this run's account alone, by its owner and its
    /// access list, or is a link. Take the other accounts' entries out
    /// of its list, or move it away.
    #[error(
        "the directory for the records of runs, {}, is not a directory that only the account of this run can read and write: {why}",
        dir.display()
    )]
    NotAlone {
        /// The records' directory.
        dir: PathBuf,
        /// What of it lets another account in.
        #[source]
        why: NotAlone,
    },

    /// Windows's alone: the account this run is as cannot be read from
    /// the process's token, so the directory cannot be held to it.
    #[error(
        "the account of this run cannot be read, which the directory for the records of runs, {}, is held to: {source}",
        dir.display()
    )]
    Account {
        /// The records' directory.
        dir: PathBuf,
        #[source]
        source: io::Error,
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
    /// and keeps no record. Wait for `run` to end, or cancel it, which
    /// stops it once what it has out has ended.
    #[error(
        "the apply {run} is in flight on this machine as this user, whose record is {}, and two applies do not run at once: wait for it to end, or cancel it, which stops it once what it has out has ended",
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

    /// The directory cannot be synced to the disk once the run's record is
    /// made in it, so the record's name would not be kept through a machine
    /// that goes down: the disk went away, or the file system refuses a
    /// sync. The run does not begin, and its file is taken away again.
    #[error("the directory for the records of runs, {}, cannot be synced to the disk once this run's record is made in it: {source}", dir.display())]
    SyncDir {
        /// The records' directory.
        dir: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The run's record cannot be synced to the disk once its final line
    /// is written: the disk went away, or the file system refuses a sync.
    /// The line may be in the record, and the record takes no later line,
    /// as after a write that fails.
    #[error("the record of this run, {}, cannot be synced to the disk: {source}", path.display())]
    Sync {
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
    /// - Everything is done through `dir` as the run holds it
    ///   ([`Held::make`]), and nothing by its path: the lock is taken, the
    ///   records are listed, each lock is read, and the record is created
    ///   in the directory that was checked, whatever stands at its path by
    ///   then.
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
    /// - The directory is synced once the record is made in it, so the
    ///   record's name is on the disk before any line is written to it.
    /// - Then the oldest records of `kind` are dropped, so that `keep` of
    ///   them are left, this one among them, and beside them every older
    ///   one whose run is in flight: no run in flight loses its record.
    ///   Where one cannot be dropped the run does not begin, and its own
    ///   file is taken away again: a run that reads nothing of the plan
    ///   leaves no empty record.
    /// - `read` is handed the applies' records that were there before this
    ///   run's own, oldest first, and what it returns comes back with the
    ///   run's name and record. It is called under the lock the run begins
    ///   under, once an apply has found no apply in flight and before any
    ///   record is dropped. So for an apply every record it is handed is
    ///   over, and none is written while it reads: what an apply carries
    ///   in is read here
    ///   ([`left_by_the_apply_before`](crate::owed::left_by_the_apply_before)).
    ///   A preview begins beside an apply in flight, whose record it is
    ///   handed with the rest, as far as it is written.
    pub(crate) async fn begin<T>(
        dir: &Held,
        kind: RunKind,
        now: Timestamp,
        keep: usize,
        read: impl FnOnce(&[&RunName]) -> T,
    ) -> Result<(RunName, Record, T), RecordError> {
        let _beginning = dir.begin_lock().await?;
        let kept = dir.kept()?;
        let of_kind: Vec<&RunName> = kept.iter().filter(|kept| kept.kind() == kind).collect();

        if kind == RunKind::Apply {
            for apply in of_kind.iter().rev() {
                let path = dir.record_path(apply);
                match dir.in_flight(apply) {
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

        let applies = kept.iter().filter(|kept| kept.kind() == RunKind::Apply);
        let found = read(&applies.collect::<Vec<_>>());

        let no_name = |no_later: NoLaterName| RecordError::NoName {
            path: dir.record_path(&no_later.newest),
        };
        let mut name = RunName::after(kept.last(), now, kind).map_err(no_name)?;
        let file = loop {
            match dir.create_record(&name) {
                Ok(file) => break file,
                // A file stands under the name that is listed as no
                // record of this directory's: one made since the listing.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    name = name.later(kind).map_err(no_name)?;
                }
                Err(source) => {
                    return Err(RecordError::Create {
                        path: dir.record_path(&name),
                        source,
                    });
                }
            }
        };
        let record = dir.record_path(&name);
        // The record is this run's from here to the end of its process.
        // Nothing else has opened a file made under the begin lock, so the
        // lock is free.
        if let Err(refused) = try_run_lock(&file, true) {
            let source = match refused {
                TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
                TryLockError::Error(source) => source,
            };
            let _ = dir.remove_record(&name);
            return Err(RecordError::Lock {
                path: record,
                source,
            });
        }
        // The record's name is on the disk before its first line, so a
        // machine that goes down mid-run leaves the record of that run.
        if let Err(source) = dir.sync() {
            let _ = dir.remove_record(&name);
            return Err(RecordError::SyncDir {
                dir: dir.path().to_owned(),
                source,
            });
        }
        let file = File::from_std(file);
        info!(run = %name, record = %record.display(), "keeping the run's record");

        // One more than those listed is kept now: this run's own.
        let beyond = (of_kind.len() + 1).saturating_sub(keep).min(of_kind.len());
        for oldest in &of_kind[..beyond] {
            let dropped = match dir.in_flight(oldest) {
                Ok(true) => {
                    debug!(run = %oldest, "kept the record of an older run, which is in flight");
                    continue;
                }
                Ok(false) => dir.remove_record(oldest),
                Err(source) => Err(source),
            };
            match dropped {
                Ok(()) => debug!(run = %oldest, "dropped the record of an older run"),
                // It was taken away by hand meanwhile.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(source) => {
                    // The refusal is the drop's, whatever becomes of this.
                    let _ = dir.remove_record(&name);
                    return Err(RecordError::Drop {
                        path: dir.record_path(oldest),
                        source,
                    });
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
            found,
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

    /// Write `line`, the run's final event, as [`Record::write_line`]
    /// does, then sync the record to the disk, so a run that said how it
    /// ended keeps that through a machine that goes down after. A sync
    /// that fails ends the record as a write that fails does.
    ///
    /// No line before the final one is synced as it is written: a machine
    /// that goes down mid-run can lose the last lines of the run in flight.
    pub(crate) async fn write_final_line(&mut self, line: &[u8]) -> Result<(), RecordError> {
        self.write_line(line).await?;
        self.file.sync_all().await.map_err(|source| {
            self.failed = true;
            RecordError::Sync {
                path: self.path.clone(),
                source,
            }
        })
    }

    /// The record of a run, kept in `file` and named `path`, for a test to
    /// write through to a file of its own.
    #[cfg(all(test, unix))]
    pub(crate) fn in_file(path: PathBuf, file: std::os::fd::OwnedFd) -> Self {
        Record {
            path,
            file: File::from_std(file.into()),
            failed: false,
        }
    }

    /// The error a pipe refuses a sync with on `os`, for a test whose
    /// record is a pipe: its stand-in for a disk that refuses to keep what
    /// was written.
    ///
    /// Linux: `EINVAL`, fsync(2)'s for what cannot be synced. macOS:
    /// `EBADF`, as a run on macOS 26.6.2 gave it. std syncs there by
    /// `fcntl` with `F_FULLFSYNC` (`File::fsync` in
    /// `library/std/src/sys/fs/unix.rs`, read in the source of the nightly
    /// of 2026-11-24 and not in the pinned release's).
    #[cfg(all(test, unix))]
    pub(crate) fn a_pipe_refuses_a_sync_with(os: lusid_system::OsKind) -> i32 {
        match os {
            lusid_system::OsKind::Linux => libc::EINVAL,
            lusid_system::OsKind::Macos => libc::EBADF,
            lusid_system::OsKind::Windows => {
                panic!("lusid has no Windows case of the error a pipe refuses a sync with")
            }
        }
    }
}

/// Try for the lock that says a run is in flight, on `record`: the run's
/// own where `whole`, which nothing shares, and else a reader's, which
/// is refused only while a run holds its own. Unix's case: `flock`'s
/// lock, which stops no read.
#[cfg(unix)]
fn try_run_lock(record: &std::fs::File, whole: bool) -> Result<(), TryLockError> {
    match whole {
        true => record.try_lock(),
        false => record.try_lock_shared(),
    }
}

/// Where a run's lock lies in its record on Windows: the last byte that
/// Rust's own lock of a whole file holds, which no line is ever written
/// to.
///
/// A lock there stops every other handle's read of the bytes it holds,
/// and Rust's `File::lock` holds them all, so a follower could read
/// nothing of a run in flight. Read on Windows 11 26H2 on 2026-12-23:
/// under `File::try_lock` another process's read of the file failed with
/// the system's error 33, and under a lock on this byte alone it read
/// each line as it was written, while its own try for the byte was
/// refused. The lock of a process that was ended was free once the
/// process had been waited on.
#[cfg(windows)]
const RUN_LOCK_AT: u64 = u64::MAX - 1;

/// Windows's case: a lock on the one byte at [`RUN_LOCK_AT`].
#[cfg(windows)]
fn try_run_lock(record: &std::fs::File, whole: bool) -> Result<(), TryLockError> {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::{
        Foundation::{ERROR_LOCK_VIOLATION, HANDLE},
        Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx},
        System::IO::OVERLAPPED,
    };

    // SAFETY: the type is plain numbers and a handle, for which all
    // zeroes is a value.
    let mut at: OVERLAPPED = unsafe { std::mem::zeroed() };
    at.Anonymous.Anonymous.Offset = RUN_LOCK_AT as u32;
    at.Anonymous.Anonymous.OffsetHigh = (RUN_LOCK_AT >> 32) as u32;
    let kind = match whole {
        true => LOCKFILE_EXCLUSIVE_LOCK,
        false => 0,
    };
    // SAFETY: the handle is open for as long as `record` is borrowed,
    // and `at` lives through the call, which does not wait: the file
    // was not opened for overlapped work, and the call is told to fail
    // at once.
    let taken = unsafe {
        LockFileEx(
            record.as_raw_handle() as HANDLE,
            kind | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut at,
        )
    };
    if taken != 0 {
        return Ok(());
    }
    let refused = io::Error::last_os_error();
    // As Rust's own `File::try_lock` reads it
    // (`library/std/src/sys/fs/windows.rs`).
    if refused.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
        Err(TryLockError::WouldBlock)
    } else {
        Err(TryLockError::Error(refused))
    }
}

/// Hold `record` as its run does, for a test that stands in for a run in
/// flight. The record is opened to read or to write: Windows locks no
/// file opened to append alone.
#[cfg(test)]
pub(crate) fn hold_as_its_run(record: &std::fs::File) {
    try_run_lock(record, true).expect("take the run's lock on its record");
}

/// Whether a run holds its lock on `record`, which was opened to ask.
fn locked_by_its_run(record: &std::fs::File) -> io::Result<bool> {
    // A reader's lock is refused only where the run holds its own, and
    // is given back as `record` closes.
    match try_run_lock(record, false) {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(source)) => Err(source),
    }
}

/// Hold that `found`, which was read of what stands or stood at `dir`, is
/// a directory of this user's with no bit for its group or for others.
#[cfg(unix)]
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
/// A check of what stands at a path says nothing of a later open by that
/// path, which may reach another directory: a user who can write a
/// directory above this one can move it away and put their own in its
/// place. What is opened through a `Held` is in the directory that was
/// checked, whatever has become of its path since.
///
/// One start holds one. A run makes it ([`Held::make`]), begins its record
/// through it ([`Record::begin`]) and makes its road through it
/// ([`Road`](crate::answers::Road)). A reading worker opens it
/// ([`Held::open`]), and lists, locks, reads, follows and attaches through
/// it ([`attach`](crate::answers::attach)). Neither opens a file of the
/// directory by a path.
///
/// Windows opens nothing through a directory's handle, so there a file
/// of the directory is opened by a path: the one the system gives for the
/// open handle itself, which holds no link, and never the one the
/// directory was opened by, where a junction above it may come to lead
/// elsewhere. The handle is what holds that path to the directory that
/// was checked: it is opened to share no delete, and while it is open
/// the system refuses to rename or remove the directory and each
/// directory above it. Read on Windows 11 26H2 on 2026-12-23: a rename
/// of the held directory failed with the system's error 32, and a rename
/// of the one above it with 5. A test holds the same of the one above
/// that.
#[derive(Debug)]
pub(crate) struct Held {
    dir: std::fs::File,

    /// The path it was opened by, for a message alone: nothing is opened
    /// by it again.
    path: PathBuf,

    /// Where what was opened lies, as the system names it from the open
    /// handle, with every link on the way to it followed: what Windows's
    /// case opens each file under.
    #[cfg(windows)]
    lies_at: PathBuf,
}

#[cfg(unix)]
impl Held {
    /// Make `dir`, and what is missing above it, for this user alone, and
    /// hold it open: a run's one open of its records' directory. A `dir`
    /// that was there is refused where it is not this user's alone, as
    /// [`Held::open`] says.
    pub(crate) fn make(dir: &Path) -> Result<Self, RecordError> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|source| RecordError::MakeDir {
                dir: dir.to_owned(),
                source,
            })?;
        Self::open(dir)
    }

    /// Open `dir`, and hold that what was opened is a directory of this
    /// user's alone: a record written into any other could be read, or
    /// replaced, by another user, and a record read out of one may be no
    /// record of a run.
    ///
    /// A link at `dir` is not followed, since a link another user put in
    /// the directory's place is theirs: it is refused as no directory of
    /// this user's alone, and so is a file. A `dir` that is not there is
    /// refused as one that cannot be read.
    pub(crate) fn open(dir: &Path) -> Result<Self, RecordError> {
        let unread = |source| RecordError::ReadDir {
            dir: dir.to_owned(),
            source,
        };
        let held = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)
            .map_err(|source| not_a_directory(dir, &source).unwrap_or_else(|| unread(source)))?;
        // Of the open directory (fstat(2)), not of the path.
        let found = held.metadata().map_err(unread)?;
        private(dir, &found)?;
        Ok(Self {
            dir: held,
            path: dir.to_owned(),
        })
    }

    /// A listing of this directory. It takes a descriptor of its own, since
    /// a listing reads a place in the directory: `.` through the one that
    /// is held is that directory.
    pub(crate) fn listing(&self) -> nix::Result<Dir> {
        let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
        Dir::openat(self, ".", flags, Mode::empty())
    }

    /// The names of the records kept in this directory, oldest first. A
    /// file that is not named as a record is not one, and is left as it
    /// is.
    pub(crate) fn kept(&self) -> Result<Vec<RunName>, RecordError> {
        let unread = |source: Errno| RecordError::ReadDir {
            dir: self.path.clone(),
            source: source.into(),
        };
        let mut listing = self.listing().map_err(unread)?;
        let mut kept = Vec::new();
        for entry in listing.iter() {
            let entry = entry.map_err(unread)?;
            let name = entry.file_name().to_str().ok().and_then(run_named);
            kept.extend(name);
        }
        kept.sort();
        Ok(kept)
    }

    /// Create the record of the run `name` in this directory, for this
    /// user alone, and open it to write. Refused where a file stands under
    /// its name.
    fn create_record(&self, name: &RunName) -> io::Result<std::fs::File> {
        let flags = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC;
        let mode = Mode::S_IRUSR | Mode::S_IWUSR;
        Ok(openat(self, record_name(name).as_str(), flags, mode)?.into())
    }

    /// Open the record of the run `name` in this directory, to read.
    pub(crate) fn open_record(&self, name: &RunName) -> io::Result<std::fs::File> {
        let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC;
        Ok(openat(self, record_name(name).as_str(), flags, Mode::empty())?.into())
    }

    /// Remove the record of the run `name` from this directory.
    fn remove_record(&self, name: &RunName) -> io::Result<()> {
        let name = record_name(name);
        Ok(unlinkat(self, name.as_str(), UnlinkatFlags::NoRemoveDir)?)
    }

    /// Open the file of the begin lock in this directory, and make it
    /// where there is none.
    fn open_begin_lock(&self) -> io::Result<std::fs::File> {
        let flags = OFlag::O_RDWR | OFlag::O_CREAT | OFlag::O_CLOEXEC;
        let mode = Mode::S_IRUSR | Mode::S_IWUSR;
        Ok(openat(self, BEGIN_LOCK, flags, mode)?.into())
    }
}

impl Held {
    /// The path this directory was opened by, to name it in a message.
    /// What stands there now may be another, so nothing is opened or
    /// removed by it. One call takes it: a worker for macOS makes its
    /// road's FIFO by it, and holds what it made to this directory
    /// (`fifo_by_path` in `answers.rs`).
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Where the record of the run `name` was when this directory was
    /// opened, to name it in a message.
    pub(crate) fn record_path(&self, name: &RunName) -> PathBuf {
        self.path.join(record_name(name))
    }

    /// Sync this directory to the disk, so the names made in it are kept
    /// through a machine that goes down.
    fn sync(&self) -> io::Result<()> {
        self.dir.sync_all()
    }

    /// Whether the run `name`, whose record is in this directory, is in
    /// flight: its worker holds the record's lock, which it does from the
    /// record's first moment under its name, less the instant
    /// [`Record::begin`] takes it in, to the end of its process. A caller
    /// that must not meet that instant holds the listing's lock
    /// ([`Held::listing_lock`]).
    ///
    /// So `false` is a run that is over: it ended, or was killed. A record
    /// that is not there is no run in flight.
    ///
    /// Three system calls, none of which waits.
    pub(crate) fn in_flight(&self, name: &RunName) -> io::Result<bool> {
        match self.open_record(name) {
            Ok(record) => locked_by_its_run(&record),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(source),
        }
    }

    /// Take the begin lock of this directory as `shared` says, waiting for
    /// whoever holds it against that: a run's begin, which is a few system
    /// calls. It is held until what this returns is dropped. The lock's
    /// file is made where there is none.
    async fn lock_of_begins(&self, shared: bool) -> Result<std::fs::File, RecordError> {
        let taken = match self.open_begin_lock() {
            // The lock may wait on another run's begin, so it is taken off
            // the runtime's own threads.
            Ok(lock) => tokio::task::spawn_blocking(move || {
                if shared {
                    lock.lock_shared()?;
                } else {
                    lock.lock()?;
                }
                Ok(lock)
            })
            .await
            .unwrap_or_else(|join| Err(io::Error::other(join))),
            Err(source) => Err(source),
        };
        taken.map_err(|source| RecordError::BeginLock {
            path: self.path.join(BEGIN_LOCK),
            source,
        })
    }

    /// The lock a run begins under: no other run begins, and no listing
    /// reads, until what this returns is dropped.
    async fn begin_lock(&self) -> Result<std::fs::File, RecordError> {
        self.lock_of_begins(false).await
    }

    /// The lock a listing reads under which runs are in flight: any number
    /// read at once, and no run begins until what this returns is dropped.
    /// So every record the listing finds is its run's from its first
    /// moment. It makes the lock's file where no run has yet, and nothing
    /// else.
    pub(crate) async fn listing_lock(&self) -> Result<std::fs::File, RecordError> {
        self.lock_of_begins(true).await
    }
}

#[cfg(unix)]
impl AsFd for Held {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.dir.as_fd()
    }
}

/// The refusal of what stands at `dir`, where the open of it as a directory
/// failed with `refused` because it is a link or no directory. What stands
/// there is read for the message alone, and is refused whatever it reads
/// as. `None` for any other failure, and where nothing that explains it
/// stands there now.
#[cfg(unix)]
fn not_a_directory(dir: &Path, refused: &io::Error) -> Option<RecordError> {
    let raw = refused.raw_os_error()?;
    if raw != libc::ELOOP && raw != libc::ENOTDIR {
        return None;
    }
    // The link itself is read, not what it leads to.
    let found = std::fs::symlink_metadata(dir).ok()?;
    private(dir, &found).err()
}

/// What Windows opens a directory itself with: `FILE_FLAG_BACKUP_SEMANTICS`,
/// without which a directory is not opened, and
/// `FILE_FLAG_OPEN_REPARSE_POINT`, which opens a link itself and never
/// what it leads to (`CreateFileW`'s page).
#[cfg(windows)]
pub(crate) const OPENS_THE_DIRECTORY_ITSELF: u32 = {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
};

/// The sharing a held directory is opened with: reading and writing, and
/// no delete. [`Held`] says what that holds.
#[cfg(windows)]
pub(crate) const SHARES_NO_DELETE: u32 = {
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    FILE_SHARE_READ | FILE_SHARE_WRITE
};

/// Windows's case. Nothing is opened through a directory's handle
/// there, so each file is opened under the path the system gives for
/// the handle, which the handle holds to the directory that was checked
/// ([`Held`]).
#[cfg(windows)]
impl Held {
    /// Make `dir`, and what is missing above it, and hold it open: a
    /// run's one open of its records' directory. A new directory takes
    /// its list from the one above it, so it is this account's alone
    /// where that one is, as under a user's `%LOCALAPPDATA%`. It is
    /// held to that as any `dir` that was there is, as [`Held::open`]
    /// says.
    pub(crate) fn make(dir: &Path) -> Result<Self, RecordError> {
        std::fs::create_dir_all(dir).map_err(|source| RecordError::MakeDir {
            dir: dir.to_owned(),
            source,
        })?;
        Self::open(dir)
    }

    /// Open `dir`, and hold that what was opened is a directory of this
    /// account's alone, by its owner and its access list
    /// ([`alone`](crate::alone::alone)): a record written into any other
    /// could be read, or replaced, by another account, and a record
    /// read out of one may be no record of a run.
    ///
    /// A link at `dir`, a junction or a symbolic link, is opened itself
    /// and refused: any account can make a junction, and whoever made
    /// it says where it leads. So is a file. A `dir` that is not there
    /// is refused as one that cannot be read.
    ///
    /// It is opened to write as well as to read, which a sync of it
    /// needs: read on Windows 11 26H2, a directory opened to read alone
    /// refused the sync with the system's error 5.
    pub(crate) fn open(dir: &Path) -> Result<Self, RecordError> {
        use std::os::windows::fs::OpenOptionsExt;

        let unread = |source| RecordError::ReadDir {
            dir: dir.to_owned(),
            source,
        };
        let not_alone = |why| RecordError::NotAlone {
            dir: dir.to_owned(),
            why,
        };
        let held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(SHARES_NO_DELETE)
            .custom_flags(OPENS_THE_DIRECTORY_ITSELF)
            .open(dir)
            .map_err(unread)?;
        // Each of the open handle, not of the path.
        let found = held.metadata().map_err(unread)?;
        if found.file_type().is_symlink() {
            return Err(not_alone(NotAlone::ALink));
        }
        if !found.is_dir() {
            return Err(not_alone(NotAlone::NotADirectory));
        }
        let security = crate::alone::security_of(&held).map_err(unread)?;
        let account = crate::alone::this_account().map_err(|source| RecordError::Account {
            dir: dir.to_owned(),
            source,
        })?;
        crate::alone::alone(&security, &account).map_err(not_alone)?;
        let lies_at = crate::alone::lies_at(&held).map_err(unread)?;
        Ok(Self {
            dir: held,
            path: dir.to_owned(),
            lies_at,
        })
    }

    /// The names of the records kept in this directory, oldest first. A
    /// file that is not named as a record is not one, and is left as it
    /// is.
    pub(crate) fn kept(&self) -> Result<Vec<RunName>, RecordError> {
        let unread = |source| RecordError::ReadDir {
            dir: self.path.clone(),
            source,
        };
        let mut kept = Vec::new();
        for entry in std::fs::read_dir(&self.lies_at).map_err(unread)? {
            let name = entry.map_err(unread)?.file_name();
            kept.extend(name.to_str().and_then(run_named));
        }
        kept.sort();
        Ok(kept)
    }

    /// Create the record of the run `name` in this directory, which
    /// hands it its list, and open it to write. Refused where a file
    /// stands under its name.
    fn create_record(&self, name: &RunName) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.lies_at.join(record_name(name)))
    }

    /// Open the record of the run `name` in this directory, to read. It
    /// is opened to write as well, and nothing writes through it: a
    /// follow syncs the record before it hands a final event on, and
    /// Windows syncs only through a handle that may write. Read on
    /// Windows 11 26H2: a sync through a handle opened to read alone
    /// failed with the system's error 5.
    pub(crate) fn open_record(&self, name: &RunName) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.lies_at.join(record_name(name)))
    }

    /// Remove the record of the run `name` from this directory.
    fn remove_record(&self, name: &RunName) -> io::Result<()> {
        std::fs::remove_file(self.lies_at.join(record_name(name)))
    }

    /// Open the file of the begin lock in this directory, and make it
    /// where there is none.
    fn open_begin_lock(&self) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.lies_at.join(BEGIN_LOCK))
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    pub(super) fn at(text: &str) -> Timestamp {
        text.parse().expect("the test's time is one")
    }

    /// Begin a run as a worker does: make sure of `dir` and hold it open,
    /// then begin the run's record through what is held.
    pub(super) async fn begin(
        dir: &Path,
        kind: RunKind,
        now: Timestamp,
        keep: usize,
    ) -> Result<(RunName, Record), RecordError> {
        let (name, record, ()) = Record::begin(&Held::make(dir)?, kind, now, keep, |_| ()).await?;
        Ok((name, record))
    }

    /// Where the record of the run `name` stands in `dir`, for a test to
    /// look at it or to put something in its place.
    pub(super) fn record_path(dir: &Path, name: &RunName) -> PathBuf {
        dir.join(record_name(name))
    }

    /// Whether the run `name` is in flight, as a start that opens `dir`
    /// now reads it.
    pub(super) fn in_flight(dir: &Path, name: &RunName) -> bool {
        Held::open(dir).unwrap().in_flight(name).unwrap()
    }

    /// The names of the files in `dir`, in order, but the begin lock,
    /// which the first run to begin there leaves.
    pub(super) fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read the records' directory")
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != BEGIN_LOCK)
            .collect();
        names.sort();
        names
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
        record.file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .await
            .unwrap();
        let refusal = record.write_line(b"{\"seq\":1}\n").await.unwrap_err();

        assert!(
            matches!(&refusal, RecordError::Ended { path: named } if named == &path),
            "{refusal:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }

    #[tokio::test]
    async fn two_runs_that_begin_in_one_instant_have_two_names_and_two_records() {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43.123Z");

        let (first, _) = begin(&dir, RunKind::Apply, now, 10).await.unwrap();
        let (second, _) = begin(&dir, RunKind::Preview, now, 10).await.unwrap();
        // A clock that was set back names a run after the newest record
        // all the same.
        let (third, _) = begin(&dir, RunKind::Apply, at("2020-01-01T00:00:00Z"), 10)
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
        let (apply, _) = begin(&dir, RunKind::Apply, now, 2).await.unwrap();
        std::fs::write(dir.join("notes.txt"), "not a record").unwrap();

        // Three previews, where two of a kind are kept.
        let mut previews = Vec::new();
        for _ in 0..3 {
            let (name, _) = begin(&dir, RunKind::Preview, now, 2).await.unwrap();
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
        let (held, in_flight_run) = begin(&dir, RunKind::Preview, now, 1).await.unwrap();
        assert!(in_flight(&dir, &held));

        let (second, _) = begin(&dir, RunKind::Preview, now, 1).await.unwrap();

        // The held run's record is beyond the one kept, and is left.
        assert_eq!(
            files_in(&dir),
            [format!("{held}.jsonl"), format!("{second}.jsonl")]
        );

        // Once the run is over its record is one more beyond the count.
        drop(in_flight_run);
        assert!(!in_flight(&dir, &held));
        let (third, _) = begin(&dir, RunKind::Preview, now, 1).await.unwrap();

        assert_eq!(files_in(&dir), [format!("{third}.jsonl")]);
    }

    #[tokio::test]
    async fn an_apply_does_not_begin_while_an_apply_is_in_flight_and_a_preview_and_a_parse_do() {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");
        let (first, in_flight_run) = begin(&dir, RunKind::Apply, now, 10).await.unwrap();
        let first_record = record_path(&dir, &first);

        let refusal = begin(&dir, RunKind::Apply, now, 10).await.unwrap_err();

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
        let (preview, _) = begin(&dir, RunKind::Preview, now, 10).await.unwrap();
        let (parse, _) = begin(&dir, RunKind::Parse, now, 10).await.unwrap();

        // Once the first is over, an apply begins.
        drop(in_flight_run);
        let (second, _) = begin(&dir, RunKind::Apply, now, 10).await.unwrap();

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
        let dir = scratch.path().join("runs");
        drop(Held::make(&dir).unwrap());
        // A record a killed run left: a file, with no lock on it.
        let left: RunName = "20261206-023643-000-apply".parse().unwrap();
        std::fs::write(record_path(&dir, &left), "").unwrap();
        let none: RunName = "20261206-023643-001-apply".parse().unwrap();

        assert!(!in_flight(&dir, &left));
        assert!(!in_flight(&dir, &none));
    }
}

// Rests on a directory that is one user's alone by its owner and mode, or
// on one moved away while it is held open, each test here: Unix's case. A
// test that needs neither goes in `tests`, which every system builds.
#[cfg(all(test, unix))]
mod unix_tests {
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::tests::{at, begin, files_in, in_flight, record_path};
    use super::*;

    /// Make `dir`, with no bit for group or other.
    fn private_dir(dir: &Path) {
        std::fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
    }

    /// What is held is checked as it was opened: a directory of this
    /// user's alone is held. One a group may read, a link to a private
    /// directory and a file are each refused as no directory of this
    /// user's alone, and nothing at all as a directory that cannot be read.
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
        for dir in [linked, file] {
            let refusal = Held::open(&dir).unwrap_err();
            assert!(
                matches!(&refusal, RecordError::NotPrivate { dir: named, .. } if *named == dir),
                "{refusal}"
            );
        }
        let missing = scratch.path().join("missing");
        let refusal = Held::open(&missing).unwrap_err();
        assert!(
            matches!(&refusal, RecordError::ReadDir { dir, .. } if *dir == missing),
            "{refusal}"
        );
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
        private_dir(&dir);
        std::fs::write(record_path(&dir, &run), "").unwrap();
        assert!(!in_flight(&dir, &run));
        assert!(held.in_flight(&run).unwrap());

        drop(record);
        assert!(!held.in_flight(&run).unwrap());
        let other = run.later(RunKind::Apply).unwrap();
        assert!(!held.in_flight(&other).unwrap(), "no record, so no run");
    }

    /// Play a user who can write the directory above the records', once a
    /// start has opened `dir`: move the records' directory away, and put
    /// an empty directory at its path, one a check of the path would
    /// pass. Returns where the directory that was opened went.
    fn swapped(scratch: &TempDir, dir: &Path) -> PathBuf {
        let moved = scratch.path().join("moved");
        std::fs::rename(dir, &moved).unwrap();
        private_dir(dir);
        moved
    }

    /// Point 2 of the decision on a run of this machine holds across a
    /// swap: an apply looks for an apply in flight in the directory it
    /// opened, and not in the empty one put at its path since.
    #[tokio::test]
    async fn an_apply_whose_records_directory_is_swapped_for_an_empty_one_once_it_is_opened_is_refused_where_an_apply_is_in_flight_in_the_one_it_opened()
     {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");
        let (first, _in_flight_run) = begin(&dir, RunKind::Apply, now, 10).await.unwrap();

        let held = Held::make(&dir).unwrap();
        let moved = swapped(&scratch, &dir);
        let refusal = Record::begin(&held, RunKind::Apply, now, 10, |_| ())
            .await
            .unwrap_err();

        assert!(
            matches!(&refusal, RecordError::ApplyInFlight { run, .. } if run == &first),
            "{refusal:?}"
        );
        assert_eq!(files_in(&moved), [format!("{first}.jsonl")]);
        assert!(files_in(&dir).is_empty(), "a record was begun at the path");
    }

    /// A run's record is where a reader of the directory it checked
    /// looks: in the directory it opened, with nothing made in the one at
    /// the path, the begin lock among what is not made there.
    #[tokio::test]
    async fn a_run_whose_records_directory_is_swapped_once_it_is_opened_creates_its_record_in_the_one_it_opened_and_nothing_in_the_one_at_the_path()
     {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");
        // Two parses are kept, and the directory holds two: the run drops
        // the oldest.
        let (oldest, _) = begin(&dir, RunKind::Parse, now, 2).await.unwrap();
        let (older, _) = begin(&dir, RunKind::Parse, now, 2).await.unwrap();

        let held = Held::make(&dir).unwrap();
        let moved = swapped(&scratch, &dir);
        // A record under the oldest's name at the path is not the run's
        // to drop.
        std::fs::write(record_path(&dir, &oldest), "theirs").unwrap();
        let (name, _record, ()) = Record::begin(&held, RunKind::Parse, now, 2, |_| ())
            .await
            .unwrap();

        assert_eq!(
            files_in(&moved),
            [format!("{older}.jsonl"), format!("{name}.jsonl")]
        );
        assert!(held.in_flight(&name).unwrap());
        let at_the_path: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(at_the_path, [format!("{oldest}.jsonl")]);
    }

    /// The lock a run begins under is the one in the directory it opened.
    /// One another user holds locked in a directory they put at the path
    /// keeps no run from beginning.
    #[tokio::test]
    async fn a_run_does_not_wait_on_a_begin_lock_that_is_held_in_a_directory_put_at_its_records_path_once_it_opened_its_own()
     {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");

        let held = Held::make(&dir).unwrap();
        swapped(&scratch, &dir);
        let theirs = std::fs::File::create(dir.join(BEGIN_LOCK)).unwrap();
        theirs.lock().unwrap();

        // A begin is a few system calls, so only one that waits on their
        // lock meets this.
        let waits = std::time::Duration::from_secs(60);
        let begun =
            tokio::time::timeout(waits, Record::begin(&held, RunKind::Apply, now, 10, |_| ()))
                .await
                .expect("the run began, and did not wait on their lock");
        assert!(begun.is_ok(), "{begun:?}");
    }

    /// Set the mode of `path` to `bits`.
    fn mode(path: &Path, bits: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
    }

    /// For a test of a read or a write that a mode refuses, which it does
    /// to any user but root.
    fn not_root() {
        assert!(
            !nix::unistd::geteuid().is_root(),
            "a mode refuses nothing to root, so this test runs as another user"
        );
    }

    /// An apply begins only where it can read that no apply is in flight:
    /// the record of an earlier apply that cannot be read refuses it, by
    /// that record's path, and is never taken for a run that is over. Mode
    /// 000 stands in for a read that fails on a real machine, by an I/O
    /// error or a process with no file descriptor left.
    #[tokio::test]
    async fn an_apply_is_refused_where_the_record_of_an_earlier_apply_cannot_be_read_and_names_it()
    {
        not_root();
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");
        // Over: its record is let go as it is begun.
        let (first, _) = begin(&dir, RunKind::Apply, now, 10).await.unwrap();
        let first_record = record_path(&dir, &first);

        // The mode is given back before any assertion, so that the
        // scratch directory can be removed whatever this test finds.
        mode(&first_record, 0o000);
        let begun = begin(&dir, RunKind::Apply, now, 10).await;
        mode(&first_record, 0o600);
        let refusal = begun.map(drop).unwrap_err();

        assert!(
            matches!(
                &refusal,
                RecordError::InFlightUnread { path, source }
                    if path == &first_record && source.kind() == io::ErrorKind::PermissionDenied
            ),
            "{refusal:?}"
        );
        assert_eq!(files_in(&dir), [format!("{first}.jsonl")]);
    }

    /// A record that cannot be created is the run's failure, at once: only
    /// a name taken since the listing is passed over for a later one. A
    /// directory that takes no new file once a run has begun in it, and so
    /// holds the begin lock, stands in for a full filesystem or a quota
    /// that is reached.
    #[tokio::test]
    async fn a_run_whose_record_cannot_be_created_is_refused_with_the_cause_and_tries_no_later_name()
     {
        not_root();
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        // A few milliseconds before the last a name can hold, so that a
        // begin that passed over every name it cannot create runs out of
        // names at once and is refused as `NoName`, and never hangs.
        let now = at("9999-12-30T22:00:00.990Z");
        let (first, _) = begin(&dir, RunKind::Parse, now, 10).await.unwrap();

        // The mode is given back before any assertion, so that the
        // scratch directory can be removed whatever this test finds.
        mode(&dir, 0o500);
        let begun = begin(&dir, RunKind::Apply, now, 10).await;
        mode(&dir, 0o700);
        let refusal = begun.map(drop).unwrap_err();

        assert!(
            matches!(
                &refusal,
                RecordError::Create { path, source }
                    if path == &dir.join("99991230-220000-991-apply.jsonl")
                        && source.kind() == io::ErrorKind::PermissionDenied
            ),
            "{refusal:?}"
        );
        assert_eq!(files_in(&dir), [format!("{first}.jsonl")]);
    }

    #[tokio::test]
    async fn a_run_that_cannot_drop_an_older_record_is_refused_and_leaves_no_record_of_its_own() {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let now = at("2026-12-06T02:36:43Z");
        begin(&dir, RunKind::Parse, now, 1).await.unwrap();
        std::fs::remove_file(dir.join("20261206-023643-000-parse.jsonl")).unwrap();
        // A directory stands where the older record was, which no removal
        // of a file takes away.
        let stuck = dir.join("20261206-023643-000-parse.jsonl");
        std::fs::create_dir(&stuck).unwrap();

        let refusal = begin(&dir, RunKind::Parse, now, 1).await.unwrap_err();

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
        begin(&dir, RunKind::Parse, now, 10).await.unwrap();
        let last = dir.join("99991230-220000-999-apply.jsonl");
        std::fs::write(&last, "").unwrap();

        for kind in RunKind::ALL {
            let refusal = begin(&dir, kind, now, 10).await.unwrap_err();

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

    /// A pipe takes a write and refuses a sync
    /// ([`Record::a_pipe_refuses_a_sync_with`]), so it stands in for a
    /// disk that refuses to keep what was written.
    #[tokio::test]
    async fn a_record_whose_final_line_cannot_be_synced_takes_no_later_line() {
        let (mut reader, writer) = io::pipe().unwrap();
        let path = PathBuf::from("record.jsonl");
        let mut record = Record::in_file(path.clone(), writer.into());
        let refused = Record::a_pipe_refuses_a_sync_with(lusid_system::OsKind::BUILT_FOR);

        let refusal = record.write_final_line(b"{\"seq\":0}\n").await.unwrap_err();
        assert!(
            matches!(
                &refusal,
                RecordError::Sync { path: named, source }
                    if named == &path && source.raw_os_error() == Some(refused)
            ),
            "{refusal:?}"
        );
        let refusal = record.write_line(b"{\"seq\":1}\n").await.unwrap_err();
        assert!(
            matches!(&refusal, RecordError::Ended { path: named } if named == &path),
            "{refusal:?}"
        );

        drop(record);
        let mut written = String::new();
        io::Read::read_to_string(&mut reader, &mut written).unwrap();
        assert_eq!(
            written, "{\"seq\":0}\n",
            "the final line is written before the sync"
        );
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
            let refusal = begin(dir, RunKind::Apply, now, 10).await.unwrap_err();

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

// Rests on a directory's access list, on a junction, and on a directory
// that is held open against a rename, each test here: Windows's case.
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

    /// What is held is checked as it was opened: a directory of this
    /// account's alone is held. One whose list lets another account
    /// write, a junction to a directory of this account's alone and a
    /// file are each refused by name, and nothing at all as a directory
    /// that cannot be read.
    #[test]
    fn a_directory_is_held_only_where_what_was_opened_is_this_account_s_alone_and_no_link() {
        let scratch = TempDir::new().unwrap();
        let own = scratch.path().join("own");
        std::fs::create_dir(&own).unwrap();
        assert_eq!(Held::open(&own).unwrap().path(), own);

        // Every user of the machine may write it, and what is made in it.
        let shared = scratch.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        let grant = format!("*{USERS}:(OI)(CI)M");
        ran("icacls", &[shared.to_str().unwrap(), "/grant", &grant]);
        let refusal = Held::open(&shared).unwrap_err();
        assert!(
            matches!(
                &refusal,
                RecordError::NotAlone { dir, why: NotAlone::Allows { allowed, .. } }
                    if *dir == shared && allowed == USERS
            ),
            "{refusal:?}"
        );
        let said = refusal.to_string();
        assert!(
            said.contains(USERS) && said.contains(shared.to_str().unwrap()),
            "{said}"
        );

        // A junction, which any account can make, to a directory that
        // would be held.
        let linked = scratch.path().join("linked");
        let made = ["/c", "mklink", "/J", linked.to_str().unwrap()];
        ran("cmd", &[&made[..], &[own.to_str().unwrap()]].concat());
        let refusal = Held::open(&linked).unwrap_err();
        assert!(
            matches!(
                &refusal,
                RecordError::NotAlone { dir, why: NotAlone::ALink } if *dir == linked
            ),
            "{refusal:?}"
        );
        assert!(refusal.to_string().contains("is a link"), "{refusal}");

        let file = scratch.path().join("file");
        std::fs::write(&file, "").unwrap();
        let refusal = Held::open(&file).unwrap_err();
        assert!(
            matches!(
                &refusal,
                RecordError::NotAlone { dir, why: NotAlone::NotADirectory } if *dir == file
            ),
            "{refusal:?}"
        );

        let missing = scratch.path().join("missing");
        let refusal = Held::open(&missing).unwrap_err();
        assert!(
            matches!(&refusal, RecordError::ReadDir { dir, .. } if *dir == missing),
            "{refusal:?}"
        );
    }

    /// What holds a path to the directory that was checked: while the
    /// directory is held, neither it nor a directory above it is moved
    /// away or removed, so nothing else comes to stand at its path.
    #[test]
    fn a_held_directory_and_each_directory_above_it_are_not_moved_away_or_removed_while_it_is_held()
    {
        let scratch = TempDir::new().unwrap();
        let top = scratch.path().join("top");
        let above = top.join("above");
        let dir = above.join("runs");
        let held = Held::make(&dir).unwrap();

        std::fs::rename(&dir, above.join("moved")).unwrap_err();
        std::fs::rename(&above, top.join("moved")).unwrap_err();
        std::fs::rename(&top, scratch.path().join("moved")).unwrap_err();
        std::fs::remove_dir(&dir).unwrap_err();
        assert!(dir.is_dir());

        drop(held);
        std::fs::rename(&top, scratch.path().join("moved")).unwrap();
    }

    /// Where a start opens its files: under the path the system gives
    /// for the directory it opened, which holds no link, whatever path it
    /// was opened by.
    ///
    /// No test here opens a directory through a junction above it and
    /// then points the junction elsewhere. A standard user's session on
    /// the Windows 11 machine these were written on passes through no
    /// junction a standard user made: every program there, this one
    /// among them, is refused with the system's error 448, "the path
    /// cannot be traversed because it contains an untrusted mount
    /// point".
    #[tokio::test]
    async fn a_held_directory_opens_its_files_under_the_path_the_system_gives_for_what_was_opened()
    {
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        // Opened by another spelling of its path than the system's own.
        let spelled = scratch.path().join("above").join("..").join("runs");
        std::fs::create_dir_all(scratch.path().join("above")).unwrap();
        let held = Held::make(&dir).and_then(|_| Held::open(&spelled)).unwrap();

        assert_eq!(held.path(), spelled);
        assert_eq!(held.lies_at, std::fs::canonicalize(&dir).unwrap());

        let now = "2026-12-06T02:36:43Z".parse().unwrap();
        let (name, _record, ()) = Record::begin(&held, RunKind::Parse, now, 10, |_| ())
            .await
            .unwrap();
        assert!(dir.join(format!("{name}.jsonl")).is_file());
        assert_eq!(held.kept().unwrap(), [name]);
    }
}
