//! The road an answer travels: how a yes or a no gets from a front end to
//! the run that asked. See the crate README, "Who answers an ask".
//!
//! A run asks by writing [`AppUpdate::EpochReady`](lusid_apply_stdio::AppUpdate::EpochReady),
//! and then looks who is there to answer. A front end is there while it
//! holds one of two things open:
//!
//! - **The run's own stdin**, where the worker was started with
//!   `--answers`: whoever started the run reads its stream from the first
//!   line and can show an ask. It is there until that stdin closes.
//! - **The run's road**, a FIFO beside the run's record, where it was
//!   started later: a worker in its reading mode, started with `--answers`
//!   to follow the run from its start, opens the road to write and passes
//!   each line of its own stdin on ([`attach`]). It is there until that
//!   worker's stdin closes, or the worker ends.
//!
//! An answer is one line, an [`AskAnswer`], which names the ask it answers.
//! The first that names the ask the run stands at counts. One that names
//! another is dropped, so an answer that comes late approves nothing of a
//! later ask. A line that is no answer is a no.
//!
//! A FIFO does not tell its writers apart. The reading worker writes each
//! line in one write of `PIPE_BUF` bytes at most, which reaches the road
//! whole, so the lines of front ends that came by it never mix. A process
//! of the run's user that writes the road by hand can write a part of a
//! line, and that part joins what is written next.
//!
//! Where nobody is there when the run looks, or everyone who was has left
//! before an answer came, the ask is unanswered, and the run ends as one
//! that needs approval.
//!
//! Whoever can write on the road can approve a change to this machine. The
//! road is a FIFO of mode `0600` in the records' directory, which is the
//! worker's user's alone ([`held_private`](crate::record::held_private)),
//! so the user the run is as, and root, can open it and nobody else.

