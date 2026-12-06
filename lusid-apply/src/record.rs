//! The record of a run: every line of its stream, kept on the machine the
//! run is on, in a file only the user the worker runs as can read. See the
//! crate README, "The record".

use std::{
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use jiff::Timestamp;
use lusid_apply_stdio::{NoLaterName, RunKind, RunName};
use lusid_ctx::Paths;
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

/// The directory the records of this machine's runs are kept in, as the
/// user the worker runs as.
pub(crate) fn records_dir(paths: &Paths) -> PathBuf {
    paths.state_dir().join("runs")
}

/// The file the record of the run `name` is kept in, in `dir`. The path is
/// built from a [`RunName`] alone, never from a text that was not read as
/// one, so it is a file of `dir` itself.
pub(crate) fn record_path(dir: &Path, name: &RunName) -> PathBuf {
    dir.join(format!("{name}{RECORD_SUFFIX}"))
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
    /// - The name is the first that sorts after every record in `dir` and
    ///   that no other run has taken ([`RunName::after`]). The file is
    ///   created under it, and never opened where one is there. Where no
    ///   name sorts after a record's, the run does not begin.
    /// - Then the oldest records of `kind` are dropped, so that `keep` of
    ///   them are left, this one among them. Where one cannot be dropped
    ///   the run does not begin, and its own file is taken away again: a
    ///   run that reads nothing of the plan leaves no empty record.
    pub(crate) async fn begin(
        dir: &Path,
        kind: RunKind,
        now: Timestamp,
        keep: usize,
    ) -> Result<(RunName, Record), RecordError> {
        make_private_dir(dir).await?;
        let kept = kept_in(dir).await?;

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
                // A run that began in the same instant took the name.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    name = name.later(kind).map_err(no_name)?;
                }
                Err(source) => return Err(RecordError::Create { path, source }),
            }
        };
        info!(run = %name, record = %record.display(), "keeping the run's record");

        let of_kind: Vec<&RunName> = kept.iter().filter(|kept| kept.kind() == kind).collect();
        // One more than those listed is kept now: this run's own.
        let beyond = (of_kind.len() + 1).saturating_sub(keep).min(of_kind.len());
        for oldest in &of_kind[..beyond] {
            let path = record_path(dir, oldest);
            match tokio::fs::remove_file(&path).await {
                Ok(()) => debug!(run = %oldest, "dropped the record of an older run"),
                // Another run that began meanwhile dropped it.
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

    /// The names of the files in `dir`, in order.
    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read the records' directory")
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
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
