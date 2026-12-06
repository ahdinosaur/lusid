//! The worker's reading mode: it reads the records this machine keeps of
//! its runs, as the user it runs as, and writes what it read on stdout. It
//! reads and runs no plan, so it is no run and keeps no record of its own.
//! See the crate README, "The record".

use std::{
    io::{self, SeekFrom},
    path::{Path, PathBuf},
};

use thiserror::Error;
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt, BufReader},
};

use lusid_apply_stdio::{AppUpdate, Ended, ListedRun, RunName, Runs, StreamError, StreamReader};
use lusid_ctx::{Paths, PathsError};

use crate::record::{
    RecordError, held_private, in_flight, kept_in, listing_lock, record_path, records_dir,
};

/// What the worker reads of the records, in place of running a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// Every run a record is kept of, newest first, as one JSON document on
    /// one line: a [`Runs`].
    List,

    /// The record of one run, as its lines were written, as far as its
    /// last whole line.
    ///
    /// The run is named by a [`RunName`], which a text is only by the form
    /// the worker itself gives a run. So no text that holds a `/` or a `..`
    /// gets as far as a path.
    Show(RunName),
}

/// Why the records could not be read.
#[derive(Error, Debug)]
pub enum ReadError {
    /// This user's state directory, which the records are kept under,
    /// cannot be read from the environment. The cause names the variable.
    #[error("the directory of the records cannot be found: {0}")]
    Paths(#[source] PathsError),

    /// The records' directory is there and cannot be listed, or is not
    /// this user's alone, which a run refuses to write its record into
    /// too. The cause names the directory, and says what to do with it.
    #[error("the records cannot be read: {0}")]
    Records(#[source] RecordError),

    /// The machine keeps no record of the run: none was kept under that
    /// name by this user, or a later run of its kind has dropped it.
    #[error("no record of the run {run} is kept in {}", dir.display())]
    NoRecord {
        /// The run that was asked for.
        run: RunName,
        /// The records' directory.
        dir: PathBuf,
    },

    /// A record is there and cannot be read.
    #[error("the record {} cannot be read: {source}", path.display())]
    Read {
        /// The record's file.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The listing could not be written as JSON.
    #[error("the listing of the runs cannot be written as JSON: {0}")]
    Json(#[source] serde_json::Error),

    /// What was read could not be written to stdout, as when its reader
    /// has gone.
    #[error("failed to write to stdout: {0}")]
    WriteStdout(#[source] io::Error),
}

/// Read the records of this machine's runs as `read` says, and write what
/// was read on stdout.
pub async fn read_records(read: Read) -> Result<(), ReadError> {
    let dir = records_dir(&Paths::create().map_err(ReadError::Paths)?);
    let mut stdout = tokio::io::stdout();
    match read {
        Read::List => {
            let mut line = serde_json::to_vec(&list(&dir).await?).map_err(ReadError::Json)?;
            line.push(b'\n');
            stdout
                .write_all(&line)
                .await
                .map_err(ReadError::WriteStdout)?;
        }
        Read::Show(run) => show(&dir, &run, &mut stdout).await?,
    }
    stdout.flush().await.map_err(ReadError::WriteStdout)
}

/// Whether the records' directory `dir` is there to read. One that is
/// there and is not this user's alone is refused, as a run refuses to
/// write its record into it: what it holds may be another user's doing.
async fn is_there(dir: &Path) -> Result<bool, ReadError> {
    match held_private(dir).await {
        Ok(()) => Ok(true),
        Err(RecordError::ReadDir { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            Ok(false)
        }
        Err(error) => Err(ReadError::Records(error)),
    }
}

/// The runs a record is kept of in `dir`, newest first. A directory that is
/// not there holds none: no run has been on this machine as this user.
async fn list(dir: &Path) -> Result<Runs, ReadError> {
    if !is_there(dir).await? {
        return Ok(Runs { runs: Vec::new() });
    }
    // No run begins while the records are listed, so each record is its
    // run's from its first line: one that no worker holds is a run that is
    // over.
    let _no_run_begins = listing_lock(dir).await.map_err(ReadError::Records)?;
    let mut kept = kept_in(dir).await.map_err(ReadError::Records)?;
    kept.reverse();

    let mut runs = Vec::with_capacity(kept.len());
    for run in kept {
        let path = record_path(dir, &run);
        match listed(&path, run).await {
            Ok(listed) => runs.push(listed),
            // It was taken away by hand meanwhile: no run begins, and so
            // none drops a record, while the listing holds its lock.
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(ReadError::Read { path, source }),
        }
    }
    Ok(Runs { runs })
}

/// What the record at `path` says of the run `run`, from three of its
/// lines: the first says when the run began, the second what the run is,
/// and the last whole one how it ended, where it is the final event. A run
/// with no final event is in flight where its worker holds the record.
///
/// Whether the worker holds it is read before the lines are: a worker
/// writes its final event before it lets go, so a run that is seen let go
/// has written every line it will.
///
/// A record's last line can be torn, by a run that was killed or one whose
/// record could not be written, so only the lines that end in a newline
/// are read. A line that does not read as the stream of this version makes
/// the whole record `unread`, with why.
async fn listed(path: &Path, run: RunName) -> io::Result<ListedRun> {
    let held = in_flight(path)?;
    let mut file = File::open(path).await?;
    let len = file.metadata().await?.len();
    let whole = whole_lines_end(&mut file, len).await?;
    let last = last_whole_line(&mut file, whole).await?;

    file.seek(SeekFrom::Start(0)).await?;
    let mut head = BufReader::new(file.take(whole));
    let mut first = Vec::new();
    head.read_until(b'\n', &mut first).await?;
    let mut second = Vec::new();
    head.read_until(b'\n', &mut second).await?;

    let read = || -> Result<ListedRun, StreamError> {
        let mut reader = StreamReader::new();
        let began = reader.read(&first)?.map(|line| line.at);
        let started = match reader.read(&second)?.map(|line| line.event) {
            Some(AppUpdate::RunStarted(start)) => Some(start),
            _ => None,
        };
        let ended = match reader.read(&last)? {
            Some(line) => match line.event {
                AppUpdate::RunEnded(ending) => Some(Ended {
                    at: line.at,
                    ending,
                }),
                _ => None,
            },
            None => None,
        };
        Ok(ListedRun {
            run: run.clone(),
            began,
            started,
            in_flight: held && ended.is_none(),
            ended,
            unread: None,
        })
    };
    Ok(read().unwrap_or_else(|refusal| ListedRun {
        run: run.clone(),
        began: None,
        started: None,
        ended: None,
        in_flight: held,
        unread: Some(refusal.to_string()),
    }))
}

/// Write the record of `run` in `dir` to `out`, as its lines were written,
/// as far as its last whole line: a run in flight may be part way through
/// its next, and a run that was killed may have torn its last.
async fn show(
    dir: &Path,
    run: &RunName,
    out: &mut (impl AsyncWrite + Unpin),
) -> Result<(), ReadError> {
    let path = record_path(dir, run);
    let unread = |source| ReadError::Read {
        path: path.clone(),
        source,
    };
    let no_record = || ReadError::NoRecord {
        run: run.clone(),
        dir: dir.to_owned(),
    };
    if !is_there(dir).await? {
        return Err(no_record());
    }
    let mut file = match File::open(&path).await {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Err(no_record()),
        Err(source) => return Err(unread(source)),
    };
    let len = file.metadata().await.map_err(unread)?.len();
    let whole = whole_lines_end(&mut file, len).await.map_err(unread)?;
    file.seek(SeekFrom::Start(0)).await.map_err(unread)?;

    // Copied by hand, so that a record that cannot be read is told from a
    // stdout that cannot be written.
    let mut lines = file.take(whole);
    let mut chunk = vec![0; SCAN_CHUNK];
    loop {
        let read = lines.read(&mut chunk).await.map_err(unread)?;
        if read == 0 {
            return Ok(());
        }
        out.write_all(&chunk[..read])
            .await
            .map_err(ReadError::WriteStdout)?;
    }
}

/// How many bytes of a record are read at a time.
const SCAN_CHUNK: usize = 64 * 1024;

/// Where the last newline of the first `before` bytes of `file` is, or
/// `None` where they hold none. Reads back from `before`, so the cost is
/// that of the last line, whatever the record's length.
async fn last_newline_before(file: &mut File, before: u64) -> io::Result<Option<u64>> {
    let mut chunk = vec![0; SCAN_CHUNK];
    let mut end = before;
    while end > 0 {
        let start = end.saturating_sub(SCAN_CHUNK as u64);
        let part = &mut chunk[..(end - start) as usize];
        file.seek(SeekFrom::Start(start)).await?;
        file.read_exact(part).await?;
        if let Some(at) = part.iter().rposition(|byte| *byte == b'\n') {
            return Ok(Some(start + at as u64));
        }
        end = start;
    }
    Ok(None)
}

/// How many bytes the whole lines of the first `len` bytes of `file` take:
/// as far as its last newline, and 0 where it holds none.
async fn whole_lines_end(file: &mut File, len: u64) -> io::Result<u64> {
    Ok(last_newline_before(file, len)
        .await?
        .map_or(0, |newline| newline + 1))
}

/// The last line of the first `whole` bytes of `file`, which end in a
/// newline or are none: the line with its newline, or nothing.
async fn last_whole_line(file: &mut File, whole: u64) -> io::Result<Vec<u8>> {
    let Some(newline) = whole.checked_sub(1) else {
        return Ok(Vec::new());
    };
    let start = last_newline_before(file, newline)
        .await?
        .map_or(0, |before| before + 1);
    let mut line = vec![0; (whole - start) as usize];
    file.seek(SeekFrom::Start(start)).await?;
    file.read_exact(&mut line).await?;
    Ok(line)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use lusid_apply_stdio::{RunEnding, RunKind, RunStart, STREAM_VERSION};

    use super::*;

    const RUN: &str = "20261206-023643-123-apply";

    fn name(text: &str) -> RunName {
        text.parse().expect("the test's name is one")
    }

    fn version_line(version: u32) -> String {
        format!(
            "{{\"seq\":0,\"at\":\"2026-12-06T02:36:43.123Z\",\"event\":{{\"StreamVersion\":{{\"version\":{version}}}}}}}\n"
        )
    }

    fn started_line(run: &str) -> String {
        format!(
            "{{\"seq\":1,\"at\":\"2026-12-06T02:36:43.124Z\",\"event\":{{\"RunStarted\":{{\"run\":\"{run}\",\"kind\":\"Apply\",\"plan\":\"plans/web.lusid\",\"selection\":[],\"change_set\":null}}}}}}\n"
        )
    }

    const ENDED_LINE: &str = "{\"seq\":2,\"at\":\"2026-12-06T02:36:44.001Z\",\"event\":{\"RunEnded\":{\"Succeeded\":{\"had_changes\":true}}}}\n";

    /// A records' directory with no record yet: this user's alone, as the
    /// worker makes one.
    fn records() -> TempDir {
        let dir = TempDir::new().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    /// A records' directory that holds `text` as the record of `run`.
    fn kept(run: &str, text: &str) -> TempDir {
        let dir = records();
        std::fs::write(dir.path().join(format!("{run}.jsonl")), text).unwrap();
        dir
    }

    async fn listed_one(text: &str) -> ListedRun {
        let dir = kept(RUN, text);
        let mut listing = list(dir.path()).await.unwrap();
        assert_eq!(listing.runs.len(), 1, "{listing:?}");
        listing.runs.remove(0)
    }

    async fn shown(dir: &Path, run: &str) -> String {
        let mut out = Vec::new();
        show(dir, &name(run), &mut out).await.unwrap();
        String::from_utf8(out).unwrap()
    }

    #[tokio::test]
    async fn a_listing_reads_when_a_run_began_what_it_is_and_how_it_ended_from_three_lines() {
        let middle =
            "{\"seq\":2,\"at\":\"2026-12-06T02:36:43.500Z\",\"event\":{\"ResourcesStart\":{}}}\n";
        let record = format!(
            "{}{}{middle}{ENDED_LINE}",
            version_line(STREAM_VERSION),
            started_line(RUN)
        );

        let run = listed_one(&record).await;

        assert_eq!(
            run,
            ListedRun {
                run: name(RUN),
                began: Some("2026-12-06T02:36:43.123Z".parse().unwrap()),
                started: Some(RunStart::new(
                    name(RUN),
                    "plans/web.lusid".to_owned(),
                    Vec::new()
                )),
                ended: Some(Ended {
                    at: "2026-12-06T02:36:44.001Z".parse().unwrap(),
                    ending: RunEnding::Succeeded { had_changes: true },
                }),
                in_flight: false,
                unread: None,
            }
        );
    }

    #[tokio::test]
    async fn a_record_with_no_final_event_is_a_run_that_has_not_ended_and_a_torn_line_is_not_read()
    {
        let whole = format!("{}{}", version_line(STREAM_VERSION), started_line(RUN));
        // The final event, cut before its newline: the run was killed as
        // it wrote it, so the record does not hold it.
        let torn = format!("{whole}{}", ENDED_LINE.trim_end());
        // A record of one line, and one of none.
        let one = version_line(STREAM_VERSION);

        for record in [&whole, &torn] {
            let run = listed_one(record).await;
            assert!(run.began.is_some() && run.started.is_some(), "{run:?}");
            assert_eq!((run.ended, run.unread), (None, None), "{record:?}");
        }
        let run = listed_one(&one).await;
        assert!(run.began.is_some(), "{run:?}");
        assert_eq!((run.started, run.ended, run.unread), (None, None, None));
        let run = listed_one("").await;
        assert_eq!(
            (run.began, run.started, run.ended, run.unread),
            (None, None, None, None)
        );

        // A shown record ends at its last whole line too.
        let dir = kept(RUN, &torn);
        assert_eq!(shown(dir.path(), RUN).await, whole);
    }

    #[tokio::test]
    async fn a_record_of_another_version_is_listed_by_its_name_as_unread_with_why() {
        let other = STREAM_VERSION + 1;
        let record = format!("{}{}{ENDED_LINE}", version_line(other), started_line(RUN));

        let run = listed_one(&record).await;

        assert_eq!(run.run, name(RUN));
        assert_eq!((run.began, run.started, run.ended), (None, None, None));
        let why = run.unread.expect("the record is unread");
        assert!(
            why.contains(&format!("version {other}"))
                && why.contains(&format!("version {STREAM_VERSION}")),
            "{why}"
        );
    }

    #[tokio::test]
    async fn the_runs_are_listed_newest_first_and_a_file_that_is_no_record_is_not_listed() {
        let dir = records();
        let names = [
            "20261206-023643-123-apply",
            "20261206-023643-124-preview",
            "20261207-000000-000-parse",
        ];
        for run in names {
            std::fs::write(dir.path().join(format!("{run}.jsonl")), "").unwrap();
        }
        std::fs::write(dir.path().join("notes.txt"), "not a record").unwrap();
        std::fs::write(dir.path().join("x.jsonl"), "not a record").unwrap();

        let listing = list(dir.path()).await.unwrap();

        let listed: Vec<String> = listing.runs.iter().map(|run| run.run.to_string()).collect();
        assert_eq!(listed, [names[2], names[1], names[0]]);
        assert_eq!(listing.runs[1].run.kind(), RunKind::Preview);

        // A machine no run has been on holds no directory, and no run.
        let listing = list(&dir.path().join("none")).await.unwrap();
        assert_eq!(listing, Runs { runs: Vec::new() });
    }

    #[tokio::test]
    async fn a_record_longer_than_one_read_is_shown_whole_and_its_last_line_is_found() {
        // A line longer than one read, so the last line's start is found
        // in an earlier one, and the final event after it.
        let output = "x".repeat(SCAN_CHUNK * 2 + 17);
        let long = format!(
            "{{\"seq\":2,\"at\":\"2026-12-06T02:36:43.500Z\",\"event\":{{\"ResourcesStart\":{{}}}},\"pad\":\"{output}\"}}\n"
        );
        let record = format!(
            "{}{}{long}{ENDED_LINE}",
            version_line(STREAM_VERSION),
            started_line(RUN)
        );
        let dir = kept(RUN, &record);

        assert_eq!(shown(dir.path(), RUN).await, record);
        let listing = list(dir.path()).await.unwrap();
        assert!(listing.runs[0].ended.is_some(), "{:?}", listing.runs[0]);

        // The long line as the record's last whole one: it is read whole.
        let record = format!(
            "{}{}{long}",
            version_line(STREAM_VERSION),
            started_line(RUN)
        );
        let dir = kept(RUN, &record);
        let mut file = File::open(dir.path().join(format!("{RUN}.jsonl")))
            .await
            .unwrap();
        let whole = whole_lines_end(&mut file, record.len() as u64)
            .await
            .unwrap();
        assert_eq!(whole, record.len() as u64);
        assert_eq!(
            last_whole_line(&mut file, whole).await.unwrap(),
            long.as_bytes()
        );
    }

    #[tokio::test]
    async fn a_directory_a_run_would_refuse_to_write_its_record_in_is_refused_by_a_read_too() {
        let scratch = TempDir::new().unwrap();
        let record = format!(
            "{}{}{ENDED_LINE}",
            version_line(STREAM_VERSION),
            started_line(RUN)
        );
        // A directory that others can read and write, and a link in the
        // place of one that is this user's alone.
        let open = scratch.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let private = scratch.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        let linked = scratch.path().join("linked");
        std::os::unix::fs::symlink(&private, &linked).unwrap();
        for dir in [&open, &private] {
            std::fs::write(dir.join(format!("{RUN}.jsonl")), &record).unwrap();
        }

        for dir in [&open, &linked] {
            let mut out = Vec::new();
            let refusals = [
                list(dir).await.map(drop).unwrap_err(),
                show(dir, &name(RUN), &mut out).await.unwrap_err(),
            ];

            for refusal in refusals {
                assert!(
                    matches!(
                        &refusal,
                        ReadError::Records(RecordError::NotPrivate { dir: named, .. }) if named == dir
                    ),
                    "{refusal:?}"
                );
                assert!(
                    refusal.to_string().contains(&dir.display().to_string()),
                    "{refusal}"
                );
            }
            assert!(out.is_empty(), "a record was shown");
        }
        // The directory itself, by its own name, is read.
        assert_eq!(shown(&private, RUN).await, record);
    }

    #[tokio::test]
    async fn a_run_with_no_record_is_refused_by_its_name_and_the_directory() {
        let dir = kept(RUN, "");
        let other = name("20261206-023643-999-preview");
        let mut out = Vec::new();

        let refusal = show(dir.path(), &other, &mut out).await.unwrap_err();

        assert!(
            matches!(&refusal, ReadError::NoRecord { run, dir: named } if *run == other && named == dir.path()),
            "{refusal:?}"
        );
        assert!(
            refusal.to_string().contains("20261206-023643-999-preview"),
            "{refusal}"
        );
        assert!(out.is_empty());
    }
}