use std::{
    fs::{File, OpenOptions},
    io::{self, BufRead, Read, Write},
    os::{
        fd::AsFd,
        unix::fs::{FileTypeExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

use nix::{
    errno::Errno,
    fcntl::{FcntlArg, OFlag, fcntl},
    libc,
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::stat::Mode,
    unistd::mkfifo,
};
use thiserror::Error;
use tracing::{debug, info, warn};

use lusid_apply_stdio::{AckAction, AskAnswer, RunName};

/// What a road's file name ends in, after the run's name.
const ROAD_SUFFIX: &str = ".answers";

/// The most bytes a line holds, its newline among them. A write of no more
/// reaches a FIFO whole (`PIPE_BUF`, pipe(7)), so two front ends' lines
/// never mix on the road, and an answer is far shorter. A longer line is no
/// answer, on the road and on the worker's stdin alike, however it was
/// read.
const LINE_MAX: usize = libc::PIPE_BUF;

/// The road of the run `run`, in the records' directory `dir`. The path is
/// built from a [`RunName`] alone, as a record's is.
pub(crate) fn road_path(dir: &Path, run: &RunName) -> PathBuf {
    dir.join(format!("{run}{ROAD_SUFFIX}"))
}

/// Why a run's road could not be made. The run does not go on without it:
/// a front end that attached later could not answer, and would not know.
/// Each names the directory or the file, and nothing of the plan was read.
#[derive(Error, Debug)]
pub enum AnswersError {
    /// The records' directory cannot be listed for the roads that runs
    /// which were killed left in it. The run has just made sure of the
    /// directory, so something changed it since: look at what stands at
    /// `dir`, and apply again.
    #[error("the records' directory {} cannot be read for the roads left in it: {source}", dir.display())]
    ReadDir {
        /// The records' directory.
        dir: PathBuf,
        #[source]
        source: io::Error,
    },

    /// A road that a run which was killed left cannot be removed. Remove
    /// what stands at `path` by hand, and apply again.
    #[error("the road an earlier run left, {}, cannot be removed: {source}", path.display())]
    Clear {
        /// The road that was left.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The worker's own stdin, where whoever started the run answers,
    /// cannot be taken to read: the worker was started with `--answers`
    /// and no stdin it can use. Start it with a stdin that stays open, or
    /// without the flag.
    #[error("the worker's stdin, which answers come on, cannot be read: {0}")]
    Stdin(#[source] io::Error),

    /// The FIFO cannot be made, or cannot be opened to read: the file
    /// system the records are kept on takes no FIFO, is full or is
    /// read-only, or a file stands at `path`. Free the path, or keep the
    /// state directory on a file system that takes one.
    #[error("the road an answer to this run travels, {}, cannot be made: {source}", path.display())]
    Make {
        /// The road's own path.
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// What became of an ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answered {
    /// A front end said yes to it.
    Yes,

    /// A front end said no to it, or wrote a line that is no answer.
    No,

    /// Nobody was there to answer when the run looked, or everyone who
    /// was has left with no answer.
    Nobody,
}

/// Who answers the asks of one run.
pub(crate) struct Answers {
    /// Every ask is answered yes, unseen: `--yes`.
    yes: bool,

    /// The stdin the worker was started with, where whoever started it
    /// answers there, until it closes.
    stdin: Option<Front>,

    /// The run's road, where it has one.
    road: Option<Road>,
}

impl Answers {
    /// Every ask is answered yes, and nothing is read.
    pub(crate) fn yes() -> Self {
        Self {
            yes: true,
            stdin: None,
            road: None,
        }
    }

    /// The answers of a run that asks: on `stdin`, where whoever started
    /// the worker answers there, and on `road`.
    pub(crate) fn of(stdin: Option<File>, road: Option<Road>) -> Self {
        Self {
            yes: false,
            stdin: stdin.map(Front::waited_for),
            road,
        }
    }

    /// The worker's own stdin, as a file of this process's own to read.
    pub(crate) fn stdin() -> Result<File, AnswersError> {
        let stdin = io::stdin().as_fd().try_clone_to_owned();
        stdin.map(File::from).map_err(AnswersError::Stdin)
    }

    /// The answer to the ask of `resource_epoch`, which the run has just
    /// written. It waits for as long as someone is there and has not
    /// answered, so it is called off the runtime's own threads.
    //
    // Note(cc): the stdin and the road are read here alone, at an ask. What
    // a front end writes between asks waits in the pipe, and a write to a
    // road that is full waits for the next ask. Trigger: a cancel that is
    // to reach a run in the middle of an epoch, which has the run read its
    // road all through.
    pub(crate) fn next(&mut self, resource_epoch: usize) -> Answered {
        if self.yes {
            return Answered::Yes;
        }
        loop {
            let mut there = false;
            if let Some(stdin) = &mut self.stdin {
                match stdin.take(resource_epoch) {
                    Took::Answer(answer) => return answer,
                    Took::Open => there = true,
                    Took::Closed => {
                        info!(
                            "whoever started this run has closed its stdin, and answers no ask more"
                        );
                        self.stdin = None;
                    }
                }
            }
            if let Some(road) = &mut self.road {
                match road.take(resource_epoch) {
                    Ok(Took::Answer(answer)) => return answer,
                    Ok(Took::Open) => there = true,
                    Ok(Took::Closed) => {}
                    // A road that cannot be waited on again is read no
                    // more: a wait on it would return at once, for good.
                    Err(error) => {
                        warn!(road = %road.path.display(), %error, "the road cannot be opened again, so no front end answers by it from here on");
                        self.road = None;
                    }
                }
            }
            if !there {
                return Answered::Nobody;
            }
            if let Err(error) = self.wait() {
                // Never a yes: a run that cannot wait for its answer has
                // nobody it can hear.
                warn!(%error, "the wait for an answer failed, which is read as nobody there");
                return Answered::Nobody;
            }
        }
    }

    /// Wait until a front end that is there has written something, or has
    /// left.
    fn wait(&self) -> io::Result<()> {
        let fronts = [
            self.stdin.as_ref(),
            self.road.as_ref().map(|road| &road.front),
        ];
        let mut waited: Vec<PollFd> = fronts
            .iter()
            .flatten()
            .map(|front| PollFd::new(front.file.as_fd(), PollFlags::POLLIN))
            .collect();
        match poll(&mut waited, PollTimeout::NONE) {
            Ok(_) | Err(Errno::EINTR) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

/// What one look at a front end's lines gave.
enum Took {
    /// An answer to the ask.
    Answer(Answered),

    /// No answer yet, and someone holds it open.
    Open,

    /// No answer, and nobody holds it open.
    Closed,
}

/// One file that answers are read from: the worker's stdin, or the read
/// end of a road.
struct Front {
    file: File,

    /// What was read and is not yet a whole line.
    buffered: Vec<u8>,

    /// Whether a read of `file` waits where nothing is there to read: the
    /// worker's stdin does, and a road's read end does not.
    waits: bool,
}

impl Front {
    /// A file whose read waits, so it is read only once it is ready.
    fn waited_for(file: File) -> Self {
        Self {
            file,
            buffered: Vec::new(),
            waits: true,
        }
    }

    /// A file whose read never waits.
    fn unwaited(file: File) -> Self {
        Self {
            file,
            buffered: Vec::new(),
            waits: false,
        }
    }

    /// Read what is there now, with no wait, and say what it gave of the
    /// ask of `resource_epoch`.
    fn take(&mut self, resource_epoch: usize) -> Took {
        loop {
            if let Some(answer) = answer_in(&mut self.buffered, resource_epoch) {
                return Took::Answer(answer);
            }
            let mut chunk = [0; LINE_MAX];
            match self.read_now(&mut chunk) {
                Ok(Some(0)) => return Took::Closed,
                Ok(Some(read)) => self.buffered.extend_from_slice(&chunk[..read]),
                Ok(None) => return Took::Open,
                Err(error) => {
                    warn!(%error, "answers cannot be read, which is read as nobody there");
                    return Took::Closed;
                }
            }
        }
    }

    /// One read that does not wait: how many bytes it gave, with 0 for a
    /// file nobody holds open to write, or `None` where nothing is there
    /// to read now and someone does.
    fn read_now(&mut self, chunk: &mut [u8]) -> io::Result<Option<usize>> {
        if self.waits {
            let mut ready = [PollFd::new(self.file.as_fd(), PollFlags::POLLIN)];
            match poll(&mut ready, PollTimeout::ZERO) {
                Ok(0) | Err(Errno::EINTR) => return Ok(None),
                Ok(_) => {}
                Err(error) => return Err(error.into()),
            }
        }
        match self.file.read(chunk) {
            Ok(read) => Ok(Some(read)),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

/// Take the whole lines out of `buffered`, in order, as far as the first
/// that answers the ask of `resource_epoch`, and return that answer.
///
/// A line that names another ask is dropped. A line that is no answer is a
/// no: consent is explicit, and anything else is not consent. So is a line
/// longer than [`LINE_MAX`], whether its newline is in yet or not, so that
/// what a line is read as never turns on how many reads it came in.
fn answer_in(buffered: &mut Vec<u8>, resource_epoch: usize) -> Option<Answered> {
    let too_long = || {
        warn!("a line a front end wrote is longer than an answer can be, which is read as a no");
        Some(Answered::No)
    };
    loop {
        let Some(newline) = buffered.iter().position(|byte| *byte == b'\n') else {
            if buffered.len() >= LINE_MAX {
                buffered.clear();
                return too_long();
            }
            return None;
        };
        let line: Vec<u8> = buffered.drain(..=newline).collect();
        if line.len() > LINE_MAX {
            return too_long();
        }
        match serde_json::from_slice::<AskAnswer>(&line) {
            Ok(answer) if answer.resource_epoch == resource_epoch => {
                return Some(match answer.action {
                    AckAction::Apply => Answered::Yes,
                    AckAction::Abort => Answered::No,
                });
            }
            Ok(answer) => debug!(
                answers = answer.resource_epoch,
                asked = resource_epoch,
                "dropped an answer to another ask than the one the run stands at"
            ),
            Err(error) => {
                let line = String::from_utf8_lossy(&line);
                warn!(line = %line.trim(), %error, "a line a front end wrote is no answer, which is read as a no");
                return Some(Answered::No);
            }
        }
    }
}

/// The road of one run: the FIFO a front end that attached after the
/// run's start writes its answers into. The run holds its read end from
/// its start to its end, and removes the FIFO as this is dropped.
pub(crate) struct Road {
    path: PathBuf,
    front: Front,
}

impl Road {
    /// Make the road of the apply `run` in the records' directory `dir`,
    /// which the run has made sure is its user's alone, and open it to
    /// read.
    ///
    /// First every road in `dir` is removed. One apply is in flight at a
    /// time, and only an apply has a road, so any that is there was left
    /// by a run that was killed.
    pub(crate) fn open(dir: &Path, run: &RunName) -> Result<Self, AnswersError> {
        clear_left(dir)?;
        let path = road_path(dir, run);
        let made = mkfifo(&path, Mode::S_IRUSR | Mode::S_IWUSR)
            .map_err(io::Error::from)
            .and_then(|()| open_to_read(&path));
        match made {
            Ok(file) => Ok(Self {
                path,
                front: Front::unwaited(file),
            }),
            Err(source) => Err(AnswersError::Make { path, source }),
        }
    }

    /// As [`Front::take`]. A road that every front end has left is opened
    /// again, so that the next wait on it is for the next front end, and
    /// does not return at once for the ones that have gone (poll(2): a
    /// FIFO's read end keeps `POLLHUP` once its last writer has closed).
    /// `Err` is a road that could not be opened again.
    fn take(&mut self, resource_epoch: usize) -> io::Result<Took> {
        let took = self.front.take(resource_epoch);
        if let Took::Closed = took {
            // What was read with no newline before every front end was
            // seen gone is no line, and is dropped. It is no rule that two
            // writers' bytes never join: a part of a line that is still in
            // the pipe when the next writer writes does join that writer's
            // line, since a FIFO does not tell its writers apart.
            self.front.buffered.clear();
            // The new read end is opened before the old one is closed, so
            // the FIFO is never without a reader, and what a front end
            // wrote meanwhile is still there to read.
            self.front.file = open_to_read(&self.path)?;
        }
        Ok(took)
    }
}

impl Drop for Road {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            debug!(road = %self.path.display(), %error, "the run's road was not removed");
        }
    }
}

/// Open the FIFO at `path` to read, with reads that never wait. The open
/// does not wait for a front end either.
fn open_to_read(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
}

/// Remove every road in `dir`.
fn clear_left(dir: &Path) -> Result<(), AnswersError> {
    let unread = |source| AnswersError::ReadDir {
        dir: dir.to_owned(),
        source,
    };
    for entry in std::fs::read_dir(dir).map_err(unread)? {
        let entry = entry.map_err(unread)?;
        let is_road = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_suffix(ROAD_SUFFIX))
            .is_some_and(|name| name.parse::<RunName>().is_ok());
        if !is_road {
            continue;
        }
        let path = entry.path();
        match std::fs::remove_file(&path) {
            Ok(()) => debug!(road = %path.display(), "removed the road a run that was killed left"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(AnswersError::Clear { path, source }),
        }
    }
    Ok(())
}

/// Attach to the run `run` as a front end that answers: open its road in
/// `dir` to write, which is what the run reads as someone there. `None`
/// where the run has no road, or no run reads it: a run that asks nothing,
/// one that is over, or one that has not made its road yet.
///
/// The caller has made sure that `dir` is this user's alone.
pub(crate) fn attach(dir: &Path, run: &RunName) -> io::Result<Option<File>> {
    let path = road_path(dir, run);
    // The open does not wait for a reader: with none it is refused, as a
    // road whose run has gone (`ENXIO`, fifo(7)).
    let opened = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(&path);
    let road = match opened {
        Ok(road) => road,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ENXIO) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if !road.metadata()?.file_type().is_fifo() {
        return Err(io::Error::other(format!(
            "{} is no FIFO, so it is no run's road",
            path.display()
        )));
    }
    // A write waits for the run to read, where the road is full: an
    // answer is never dropped on the way.
    fcntl(&road, FcntlArg::F_SETFL(OFlag::empty()))?;
    Ok(Some(road))
}

/// What a line too long to be an answer is passed on as: a line that is no
/// answer, so the run reads it as a no.
const TOO_LONG: &[u8] = b"a line too long to be an answer\n";

/// Pass each line of `from` on into `road`, one write a line, until `from`
/// ends or the run reads the road no more. Then the road is closed, which
/// is how the run learns that this front end has left.
///
/// A line is one once its newline is in: what `from` ends on with none is
/// passed on no more than the run's own stdin would read it. A line of
/// more than [`LINE_MAX`] bytes is passed on as [`TOO_LONG`] and nothing
/// of it, so no part of it reads as an answer. So is what `from` ends on
/// where that is longer, as the run's own stdin reads it as a no.
pub(crate) fn pass_on(from: impl Read, mut road: File) {
    let mut from = io::BufReader::new(from);
    let mut line = Vec::new();
    loop {
        line.clear();
        match read_line(&mut from, &mut line) {
            Ok(Line::Whole) => {}
            Ok(Line::TooLong) => {
                line.clear();
                line.extend_from_slice(TOO_LONG);
            }
            Ok(Line::None) => return,
            Err(error) => {
                debug!(%error, "the front end's stdin cannot be read, so its road is closed");
                return;
            }
        }
        if let Err(error) = road.write_all(&line) {
            debug!(%error, "the run reads its road no more");
            return;
        }
    }
}

/// What [`read_line`] read.
enum Line {
    /// A whole line, with its newline, of [`LINE_MAX`] bytes at most.
    Whole,

    /// A line longer than that, read to its end, or to the end of what
    /// there is to read, and kept nowhere.
    TooLong,

    /// The end, with no whole line before it.
    None,
}

/// Read the next line of `from` into `line`, which is empty, with no more
/// than [`LINE_MAX`] bytes held at a time.
fn read_line(from: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<Line> {
    from.take(LINE_MAX as u64).read_until(b'\n', line)?;
    if line.ends_with(b"\n") {
        return Ok(Line::Whole);
    }
    if line.len() < LINE_MAX {
        return Ok(Line::None);
    }
    // Too long: read on to the line's end, a piece at a time.
    loop {
        line.clear();
        let read = from.take(LINE_MAX as u64).read_until(b'\n', line)?;
        if line.ends_with(b"\n") || read < LINE_MAX {
            return Ok(Line::TooLong);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io::PipeWriter, os::unix::fs::MetadataExt, time::Duration};

    use jiff::Timestamp;
    use tempfile::TempDir;

    use lusid_apply_stdio::RunKind;

    use super::*;

    /// How long an ask may wait in a test. Each is answered at once, so
    /// only one that hangs meets it.
    const BUDGET: Duration = Duration::from_secs(300);

    /// The answers of a run under test, with every ask bounded: an ask
    /// that hangs fails its test within [`BUDGET`], and does not hang the
    /// suite. The ask is made on a thread of its own, which hands the
    /// answers back with what it was given.
    struct Bounded(Option<Answers>);

    impl Bounded {
        fn yes() -> Self {
            Self(Some(Answers::yes()))
        }

        fn of(stdin: Option<File>, road: Option<Road>) -> Self {
            Self(Some(Answers::of(stdin, road)))
        }

        fn next(&mut self, resource_epoch: usize) -> Answered {
            let mut answers = self.0.take().expect("the last ask handed the answers back");
            let (done, waited) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let answered = answers.next(resource_epoch);
                let _ = done.send((answers, answered));
            });
            let (answers, answered) = waited
                .recv_timeout(BUDGET)
                .unwrap_or_else(|_| panic!("the ask had no answer after {BUDGET:?}"));
            self.0 = Some(answers);
            answered
        }

        /// Whether the run still reads its road.
        fn reads_its_road(&self) -> bool {
            let answers = self
                .0
                .as_ref()
                .expect("the last ask handed the answers back");
            answers.road.is_some()
        }
    }

    const YES: &str = "{\"resource_epoch\":1,\"action\":\"apply\"}\n";
    const NO: &str = "{\"resource_epoch\":1,\"action\":\"abort\"}\n";

    fn run_name() -> RunName {
        let began: Timestamp = "2026-12-06T02:36:43.123Z".parse().unwrap();
        RunName::after(None, began, RunKind::Apply).unwrap()
    }

    /// A stand-in for the worker's stdin: what the test writes into the
    /// writer, the run reads as whoever started it.
    fn starter() -> (File, PipeWriter) {
        let (read, write) = io::pipe().unwrap();
        (File::from(std::os::fd::OwnedFd::from(read)), write)
    }

    /// The answers of a run whose starter answers, and that has no road.
    fn answered_by_its_starter() -> (Bounded, PipeWriter) {
        let (stdin, starter) = starter();
        (Bounded::of(Some(stdin), None), starter)
    }

    #[test]
    fn under_yes_every_ask_is_answered_yes_and_nothing_is_read() {
        let mut answers = Bounded::yes();
        assert_eq!(answers.next(0), Answered::Yes);
        assert_eq!(answers.next(1), Answered::Yes);
    }

    #[test]
    fn an_ask_with_no_stdin_that_answers_and_no_road_finds_nobody() {
        assert_eq!(Bounded::of(None, None).next(1), Answered::Nobody);
    }

    #[test]
    fn a_yes_and_a_no_on_the_starter_s_stdin_each_answer_the_ask_they_name() {
        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(YES.as_bytes()).unwrap();
        assert_eq!(answers.next(1), Answered::Yes);

        starter
            .write_all(b"{\"resource_epoch\":2,\"action\":\"abort\"}\n")
            .unwrap();
        assert_eq!(answers.next(2), Answered::No);
    }

    /// The starter was there, and leaves before it answers: nobody is
    /// there, which is no answer and so no abort.
    #[test]
    fn a_starter_that_closes_its_stdin_with_no_answer_leaves_nobody_there() {
        let (mut answers, starter) = answered_by_its_starter();
        drop(starter);
        assert_eq!(answers.next(1), Answered::Nobody);
        // And it stays gone.
        assert_eq!(answers.next(2), Answered::Nobody);
    }

    /// An answer written just before its front end left still counts.
    #[test]
    fn an_answer_written_before_its_front_end_left_counts() {
        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(YES.as_bytes()).unwrap();
        drop(starter);
        assert_eq!(answers.next(1), Answered::Yes);
    }

    /// A yes that names an earlier ask approves nothing of this one: it is
    /// dropped, and the ask waits on.
    #[test]
    fn an_answer_to_another_ask_is_dropped_and_approves_nothing() {
        let (mut answers, mut starter) = answered_by_its_starter();
        starter
            .write_all(b"{\"resource_epoch\":0,\"action\":\"apply\"}\n")
            .unwrap();
        drop(starter);
        assert_eq!(answers.next(1), Answered::Nobody);
    }

    #[test]
    fn a_line_that_is_no_answer_is_a_no() {
        for line in [
            "yes\n",
            "{\"action\":\"apply\"}\n",
            "{\"resource_epoch\":1}\n",
            "\n",
        ] {
            let (mut answers, mut starter) = answered_by_its_starter();
            starter.write_all(line.as_bytes()).unwrap();
            assert_eq!(answers.next(1), Answered::No, "{line:?}");
        }
    }

    #[test]
    fn what_is_longer_than_a_line_can_be_is_a_no() {
        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(&vec![b' '; LINE_MAX]).unwrap();
        assert_eq!(answers.next(1), Answered::No);
    }

    /// A yes padded past the longest size is a no on the worker's stdin
    /// too, in however many reads it comes: here whole, and in two pieces
    /// of which the first is short, read apart.
    #[test]
    fn a_line_longer_than_a_line_can_be_is_a_no_on_stdin_however_it_is_read() {
        let padded = format!("{:<width$}\n", YES.trim_end(), width = LINE_MAX);
        assert_eq!(padded.len(), LINE_MAX + 1);

        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(padded.as_bytes()).unwrap();
        assert_eq!(answers.next(1), Answered::No);

        let mut buffered = padded.as_bytes()[..100].to_vec();
        assert_eq!(answer_in(&mut buffered, 1), None, "no newline is in yet");
        buffered.extend_from_slice(&padded.as_bytes()[100..]);
        assert_eq!(answer_in(&mut buffered, 1), Some(Answered::No));

        // The longest line that is one is still read.
        let mut longest =
            format!("{:<width$}\n", YES.trim_end(), width = LINE_MAX - 1).into_bytes();
        assert_eq!(longest.len(), LINE_MAX);
        assert_eq!(answer_in(&mut longest, 1), Some(Answered::Yes));
    }

    /// What was read with no newline before the run saw every front end
    /// gone is dropped: here a yes with no newline, an ask that finds
    /// nobody, then a front end whose one line is empty. Bytes that are
    /// still in the pipe when the next writer writes do join its line,
    /// which no reader of a FIFO can prevent.
    #[test]
    fn what_was_read_unended_is_dropped_once_the_run_has_seen_every_front_end_gone() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        let mut left = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        left.write_all(YES.trim_end().as_bytes()).unwrap();
        drop(left);
        assert_eq!(answers.next(1), Answered::Nobody);

        let mut next = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        next.write_all(b"\n").unwrap();
        assert_eq!(answers.next(1), Answered::No);
    }

    /// A run with a road and nobody on it: no front end has attached.
    fn a_road() -> (TempDir, RunName, Road) {
        let dir = TempDir::new().unwrap();
        let run = run_name();
        let road = Road::open(dir.path(), &run).unwrap();
        (dir, run, road)
    }

    #[test]
    fn a_road_nobody_has_opened_finds_nobody_at_each_ask() {
        let (_dir, _run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        assert_eq!(answers.next(1), Answered::Nobody);
        assert_eq!(answers.next(2), Answered::Nobody);
    }

    #[test]
    fn a_front_end_attached_to_the_road_answers_and_one_that_left_is_nobody() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));

        let mut front_end = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        front_end.write_all(YES.as_bytes()).unwrap();
        assert_eq!(answers.next(1), Answered::Yes);

        // It leaves before the next ask, and a second one attaches, which
        // says no.
        drop(front_end);
        assert_eq!(answers.next(2), Answered::Nobody);
        let mut second = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        second
            .write_all(b"{\"resource_epoch\":3,\"action\":\"abort\"}\n")
            .unwrap();
        assert_eq!(answers.next(3), Answered::No);
    }

    /// Two front ends that answer: the first answer read counts, and the
    /// other's, which names the same ask, approves nothing of the next.
    #[test]
    fn of_two_front_ends_the_first_answer_counts_and_the_late_one_is_dropped() {
        let (dir, run, road) = a_road();
        let (stdin, mut starter) = starter();
        let mut answers = Bounded::of(Some(stdin), Some(road));
        let mut later = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");

        starter.write_all(NO.as_bytes()).unwrap();
        later.write_all(YES.as_bytes()).unwrap();
        assert_eq!(answers.next(1), Answered::No, "the starter's is read first");

        // The late yes to ask 1 is still on the road at ask 2.
        drop(starter);
        drop(later);
        assert_eq!(answers.next(2), Answered::Nobody);
    }

    /// Whoever is there answers while the ask waits: here the answer comes
    /// from another thread, after the wait has begun or before it.
    #[test]
    fn an_ask_waits_for_a_front_end_that_is_there_and_takes_its_answer() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        let mut front_end = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        let answering = std::thread::spawn(move || {
            front_end.write_all(YES.as_bytes()).unwrap();
            front_end
        });
        assert_eq!(answers.next(1), Answered::Yes);
        drop(answering.join().unwrap());
    }

    /// The starter leaves while a front end on the road is still there, so
    /// the ask waits on for that one.
    #[test]
    fn an_ask_one_front_end_left_still_waits_for_the_other() {
        let (dir, run, road) = a_road();
        let (stdin, starter) = starter();
        let mut answers = Bounded::of(Some(stdin), Some(road));
        let mut later = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        drop(starter);
        let answering = std::thread::spawn(move || {
            later.write_all(YES.as_bytes()).unwrap();
            later
        });
        assert_eq!(answers.next(1), Answered::Yes);
        drop(answering.join().unwrap());
    }

    /// What a test that runs as one user can read of how the road is
    /// closed: a FIFO of this user's, that only its owner may open.
    #[test]
    fn a_road_is_a_fifo_of_this_user_s_that_only_its_owner_may_open_and_is_removed_with_its_run() {
        let (dir, run, road) = a_road();
        let path = road_path(dir.path(), &run);
        let found = std::fs::symlink_metadata(&path).unwrap();
        assert!(found.file_type().is_fifo());
        assert_eq!(found.mode() & 0o7777, 0o600);
        assert_eq!(found.uid(), nix::unistd::geteuid().as_raw());

        drop(road);
        assert!(!path.exists());
        // A run that is over has no road to attach to.
        assert!(attach(dir.path(), &run).unwrap().is_none());
    }

    /// A road a killed run left has no reader, so nobody attaches to it,
    /// and the next apply's road takes its place.
    #[test]
    fn a_road_left_by_a_killed_run_takes_no_front_end_and_is_removed_as_the_next_road_is_made() {
        let dir = TempDir::new().unwrap();
        let killed = run_name();
        let left = road_path(dir.path(), &killed);
        mkfifo(&left, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
        assert!(attach(dir.path(), &killed).unwrap().is_none());
        // A file that is no road is left as it is.
        let beside = dir.path().join("notes.answers");
        std::fs::write(&beside, "").unwrap();

        let next = killed.later(RunKind::Apply).unwrap();
        let _road = Road::open(dir.path(), &next).unwrap();
        assert!(!left.exists());
        assert!(beside.exists());
        assert!(road_path(dir.path(), &next).exists());
    }

    /// The reading worker passes its stdin on a line at a time, and closes
    /// the road when its stdin ends: the run then finds nobody. What the
    /// stdin ends on with no newline is no line, as on the run's own stdin.
    #[test]
    fn lines_passed_on_reach_the_run_and_the_end_of_them_leaves_nobody_there() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        let front_end = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");

        let stdin = "{\"resource_epoch\":0,\"action\":\"apply\"}\n\
                     {\"resource_epoch\":1,\"action\":\"apply\"}\n\
                     {\"resource_epoch\":2,\"action\":\"apply\"}";
        pass_on(stdin.as_bytes(), front_end);

        assert_eq!(answers.next(1), Answered::Yes);
        assert_eq!(answers.next(2), Answered::Nobody);
    }

    /// A line of the longest size a line may have is passed on whole, and
    /// as one line.
    #[test]
    fn a_line_of_the_longest_size_is_passed_on_whole() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        let front_end = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        let padded = format!("{:<width$}\n", YES.trim_end(), width = LINE_MAX - 1);
        assert_eq!(padded.len(), LINE_MAX);
        pass_on(format!("{padded}{NO}").as_bytes(), front_end);

        assert_eq!(answers.next(1), Answered::Yes);
        // Nothing of the first line is left over as a line of its own: the
        // next line read is the no, which names another ask than 2.
        assert_eq!(answers.next(2), Answered::Nobody);
    }

    /// A line too long to pass on whole is a no, whatever it begins with:
    /// here a yes, padded past the longest size, which would read as a yes
    /// were its first part passed on. Nothing of it is passed on, so the
    /// line after it is read as itself.
    #[test]
    fn a_line_too_long_to_pass_on_is_a_no_though_it_begins_with_a_yes_and_no_part_of_it_is_a_line()
    {
        for long in [LINE_MAX, LINE_MAX + 1, LINE_MAX * 3] {
            let (dir, run, road) = a_road();
            let mut answers = Bounded::of(None, Some(road));
            let front_end = attach(dir.path(), &run)
                .unwrap()
                .expect("a road to attach to");
            let padded = format!("{:<long$}junk\n", YES.trim_end());
            let next = "{\"resource_epoch\":2,\"action\":\"apply\"}\n";
            pass_on(format!("{padded}{next}").as_bytes(), front_end);

            assert_eq!(answers.next(1), Answered::No, "{long} bytes and more");
            assert_eq!(answers.next(2), Answered::Yes, "{long} bytes and more");
        }
    }

    /// What a stdin ends on with no newline, where that is longer than a
    /// line can be, is a no by either door: the run's own stdin reads it
    /// so, and the reading worker passes it on as a line that is no answer.
    #[test]
    fn what_a_stdin_ends_on_unended_and_too_long_is_a_no_by_either_door() {
        let unended = format!("{:<width$}", YES.trim_end(), width = LINE_MAX + 1);

        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(unended.as_bytes()).unwrap();
        drop(starter);
        assert_eq!(answers.next(1), Answered::No);

        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        let front_end = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        pass_on(unended.as_bytes(), front_end);
        assert_eq!(answers.next(1), Answered::No);
    }

    /// A front end is there as the ask begins to wait, and leaves from
    /// another thread: whichever comes first, nobody is left.
    #[test]
    fn a_front_end_that_leaves_while_the_ask_waits_leaves_nobody_there() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        let front_end = attach(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        let leaving = std::thread::spawn(move || drop(front_end));
        assert_eq!(answers.next(1), Answered::Nobody);
        leaving.join().unwrap();
    }

    /// A road that is gone from under its run cannot be opened again, so no
    /// wait on it could end: the run reads it no more.
    #[test]
    fn a_road_that_cannot_be_opened_again_is_read_no_more() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        std::fs::remove_file(road_path(dir.path(), &run)).unwrap();

        assert_eq!(answers.next(1), Answered::Nobody);
        assert!(!answers.reads_its_road());
        assert_eq!(answers.next(2), Answered::Nobody);
    }
}
