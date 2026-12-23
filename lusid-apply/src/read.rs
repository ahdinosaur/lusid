//! The worker's reading mode: it reads the records this machine keeps of
//! its runs, as the user it runs as, and writes what it read on stdout. It
//! reads and runs no plan, so it is no run and keeps no record of its own.
//! See the crate README, "The record".

use std::{
    io::{self, SeekFrom},
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, de::IgnoredAny};
use thiserror::Error;
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt, BufReader},
};
use tracing::{debug, info, warn};

use lusid_apply_stdio::{
    AppUpdate, Ended, ListedRun, RunName, Runs, Sequenced, StreamError, StreamReader,
    says_how_a_run_ended,
};
use lusid_ctx::{Paths, PathsError};

use crate::answers;
use crate::gone::{Gone, reader_gone};
use crate::record::{Held, RecordError, records_dir};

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
    Show {
        run: RunName,

        /// The point the lines are written from: the sequence number of
        /// the first, for a reader that has the lines before it. The
        /// record's first line, the version, is written ahead of it
        /// always, so that every reader is given the version of what it
        /// reads. 0 is the record from its start.
        from: u64,

        /// Write a part of the record and no more: of the lines from the
        /// point, the first, and each after it for as long as they are no
        /// more than this many bytes together. Of every other line, only
        /// what its reader says how the run ended from
        /// ([`says_how_a_run_ended`]), and the record's last whole line,
        /// which says how far the record goes. So what such a read writes
        /// is bounded by this, one line and what the run's plan fires,
        /// whatever the record's length. `None` is every line from the
        /// point. It takes no `follow`: a part has an end, and a follow
        /// has none before the run's.
        within: Option<u64>,

        /// Go on once the record's lines are written, with each line the
        /// run writes after them, until the run is over: its final event
        /// is written, or its worker has gone. So the read of a run that
        /// is over is the same with it and without.
        follow: bool,

        /// Whoever started this read is a front end that answers the
        /// run's asks: each line of this start's stdin is passed on to the
        /// run as an answer, for as long as the run is followed and that
        /// stdin is open. It takes `follow`, and a `from` of 0: a front
        /// end that has not read the run from its start has not seen what
        /// a yes would approve, and is not one that answers.
        answers: bool,
    },

    /// Ask the run `run` to stop: write a cancel onto its road, and write
    /// nothing on stdout. The run stops before the next thing it would
    /// start, and ends as aborted. A run that is over is refused by its
    /// name ([`ReadError::RunOver`]).
    Cancel { run: RunName },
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

    /// A follow came to the final event of a run it saw in flight, and the
    /// record cannot be synced to the disk before that line is handed on:
    /// the disk went away, or the file system refuses a sync. The line is
    /// not written, so its reader is not told the run ended.
    #[error("the record {} cannot be synced to the disk before its final event is handed on: {source}", path.display())]
    Sync {
        /// The record's file.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// A follow was asked to start past the final event of a run that has
    /// ended, so it has no line to write and no ending to come to.
    #[error("the run {run} ended at line {ended_at}, and its record holds no line {point}")]
    EndedBeforePoint {
        /// The run that was asked for.
        run: RunName,
        /// The point the follow was to start from.
        point: u64,
        /// The sequence number of the run's final event.
        ended_at: u64,
    },

    /// A cancel was asked of a run that is over: it ended, or its worker
    /// was killed. Nothing was written to it, and nothing changed.
    #[error("the run {run} is over, so it takes no cancel")]
    RunOver {
        /// The run that was asked for.
        run: RunName,
    },

    /// A run in flight could not be told to stop: its road is there and
    /// cannot be opened or written.
    #[error("the run {run} could not be told to stop: {source}")]
    Cancel {
        /// The run that was asked for.
        run: RunName,
        #[source]
        source: io::Error,
    },

    /// This start was to follow a run as a front end that answers, and a
    /// run on this system takes none: it has no road. Nothing of the
    /// record was written. Follow the run without `--answers`.
    #[error("the run {run} takes no front end that answers it: {source}")]
    Attach {
        /// The run that was asked for.
        run: RunName,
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

    /// A follow that waited for its run's next line ended with nothing
    /// written, since the watch on its stdout said that its reader had
    /// gone ([`reader_gone`]). The cause is what a write would have met.
    #[error("nobody reads this follow's stdout any more, so it ends: {0}")]
    ReaderGone(#[source] io::Error),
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
        Read::Show {
            run,
            from,
            within,
            follow,
            answers,
        } => {
            debug_assert!(
                !answers || (follow && from == 0),
                "a read answers only where it follows a run from its start"
            );
            debug_assert!(
                within.is_none() || !follow,
                "a read of a part of a record follows no run"
            );
            // Before a line is written: a start that can never attach
            // is refused, and does not follow on as one that answers.
            if answers {
                crate::answers::takes_a_front_end().map_err(|source| ReadError::Attach {
                    run: run.clone(),
                    source,
                })?;
            }
            // `None` until the first try, then whether this start is
            // attached. Why it is not is said once, at the first try.
            let mut attached = None;
            let attach = |dir: &Held| {
                if answers && attached != Some(true) {
                    let now = match attach_stdin(dir, &run) {
                        Ok(now) => {
                            if !now && attached.is_none() {
                                info!(%run, "the run has no road to answer it by: it asks nothing, or has not made its road yet. This start tries again for as long as the run is in flight");
                            }
                            now
                        }
                        Err(error) => {
                            if attached.is_none() {
                                warn!(%run, %error, "the run's road cannot be opened, so this start answers no ask of it. It tries again for as long as the run is in flight");
                            }
                            false
                        }
                    };
                    attached = Some(now);
                }
            };
            // Only a follow waits, so only a follow watches.
            let gone = if follow {
                reader_gone(std::io::stdout())
            } else {
                Gone::never()
            };
            show(&dir, &run, from, within, follow, attach, gone, &mut stdout).await?
        }
        Read::Cancel { run } => cancel(&dir, &run).await?,
    }
    stdout.flush().await.map_err(ReadError::WriteStdout)
}

/// The records' directory at `dir`, held open, or `None` where it is not
/// there: a reading worker's one open of it. Everything such a start then
/// lists, locks, reads, follows and attaches to goes through what this
/// returns, and nothing by `dir`. One that is there and is not this user's
/// alone is refused, as a run refuses to write its record into it: what it
/// holds may be another user's doing.
fn held_if_there(dir: &Path) -> Result<Option<Held>, ReadError> {
    match Held::open(dir) {
        Ok(held) => Ok(Some(held)),
        Err(RecordError::ReadDir { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            Ok(None)
        }
        Err(error) => Err(ReadError::Records(error)),
    }
}

/// The records' directory at `dir`, held open to read the record of `run`
/// in. A directory that is not there holds no record of it.
fn held_for(dir: &Path, run: &RunName) -> Result<Held, ReadError> {
    held_if_there(dir)?.ok_or_else(|| ReadError::NoRecord {
        run: run.clone(),
        dir: dir.to_owned(),
    })
}

/// The runs a record is kept of in `dir`, newest first. A directory that is
/// not there holds none: no run has been on this machine as this user.
async fn list(dir: &Path) -> Result<Runs, ReadError> {
    match held_if_there(dir)? {
        Some(dir) => list_in(&dir).await,
        None => Ok(Runs { runs: Vec::new() }),
    }
}

/// As [`list`], of the directory that is held.
async fn list_in(dir: &Held) -> Result<Runs, ReadError> {
    // No run begins while the records are listed, so each record is its
    // run's from its first line: one that no worker holds is a run that is
    // over.
    let _no_run_begins = dir.listing_lock().await.map_err(ReadError::Records)?;
    let mut kept = dir.kept().map_err(ReadError::Records)?;
    kept.reverse();

    let mut runs = Vec::with_capacity(kept.len());
    for run in kept {
        match listed(dir, &run).await {
            Ok(listed) => runs.push(listed),
            // It was taken away by hand meanwhile: no run begins, and so
            // none drops a record, while the listing holds its lock.
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(ReadError::Read {
                    path: dir.record_path(&run),
                    source,
                });
            }
        }
    }
    Ok(Runs { runs })
}

/// What the record in `dir` says of the run `run`, from three of its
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
async fn listed(dir: &Held, run: &RunName) -> io::Result<ListedRun> {
    let held = dir.in_flight(run)?;
    let mut file = File::from_std(dir.open_record(run)?);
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
        // The last line is read with no word of its number: the reader
        // holds a stream to its numbers, and the lines between the second
        // and the last are not read here.
        let ended = match event_of(&last)? {
            Some(Sequenced {
                at,
                event: AppUpdate::RunEnded(ending),
                ..
            }) => Some(Ended { at, ending }),
            _ => None,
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

/// The event `line` holds, read alone: a line of a record of this version,
/// whatever its number. `None` for a blank line.
fn event_of(line: &[u8]) -> Result<Option<Sequenced>, StreamError> {
    if line.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(line)
        .map(Some)
        .map_err(StreamError::NotAnEvent)
}

/// How long a follow waits before it looks at the record again, where the
/// run is in flight and has written no new line.
///
/// Note(cc): the record is polled. A notification of the file system
/// would show a line sooner and cost nothing while the run is quiet, and
/// needs nix's `inotify` feature and a second road for a file system that
/// sends none. Trigger: a front end that must show a line sooner than
/// this, or enough followers at once that the polls are seen.
const FOLLOW_POLL: Duration = Duration::from_millis(100);

/// A record's line that is the final event, read for its number alone,
/// and not as an event of this version: a follow of a record that another
/// version wrote still ends at its final event, and its reader refuses the
/// record by its first line.
#[derive(Deserialize)]
struct FinalLine {
    seq: u64,
    #[serde(rename = "event")]
    _event: FinalEvent,
}

#[derive(Deserialize)]
enum FinalEvent {
    RunEnded(IgnoredAny),
}

/// The sequence number of the final event, where the last line of the
/// first `whole` bytes of `file` is one, and `None` for any other line and
/// for a record with no whole line.
async fn final_event_at(file: &mut File, whole: u64) -> io::Result<Option<u64>> {
    let last = last_whole_line(file, whole).await?;
    Ok(serde_json::from_slice::<FinalLine>(&last)
        .ok()
        .map(|line| line.seq))
}

/// Write the record of `run` in `dir` to `out`, as its lines were written,
/// as far as its last whole line: a run in flight may be part way through
/// its next, and a run that was killed may have torn its last.
///
/// The lines are written from the one whose number is `from`, with the
/// record's first line, the version, ahead of it. The lines are counted,
/// and not read: a record's line carries the number of its place.
///
/// With `follow`, each line the run writes after those is written as it
/// comes, until the run is over: the record's last line is the final
/// event, or no worker holds the record. A follow of a run that ended
/// before `from` is refused, since it has no ending to come to: with
/// nothing written where the run had ended as the follow began, and with
/// the version line written where the run ended while the follow waited
/// for the point.
///
/// With `within`, a part of the record is written and no more
/// ([`write_part`]), and nothing is followed.
///
/// `attach` is called each time the run is seen to be in flight, before the
/// record is looked at: a read that answers the run's asks attaches there,
/// so it is attached before it writes the line of an ask. It is handed the
/// directory the record is read through, to attach through it.
///
/// `gone` resolves once whoever reads `out` has gone, and ends a follow
/// that waits for the run's next line, with [`ReadError::ReaderGone`]: a
/// run can stand still for as long as a command takes, and a follow with
/// nothing to write would else stay that long with nobody to read it. It
/// is looked at only where a follow waits.
// One more than clippy's limit: how much of the record is written.
#[allow(clippy::too_many_arguments)]
async fn show(
    dir: &Path,
    run: &RunName,
    from: u64,
    within: Option<u64>,
    follow: bool,
    attach: impl FnMut(&Held),
    gone: Gone,
    out: &mut (impl AsyncWrite + Unpin),
) -> Result<(), ReadError> {
    let dir = held_for(dir, run)?;
    show_in(&dir, run, from, within, follow, attach, gone, out).await
}

/// As [`show`], of the directory that is held: the record is opened, and
/// its lock read at each look, through `dir`.
#[allow(clippy::too_many_arguments)]
async fn show_in(
    dir: &Held,
    run: &RunName,
    from: u64,
    within: Option<u64>,
    follow: bool,
    mut attach: impl FnMut(&Held),
    mut gone: Gone,
    out: &mut (impl AsyncWrite + Unpin),
) -> Result<(), ReadError> {
    let unread = |source| ReadError::Read {
        path: dir.record_path(run),
        source,
    };
    let open = || match dir.open_record(run) {
        Ok(file) => Ok(File::from_std(file)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Err(ReadError::NoRecord {
            run: run.clone(),
            dir: dir.path().to_owned(),
        }),
        Err(source) => Err(unread(source)),
    };
    // Whether the run is going is first read while no run begins, so a
    // record that is there is its run's from its first moment: one that no
    // worker holds is a run that is over.
    let (mut file, mut going) = if follow {
        let _no_run_begins = dir.listing_lock().await.map_err(ReadError::Records)?;
        (open()?, dir.in_flight(run).map_err(unread)?)
    } else {
        (open()?, false)
    };

    if let Some(within) = within {
        let len = file.metadata().await.map_err(unread)?.len();
        let whole = whole_lines_end(&mut file, len).await.map_err(unread)?;
        let bytes = write_part(&mut file, whole, from, within, out, &unread).await?;
        out.flush().await.map_err(ReadError::WriteStdout)?;
        // The number is in the message, where a reader of the log finds
        // it whatever the log's colors: what a call of a tool that reads
        // a record moved of it.
        info!(%run, from, within, "wrote {bytes} bytes of the record, a part of it");
        return Ok(());
    }

    let mut written = Written { bytes: 0, lines: 0 };
    loop {
        if going {
            attach(dir);
        }
        // `going` was read before the lines are: a worker writes its final
        // event before it lets go, so a record that is seen let go holds
        // every line it will.
        let len = file.metadata().await.map_err(unread)?.len();
        let whole = whole_lines_end(&mut file, len).await.map_err(unread)?;
        let mut ended_at = None;
        if whole > written.bytes {
            ended_at = final_event_at(&mut file, whole).await.map_err(unread)?;
            // The run syncs its record once it has written its final event,
            // and a follower may read the line before that sync is done: it
            // syncs the record itself before it hands the line on, so a run
            // its reader is told ended keeps that through a machine that
            // goes down.
            if ended_at.is_some() && going {
                file.sync_all().await.map_err(|source| ReadError::Sync {
                    path: dir.record_path(run),
                    source,
                })?;
            }
            if let Some(ended_at) = ended_at
                && follow
                && ended_at < from
            {
                return Err(ReadError::EndedBeforePoint {
                    run: run.clone(),
                    point: from,
                    ended_at,
                });
            }
            written
                .write_to(&mut file, whole, from, out, &unread)
                .await?;
            // A reader of a run in flight waits on no buffer of ours.
            out.flush().await.map_err(ReadError::WriteStdout)?;
        }
        if !going || ended_at.is_some() {
            return Ok(());
        }
        // biased: a reader that has gone ends the follow, whatever the
        // record holds by now, since nobody is there to be handed it.
        tokio::select! {
            biased;
            error = &mut gone => return Err(ReadError::ReaderGone(error)),
            () = tokio::time::sleep(FOLLOW_POLL) => {}
        }
        going = dir.in_flight(run).map_err(unread)?;
    }
}

/// Ask the run `run`, whose record is in `dir`, to stop: write a cancel
/// onto its road. A run this machine keeps no record of is refused by its
/// name, and so is a run that is over.
///
/// A run in flight that has no road to open is tried again for as long as
/// it is in flight: it has not made its road yet, or it only parses, which
/// is over in a moment. Whether the run is going is first read while no run
/// begins, as a follow's is.
async fn cancel(dir: &Path, run: &RunName) -> Result<(), ReadError> {
    cancel_in(&held_for(dir, run)?, run).await
}

/// As [`cancel`], of the directory that is held: the record's lock is
/// read, and the road opened, through `dir`.
async fn cancel_in(dir: &Held, run: &RunName) -> Result<(), ReadError> {
    let unread = |source| ReadError::Read {
        path: dir.record_path(run),
        source,
    };
    let mut going = {
        let _no_run_begins = dir.listing_lock().await.map_err(ReadError::Records)?;
        match dir.open_record(run) {
            Ok(_record) => dir.in_flight(run).map_err(unread)?,
            Err(source) if source.kind() == io::ErrorKind::NotFound => {
                return Err(ReadError::NoRecord {
                    run: run.clone(),
                    dir: dir.path().to_owned(),
                });
            }
            Err(source) => return Err(unread(source)),
        }
    };
    let mut waited = false;
    loop {
        if !going {
            return Err(ReadError::RunOver { run: run.clone() });
        }
        match answers::cancel(dir, run) {
            Ok(true) => {
                info!(%run, "told the run to stop: it stops before the next thing it would start");
                return Ok(());
            }
            Ok(false) => {
                if !waited {
                    info!(%run, "the run has no road to take a cancel by: it has not made its road yet, or it only parses. This start tries again for as long as the run is in flight");
                }
                waited = true;
            }
            Err(source) => {
                return Err(ReadError::Cancel {
                    run: run.clone(),
                    source,
                });
            }
        }
        tokio::time::sleep(FOLLOW_POLL).await;
        going = dir.in_flight(run).map_err(unread)?;
    }
}

/// Attach this start to the run `run` as a front end that answers, and
/// return whether it is attached: the run's road is opened through `dir`,
/// the directory this start reads the run's record through, and a
/// thread passes each line of this process's stdin on into it, until that
/// stdin closes. Then the road is closed, which the run reads as this
/// front end gone, as it does where this process ends.
///
/// It is not attached where the run has no road yet, or none at all: the
/// caller tries again while the run is in flight. `Err` is a road that is
/// there and cannot be opened.
///
/// The thread is the process's own and no task of the runtime, so a stdin
/// that never closes does not keep this start from ending.
fn attach_stdin(dir: &Held, run: &RunName) -> io::Result<bool> {
    let Some(road) = answers::attach(dir, run)? else {
        return Ok(false);
    };
    std::thread::spawn(move || answers::pass_on(io::stdin(), road));
    debug!(%run, "attached to the run as a front end that answers");
    Ok(true)
}

/// How far a record has been written out: the bytes passed, which are whole
/// lines, and how many lines they are.
struct Written {
    bytes: u64,
    lines: u64,
}

impl Written {
    /// Write the lines of `file` from where this stands as far as `whole`,
    /// its bytes that are whole lines: the first line, and each line whose
    /// number is `from` or more. A line's number is its place in the file.
    ///
    /// Copied by hand, so that a record that cannot be read is told from
    /// an `out` that cannot be written.
    async fn write_to(
        &mut self,
        file: &mut File,
        whole: u64,
        from: u64,
        out: &mut (impl AsyncWrite + Unpin),
        unread: &impl Fn(io::Error) -> ReadError,
    ) -> Result<(), ReadError> {
        file.seek(SeekFrom::Start(self.bytes))
            .await
            .map_err(unread)?;
        let mut lines = file.take(whole - self.bytes);
        let mut chunk = vec![0; SCAN_CHUNK];
        loop {
            let read = lines.read(&mut chunk).await.map_err(unread)?;
            if read == 0 {
                return Ok(());
            }
            let mut rest = &chunk[..read];
            while !rest.is_empty() {
                // Past the first line and the point, every line is written.
                if self.lines >= from.max(1) {
                    out.write_all(rest).await.map_err(ReadError::WriteStdout)?;
                    break;
                }
                let (line, after) = match rest.iter().position(|byte| *byte == b'\n') {
                    Some(newline) => rest.split_at(newline + 1),
                    None => (rest, &[][..]),
                };
                if self.lines == 0 {
                    out.write_all(line).await.map_err(ReadError::WriteStdout)?;
                }
                if line.ends_with(b"\n") {
                    self.lines += 1;
                }
                rest = after;
            }
            self.bytes += read as u64;
        }
    }
}

/// Write a part of the first `whole` bytes of `file`, which are whole
/// lines, and return how many bytes were written:
///
/// - the first line, the version, as every read writes it;
/// - a window of the lines whose number is `from` or more: the first of
///   them whatever its length, so that a reader from a cursor always moves
///   on, then each next line for as long as the window's lines are no more
///   than `within` bytes together;
/// - of every other line, before the window and after it, each that says
///   how the run ended ([`says_how_a_run_ended`]), and the record's last
///   line.
///
/// The lines are written in the record's order, each whole. Each line is
/// read here, to be told from the others, so what this holds is one line.
async fn write_part(
    file: &mut File,
    whole: u64,
    from: u64,
    within: u64,
    out: &mut (impl AsyncWrite + Unpin),
    unread: &impl Fn(io::Error) -> ReadError,
) -> Result<u64, ReadError> {
    file.seek(SeekFrom::Start(0)).await.map_err(unread)?;
    let mut lines = BufReader::with_capacity(SCAN_CHUNK, file.take(whole));
    let mut line = Vec::new();
    let (mut number, mut passed, mut written) = (0u64, 0u64, 0u64);
    // How many bytes the window's lines took, once it has its first, and
    // whether a line was since left out of it.
    let (mut window, mut closed) = (None, false);
    loop {
        line.clear();
        let read = lines.read_until(b'\n', &mut line).await.map_err(unread)? as u64;
        if read == 0 {
            return Ok(written);
        }
        passed += read;
        let in_the_window = number >= from.max(1) && !closed && {
            let taken = window.map_or(read, |taken: u64| taken.saturating_add(read));
            closed = window.is_some() && taken > within;
            if !closed {
                window = Some(taken);
            }
            !closed
        };
        let is_last = passed == whole;
        if number == 0 || in_the_window || is_last || says_how_a_run_ended(&line) {
            out.write_all(&line).await.map_err(ReadError::WriteStdout)?;
            written += read;
        }
        number += 1;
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
    #[cfg(unix)]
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
    /// worker makes one. On Windows a temporary directory takes its list
    /// from the user's own, and is that already.
    fn records() -> TempDir {
        let dir = TempDir::new().unwrap();
        #[cfg(unix)]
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
        show(
            dir,
            &name(run),
            0,
            None,
            false,
            |_| {},
            Gone::never(),
            &mut out,
        )
        .await
        .unwrap();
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

    // Rests on a directory's or a file's mode, which Unix alone has.
    #[cfg(unix)]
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
                show(
                    dir,
                    &name(RUN),
                    0,
                    None,
                    false,
                    |_| {},
                    Gone::never(),
                    &mut out,
                )
                .await
                .unwrap_err(),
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

    /// A reading worker reads the directory it opened. A user who can
    /// write the directory above the records' moves it away once it is
    /// opened, and puts their own at its path: a run of their making, and
    /// another text under the name of a run that was kept.
    // Rests on a directory moved away while it is held open, which Unix
    // alone allows.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_listing_and_a_show_with_the_records_directory_swapped_once_it_is_opened_give_the_runs_of_the_one_that_was_opened_and_none_of_the_one_at_the_path()
     {
        const THEIRS: &str = "20261206-023643-999-apply";
        let scratch = TempDir::new().unwrap();
        let dir = scratch.path().join("runs");
        let private = std::fs::Permissions::from_mode(0o700);
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, private.clone()).unwrap();
        let ours = format!(
            "{}{}{ENDED_LINE}",
            version_line(STREAM_VERSION),
            started_line(RUN)
        );
        std::fs::write(dir.join(format!("{RUN}.jsonl")), &ours).unwrap();

        let held = held_if_there(&dir).unwrap().expect("a directory to hold");
        std::fs::rename(&dir, scratch.path().join("moved")).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, private).unwrap();
        let theirs = format!("{}{}", version_line(STREAM_VERSION), started_line(THEIRS));
        std::fs::write(dir.join(format!("{THEIRS}.jsonl")), &theirs).unwrap();
        std::fs::write(dir.join(format!("{RUN}.jsonl")), &theirs).unwrap();

        let listing = list_in(&held).await.unwrap();
        let listed: Vec<String> = listing.runs.iter().map(|run| run.run.to_string()).collect();
        assert_eq!(listed, [RUN]);
        assert!(listing.runs[0].ended.is_some(), "{:?}", listing.runs[0]);

        for follow in [false, true] {
            let mut out = Vec::new();
            show_in(
                &held,
                &name(RUN),
                0,
                None,
                follow,
                |_| {},
                Gone::never(),
                &mut out,
            )
            .await
            .unwrap();
            assert_eq!(String::from_utf8(out).unwrap(), ours, "follow: {follow}");

            let mut out = Vec::new();
            let refusal = show_in(
                &held,
                &name(THEIRS),
                0,
                None,
                follow,
                |_| {},
                Gone::never(),
                &mut out,
            )
            .await
            .unwrap_err();
            assert!(
                matches!(&refusal, ReadError::NoRecord { run, .. } if *run == name(THEIRS)),
                "{refusal:?}"
            );
            assert!(out.is_empty(), "a record of theirs was shown");
        }
        // A cancel reads the run's record where the listing does. Their
        // run is in flight at the path, and has no record to cancel by.
        // The run that was kept is over, whatever holds its name there.
        let in_flight_at_the_path = [THEIRS, RUN].map(|run| {
            let record = std::fs::File::open(dir.join(format!("{run}.jsonl"))).unwrap();
            record.lock().unwrap();
            record
        });
        // A cancel that read the path would find a run in flight with no
        // road, and wait on it: only that meets the budget.
        let refusal = tokio::time::timeout(BUDGET, cancel_in(&held, &name(THEIRS)))
            .await
            .expect("the cancel returned")
            .unwrap_err();
        assert!(
            matches!(&refusal, ReadError::NoRecord { run, .. } if *run == name(THEIRS)),
            "{refusal:?}"
        );
        let refusal = tokio::time::timeout(BUDGET, cancel_in(&held, &name(RUN)))
            .await
            .expect("the cancel returned")
            .unwrap_err();
        assert!(
            matches!(&refusal, ReadError::RunOver { run } if *run == name(RUN)),
            "{refusal:?}"
        );
        drop(in_flight_at_the_path);

        // The listing's lock was taken in the directory that was opened.
        assert!(!dir.join("begin.lock").exists());
    }

    #[tokio::test]
    async fn a_run_with_no_record_is_refused_by_its_name_and_the_directory() {
        let dir = kept(RUN, "");
        let other = name("20261206-023643-999-preview");
        let mut out = Vec::new();

        let refusal = show(
            dir.path(),
            &other,
            0,
            None,
            false,
            |_| {},
            Gone::never(),
            &mut out,
        )
        .await
        .unwrap_err();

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

    /// Set the mode of `path` to `bits`.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn mode(path: &Path, bits: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
    }

    /// A listing, a show and a cancel of the run `run` in `dir`, and what
    /// the show wrote.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    async fn reads_of(dir: &Path, run: &str) -> ([Result<(), ReadError>; 3], Vec<u8>) {
        let mut out = Vec::new();
        let shown = show(
            dir,
            &name(run),
            0,
            None,
            false,
            |_| {},
            Gone::never(),
            &mut out,
        )
        .await;
        let reads = [
            list(dir).await.map(drop),
            shown,
            cancel(dir, &name(run)).await,
        ];
        (reads, out)
    }

    /// A records' directory or a record this user cannot read is never
    /// read as no run or no record: a listing, a show and a cancel each
    /// refuse it with the cause. Mode 000 stands in for what refuses such
    /// a read on a real machine, an I/O error or a process with no file
    /// descriptor left.
    // Rests on a directory's or a file's mode, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_records_directory_or_a_record_that_cannot_be_read_is_refused_with_the_cause_and_never_read_as_none()
     {
        assert!(
            !nix::unistd::geteuid().is_root(),
            "mode 000 refuses no read to root, so this test runs as another user"
        );
        let dir = kept(
            RUN,
            &format!("{}{}", version_line(STREAM_VERSION), started_line(RUN)),
        );
        let record = dir.path().join(format!("{RUN}.jsonl"));

        // Each mode is given back before any assertion, so that the
        // scratch directory can be removed whatever this test finds.
        mode(&record, 0o000);
        let (reads, out) = reads_of(dir.path(), RUN).await;
        mode(&record, 0o600);
        assert!(out.is_empty(), "a record was shown");
        for read in reads {
            assert!(
                matches!(
                    &read,
                    Err(ReadError::Read { path, source })
                        if path == &record && source.kind() == io::ErrorKind::PermissionDenied
                ),
                "{read:?}"
            );
        }

        mode(dir.path(), 0o000);
        let (reads, out) = reads_of(dir.path(), RUN).await;
        mode(dir.path(), 0o700);
        assert!(out.is_empty(), "a record was shown");
        for read in reads {
            assert!(
                matches!(
                    &read,
                    Err(ReadError::Records(RecordError::ReadDir { dir: named, source }))
                        if named == dir.path() && source.kind() == io::ErrorKind::PermissionDenied
                ),
                "{read:?}"
            );
        }
    }

    /// The line of `ResourcesStart` that carries the number `seq`.
    fn middle_line(seq: u64) -> String {
        format!(
            "{{\"seq\":{seq},\"at\":\"2026-12-06T02:36:43.500Z\",\"event\":{{\"ResourcesStart\":{{}}}}}}\n"
        )
    }

    /// The final event as the line that carries the number `seq`.
    fn ended_line(seq: u64) -> String {
        ENDED_LINE.replace("\"seq\":2", &format!("\"seq\":{seq}"))
    }

    /// A record of six lines, the last the final event, as its lines.
    fn six_lines() -> Vec<String> {
        vec![
            version_line(STREAM_VERSION),
            started_line(RUN),
            middle_line(2),
            middle_line(3),
            middle_line(4),
            ended_line(5),
        ]
    }

    #[tokio::test]
    async fn a_record_is_shown_from_a_point_with_its_version_ahead_and_every_line_from_the_point_on()
     {
        let lines = six_lines();
        let dir = kept(RUN, &lines.concat());

        // From its start, by either number that means it.
        for from in [0, 1] {
            for follow in [false, true] {
                let mut out = Vec::new();
                show(
                    dir.path(),
                    &name(RUN),
                    from,
                    None,
                    follow,
                    |_| {},
                    Gone::never(),
                    &mut out,
                )
                .await
                .unwrap();
                assert_eq!(String::from_utf8(out).unwrap(), lines.concat(), "{from}");
            }
        }
        // From a point: the version, then each line from the point on.
        for from in [2, 4, 5] {
            for follow in [false, true] {
                let mut out = Vec::new();
                show(
                    dir.path(),
                    &name(RUN),
                    from,
                    None,
                    follow,
                    |_| {},
                    Gone::never(),
                    &mut out,
                )
                .await
                .unwrap();
                let expected = format!("{}{}", lines[0], lines[from as usize..].concat());
                assert_eq!(String::from_utf8(out).unwrap(), expected, "{from}");
            }
        }
        // Past the last line the record holds no line to show, and the
        // reader is still given the version.
        let mut out = Vec::new();
        show(
            dir.path(),
            &name(RUN),
            6,
            None,
            false,
            |_| {},
            Gone::never(),
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), lines[0]);
    }

    /// The line that carries the number `seq`, of an event that how a run
    /// ended is folded from.
    fn ending_line(seq: u64, event: &str) -> String {
        format!("{{\"seq\":{seq},\"at\":\"2026-12-06T02:36:43.500Z\",\"event\":{event}}}\n")
    }

    /// What a read of the record in `dir` from `from` within `within`
    /// bytes writes.
    async fn part(dir: &Path, from: u64, within: u64) -> String {
        let mut out = Vec::new();
        show(
            dir,
            &name(RUN),
            from,
            Some(within),
            false,
            |_| {},
            Gone::never(),
            &mut out,
        )
        .await
        .unwrap();
        String::from_utf8(out).unwrap()
    }

    #[tokio::test]
    async fn a_part_is_the_version_the_lines_from_the_point_that_are_within_the_bound_and_the_last_line()
     {
        let lines = six_lines();
        let dir = kept(RUN, &lines.concat());
        let middle = lines[2].len() as u64;
        let pick = |numbers: &[usize]| -> String {
            numbers.iter().map(|at| lines[*at].as_str()).collect()
        };

        // Two lines are within a bound of two lines, and of one byte less
        // than three.
        for within in [middle * 2, middle * 3 - 1] {
            assert_eq!(part(dir.path(), 2, within).await, pick(&[0, 2, 3, 5]));
        }
        assert_eq!(
            part(dir.path(), 2, middle * 3).await,
            pick(&[0, 2, 3, 4, 5])
        );
        // The first line from the point is written whatever the bound, so
        // a reader from a cursor moves on.
        for within in [0, 1, middle] {
            assert_eq!(part(dir.path(), 3, within).await, pick(&[0, 3, 5]));
        }
        // The points 0 and 1 are the record's second line: the version is
        // ahead of every part, and is no line of its window.
        for from in [0, 1] {
            assert_eq!(part(dir.path(), from, 0).await, pick(&[0, 1, 5]));
        }
        // The last line is written once, where the window holds it.
        assert_eq!(part(dir.path(), 4, u64::MAX).await, pick(&[0, 4, 5]));
        assert_eq!(part(dir.path(), 5, 0).await, pick(&[0, 5]));
        // A point past the record: the version and the last line, which
        // says how far the record goes.
        assert_eq!(part(dir.path(), 9, 1024).await, pick(&[0, 5]));

        // A record of its version alone, and one of no line.
        let one = kept(RUN, &lines[0]);
        assert_eq!(part(one.path(), 0, 1024).await, lines[0]);
        let none = kept(RUN, "");
        assert_eq!(part(none.path(), 0, 1024).await, "");
    }

    #[tokio::test]
    async fn a_part_holds_each_line_how_the_run_ended_is_folded_from_before_its_window_and_after_it()
     {
        let lines = [
            version_line(STREAM_VERSION),
            started_line(RUN),
            ending_line(2, r#"{"HandlersOwed":{"items":["web/conf","db"]}}"#),
            middle_line(3),
            middle_line(4),
            middle_line(5),
            ending_line(6, r#"{"HandlersSettled":{"items":["db"]}}"#),
            middle_line(7),
            ending_line(8, r#"{"RunToldToStop":{"by":"Cancel"}}"#),
            middle_line(9),
            ended_line(10),
        ];
        let dir = kept(RUN, &lines.concat());
        let pick = |numbers: &[usize]| -> String {
            numbers.iter().map(|at| lines[*at].as_str()).collect()
        };

        assert_eq!(part(dir.path(), 4, 0).await, pick(&[0, 2, 4, 6, 8, 10]));
        assert_eq!(part(dir.path(), 9, 0).await, pick(&[0, 2, 6, 8, 9, 10]));

        // A record with no final event, as of a run in flight: its last
        // whole line is written, whatever it holds, and a torn line after
        // it is not.
        let in_flight = format!("{}{{\"seq\":10,\"at\"", lines[..10].concat());
        let dir = kept(RUN, &in_flight);
        assert_eq!(part(dir.path(), 4, 0).await, pick(&[0, 2, 4, 6, 8, 9]));
    }

    /// What a part's reader is handed does not grow with the record: a
    /// record of many times the bound is read within the bound, the
    /// version and the final event.
    #[tokio::test]
    async fn a_part_of_a_record_of_many_times_the_bound_is_no_longer_than_the_bound_and_two_lines()
    {
        const WITHIN: u64 = 4 * 1024;
        let mut lines = vec![version_line(STREAM_VERSION), started_line(RUN)];
        lines.extend((2..4000).map(middle_line));
        lines.push(ended_line(4000));
        let record = lines.concat();
        assert!(record.len() as u64 > 64 * WITHIN, "{}", record.len());
        let dir = kept(RUN, &record);
        let most = lines[0].len() as u64 + WITHIN + lines[4000].len() as u64;

        // Read from 0 and then from the line after each part's window, to
        // the record's end: every line is in one window, and in no other.
        let (mut from, mut windows) = (1, 0);
        while from < 4000 {
            let part = part(dir.path(), from, WITHIN).await;
            assert!(
                part.len() as u64 <= most,
                "{} bytes from {from}",
                part.len()
            );
            let read: Vec<&str> = part.split_inclusive('\n').collect();
            let window = &read[1..read.len() - 1];
            assert!(!window.is_empty(), "the window moves on from {from}");
            assert_eq!(window, &lines[from as usize..from as usize + window.len()]);
            assert_eq!(read[read.len() - 1], lines[4000]);
            from += window.len() as u64;
            windows += 1;
        }
        assert_eq!(from, 4000);
        assert!(windows > 64, "{windows} windows");
    }

    #[tokio::test]
    async fn a_line_longer_than_one_read_is_left_out_whole_before_a_point_and_written_whole_from_it()
     {
        let long = format!(
            "{{\"seq\":2,\"at\":\"2026-12-06T02:36:43.500Z\",\"event\":{{\"ResourcesStart\":{{}}}},\"pad\":\"{}\"}}\n",
            "x".repeat(SCAN_CHUNK * 2 + 17)
        );
        let lines = [
            version_line(STREAM_VERSION),
            started_line(RUN),
            long,
            ended_line(3),
        ];
        let dir = kept(RUN, &lines.concat());

        for from in [2, 3] {
            let mut out = Vec::new();
            show(
                dir.path(),
                &name(RUN),
                from,
                None,
                false,
                |_| {},
                Gone::never(),
                &mut out,
            )
            .await
            .unwrap();
            let expected = format!("{}{}", lines[0], lines[from as usize..].concat());
            assert_eq!(String::from_utf8(out).unwrap(), expected, "{from}");
        }
    }

    #[tokio::test]
    async fn a_follow_of_a_run_that_ended_before_the_point_is_refused_and_writes_nothing() {
        let lines = six_lines();
        let dir = kept(RUN, &lines.concat());
        let mut out = Vec::new();

        let refusal = show(
            dir.path(),
            &name(RUN),
            6,
            None,
            true,
            |_| {},
            Gone::never(),
            &mut out,
        )
        .await
        .unwrap_err();

        assert!(
            matches!(
                &refusal,
                ReadError::EndedBeforePoint { run, point: 6, ended_at: 5 } if *run == name(RUN)
            ),
            "{refusal:?}"
        );
        assert_eq!(
            refusal.to_string(),
            format!("the run {RUN} ended at line 5, and its record holds no line 6")
        );
        assert!(out.is_empty(), "{out:?}");
    }

    #[tokio::test]
    async fn a_follow_of_a_record_with_no_final_event_that_no_worker_holds_returns_with_its_whole_lines()
     {
        // A run that was killed as it wrote its fifth line.
        let lines = six_lines();
        let whole = lines[..4].concat();
        let dir = kept(RUN, &format!("{whole}{}", lines[4].trim_end()));

        let mut out = Vec::new();
        show(
            dir.path(),
            &name(RUN),
            0,
            None,
            true,
            |_| {},
            Gone::never(),
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), whole);

        // From a point past its last whole line it has nothing to write
        // but the version, and is no refusal: the run did not end.
        let mut out = Vec::new();
        show(
            dir.path(),
            &name(RUN),
            4,
            None,
            true,
            |_| {},
            Gone::never(),
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), lines[0]);
    }

    /// A record a run in flight holds, as a worker holds its own: under
    /// the run's lock, to which the test appends the run's next lines.
    struct InFlight {
        dir: TempDir,
        record: std::fs::File,
    }

    impl InFlight {
        fn holding(text: &str) -> Self {
            let dir = kept(RUN, text);
            // To read as well as to append: Windows locks no file that
            // was opened to append alone.
            let record = std::fs::OpenOptions::new()
                .read(true)
                .append(true)
                .open(dir.path().join(format!("{RUN}.jsonl")))
                .unwrap();
            crate::record::hold_as_its_run(&record);
            Self { dir, record }
        }

        fn write(&mut self, text: &str) {
            use std::io::Write;
            self.record.write_all(text.as_bytes()).unwrap();
        }
    }

    /// How long a follow may take to pass a line on. It takes one poll, so
    /// only a follow that hangs meets it.
    const BUDGET: Duration = Duration::from_secs(300);

    /// The next line a follow wrote on the other end of `followed`.
    async fn next_line(
        followed: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
    ) -> Option<String> {
        tokio::time::timeout(BUDGET, followed.next_line())
            .await
            .expect("the follow wrote a line or ended")
            .unwrap()
            .map(|line| line + "\n")
    }

    #[tokio::test]
    async fn a_follow_of_a_run_in_flight_writes_each_line_as_it_comes_and_ends_with_the_final_event()
     {
        let lines = six_lines();
        // The run has written three lines, and part of its fourth.
        let mut run = InFlight::holding(&format!("{}{}", lines[..3].concat(), &lines[3][..9]));
        let dir = run.dir.path().to_owned();
        let (mut out, followed) = tokio::io::duplex(64 * 1024);
        let mut followed = BufReader::new(followed).lines();

        let follow = tokio::spawn(async move {
            show(
                &dir,
                &name(RUN),
                2,
                None,
                true,
                |_| {},
                Gone::never(),
                &mut out,
            )
            .await
        });

        // What the record holds from the point: the version ahead of it.
        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[0]));
        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[2]));
        // Then each line as the run writes it, whole.
        run.write(&lines[3][9..]);
        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[3]));
        run.write(&lines[4]);
        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[4]));
        // The final event ends the follow, while the worker still holds
        // the record.
        run.write(&lines[5]);
        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[5]));
        tokio::time::timeout(BUDGET, follow)
            .await
            .expect("the follow ended at the final event")
            .unwrap()
            .unwrap();
        assert_eq!(next_line(&mut followed).await, None);
    }

    #[tokio::test]
    async fn a_follow_that_waits_for_a_point_the_run_ends_before_is_refused_with_the_version_written()
     {
        let lines = six_lines();
        let mut run = InFlight::holding(&lines[..3].concat());
        let dir = run.dir.path().to_owned();
        let (mut out, followed) = tokio::io::duplex(64 * 1024);
        let mut followed = BufReader::new(followed).lines();

        let follow = tokio::spawn(async move {
            show(
                &dir,
                &name(RUN),
                7,
                None,
                true,
                |_| {},
                Gone::never(),
                &mut out,
            )
            .await
        });
        // The run has not reached the point: the reader is given the
        // version, and the follow waits.
        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[0]));

        // The run ends at its line 5.
        run.write(&lines[3..].concat());

        let refusal = tokio::time::timeout(BUDGET, follow)
            .await
            .expect("the follow ended")
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(
                refusal,
                ReadError::EndedBeforePoint {
                    point: 7,
                    ended_at: 5,
                    ..
                }
            ),
            "{refusal:?}"
        );
        // No line before the point was written after the version.
        assert_eq!(next_line(&mut followed).await, None);
    }

    #[tokio::test]
    async fn a_follow_of_a_run_that_is_killed_returns_once_no_worker_holds_the_record() {
        let lines = six_lines();
        let mut run = InFlight::holding(&lines[..2].concat());
        let dir = run.dir.path().to_owned();
        let (mut out, followed) = tokio::io::duplex(64 * 1024);
        let mut followed = BufReader::new(followed).lines();

        let follow = tokio::spawn(async move {
            show(
                &dir,
                &name(RUN),
                0,
                None,
                true,
                |_| {},
                Gone::never(),
                &mut out,
            )
            .await
        });
        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[0]));
        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[1]));

        // The run writes a line more and part of the next, and is killed:
        // its process ends, and the lock on its record with it.
        run.write(&format!("{}{}", lines[2], &lines[3][..9]));
        drop(run.record);

        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[2]));
        tokio::time::timeout(BUDGET, follow)
            .await
            .expect("the follow returned")
            .unwrap()
            .unwrap();
        // The torn line is not written.
        assert_eq!(next_line(&mut followed).await, None);
    }

    /// The reader of a follow goes while the run stands still: the follow
    /// has no line to write, so no write tells it, and the watch does.
    #[tokio::test]
    async fn a_follow_of_a_run_that_stands_still_ends_once_its_reader_has_gone_and_says_that_it_went()
     {
        let lines = six_lines();
        let run = InFlight::holding(&lines[..2].concat());
        let dir = run.dir.path().to_owned();
        let (mut out, followed) = tokio::io::duplex(64 * 1024);
        let mut followed = BufReader::new(followed).lines();
        let (go, went) = tokio::sync::oneshot::channel::<()>();
        let gone = Gone::once(async move {
            let _ = went.await;
            io::ErrorKind::BrokenPipe.into()
        });

        let follow = tokio::spawn(async move {
            show(&dir, &name(RUN), 0, None, true, |_| {}, gone, &mut out).await
        });
        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[0]));
        assert_eq!(next_line(&mut followed).await.as_ref(), Some(&lines[1]));

        // The run writes nothing more, and holds its record still.
        go.send(()).unwrap();

        let ended = tokio::time::timeout(BUDGET, follow)
            .await
            .expect("the follow ended")
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(&ended, ReadError::ReaderGone(error) if error.kind() == io::ErrorKind::BrokenPipe),
            "{ended:?}"
        );
        // The run held its record throughout.
        drop(run);
    }
}
