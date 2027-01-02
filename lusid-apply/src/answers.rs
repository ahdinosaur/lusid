//! The road an answer travels, and a cancel: how a yes, a no or a cancel
//! gets from a front end to the run. See the crate README, "Who answers
//! an ask" and "Canceling a run".
//!
//! A run asks by writing [`AppUpdate::EpochReady`](lusid_apply_stdio::AppUpdate::EpochReady),
//! and then looks who is there to answer. A front end is there while it
//! holds one of two things open:
//!
//! - **The run's own stdin**, where the worker was started with
//!   `--answers`: whoever started the run reads its stream from the first
//!   line and can show an ask. It is there until that stdin closes.
//! - **The run's road**, where it was started later: a FIFO beside the
//!   run's record on Linux and on a Mac, and a named pipe on Windows. A
//!   worker in its reading mode, started with `--answers` to follow the
//!   run from its start, opens the road to write and passes each line of
//!   its own stdin on ([`attach`]). It is there until that worker's stdin
//!   closes, or the worker ends.
//!
//! An answer is one line, an [`AskAnswer`], which names the ask it answers
//! by that ask's token: what the run made up at random as it asked
//! ([`ask_token`]), and wrote in the `EpochReady`. So an answer is written
//! only by what has read the ask. The first that holds the token of the
//! ask the run stands at counts. One that holds another is dropped, so a
//! line written unseen approves nothing, and nor does an answer that comes
//! late, of a later ask. A line that is no answer is a no, and a line that
//! holds no token, or a key more than its token and its yes or no, is no
//! answer.
//!
//! One ask is no ask about a change: the password's, which `sudo` makes of
//! the run ([`Wants::Password`]). Its answer is a [`SudoPassword`] line that
//! holds its token, and a no to it is an answer that says `abort`. A yes
//! is no password, so `--yes` answers no such ask: the run reads its doors
//! for it as any run does. No line a front end wrote is logged, whatever it
//! reads as: any of them may hold a password, one that does not parse and
//! one that came while no ask stood among them. A line's bytes are zeroed
//! once it is read.
//!
//! A cancel is one line too, a [`CancelRun`], which names no ask
//! ([`cancel`]). The run reads both doors from its start to its end, on a
//! thread of its own ([`Listener`]), so a cancel is heard wherever the run
//! stands, and a front end's write never waits on the run. What is read
//! while no ask stands and is no cancel is dropped, and kept for no later
//! ask. An ask stands from just before its `EpochReady` is written.
//!
//! A FIFO does not tell its writers apart. The reading worker writes each
//! line in one write, and a write of `PIPE_BUF` bytes at most reaches the
//! road whole. On Linux that is every line a line can be, so the lines of
//! front ends that came by the road never mix. On macOS it is 512 bytes,
//! which holds every answer and every cancel: there only a password's
//! line can be longer, and one that is may mix with a line another front
//! end writes at the same moment, and then reads as no answer. A process
//! of the run's user that writes the road by hand can write a part of a
//! line, and that part joins what is written next.
//!
//! Windows has no FIFO, so a run's road there is a named pipe, named for
//! the records' directory and the run ([`pipe_name`]). Each front end
//! opens an instance of its own, so the lines of two never mix, and the
//! run makes the next instance as one is taken. A pipe is no file: it
//! goes with the handles on it, so a run that ended or was killed leaves
//! no road to clear. The run reads its starter's stdin where that is a
//! pipe, which is what a program that starts the worker hands it, and
//! reads any other stdin as nobody there.
//!
//! An open door says that a process holds it, and nothing of whether a
//! person is behind it: over SSH the holder is the server's session, and a
//! screen left open holds its door for as long as it is up. So an ask
//! stands for [`ASK_LIMIT`] from when it was written and no longer,
//! whoever is watching, and no line a front end writes lengthens it. A run
//! holds its machine's one apply while it asks.
//!
//! Where nobody is there when the run looks, or everyone who was has left
//! before an answer came, or the time has run out, the ask is unanswered,
//! and the run ends as one that needs approval.
//!
//! That a front end left the road is learned by a look, which reads the
//! road: a read says that nobody holds it. A Mac's wait between two looks
//! does not tell a leaving by the road. So on Linux and on a Mac the wait
//! at an ask ends after [`LOOK_AGAIN`] at the latest, and the run looks
//! again.
//!
//! Whoever can write on the road can approve a change to this machine, and
//! can stop a run. The road is a FIFO of mode `0600` in the records'
//! directory, which is the worker's user's alone, so the user the run is
//! as, and root, can open it and nobody else. On Windows the pipe is
//! made with an access list of one entry, which allows the account the
//! run is as and no other ([`alone_text`]), and refuses a client on
//! another machine. A standard user's process can make a pipe under a
//! road's name, so a reading worker holds the pipe it opened to that
//! account's alone, by its owner and its list, before it writes a byte
//! ([`attach`]), and opens it so that the pipe's maker cannot act as it.
//!
//! The run reads only the road it made, in the directory it checked. It
//! holds that directory open ([`Held`]), and opens and removes the road
//! through what it holds, never by a path: a user who can write a
//! directory above the records' can put a directory of their own at the
//! path, and a road of their own in it, and the run reads nothing of it.
//! A reading worker attaches the same way ([`attach`]).
//!
//! How the FIFO is made differs by system ([`make_fifo`]). On Linux it is
//! made through the held directory too. macOS's `mkfifoat` is not in
//! `nix`, so there it is made by its path, and then opened through the
//! held directory as on Linux: where the path leads to another directory
//! by then, the run finds no road in its own and ends before it reads
//! anything.

#[cfg(unix)]
use std::fs::Metadata;
#[cfg(unix)]
use std::os::{
    fd::AsFd,
    unix::fs::{FileTypeExt, MetadataExt},
};
use std::{
    fs::File,
    io::{self, BufRead, PipeReader, PipeWriter, Read, Write},
    path::PathBuf,
    sync::mpsc,
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[cfg(unix)]
use nix::{
    errno::Errno,
    fcntl::{AtFlags, FcntlArg, OFlag, fcntl, openat},
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::stat::{Mode, fstatat},
    unistd::{UnlinkatFlags, geteuid, mkfifo, unlinkat},
};
use secrecy::{
    ExposeSecret,
    zeroize::{Zeroize, Zeroizing},
};
#[cfg(any(windows, test))]
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::{oneshot, watch};
use tracing::{debug, info, warn};

use lusid_apply_stdio::{
    ASK_LIMIT, AckAction, AskAnswer, AskToken, CancelRun, RunName, SudoPassword,
};
use lusid_secrets::Secret;
#[cfg(unix)]
use lusid_system::OsKind;

use crate::record::Held;

/// What a road's file name ends in, after the run's name.
#[cfg(unix)]
const ROAD_SUFFIX: &str = ".answers";

/// The most bytes a line holds, its newline among them: the length
/// `lusid-apply-stdio` names, which a front end holds its lines to. A
/// longer line is no answer, on the road and on the worker's stdin alike,
/// however it was read.
const LINE_MAX: usize = lusid_apply_stdio::LINE_MAX;

// On Linux a write of a whole line reaches a FIFO whole (`PIPE_BUF`,
// pipe(7)), so two front ends' lines never mix on the road. macOS's
// `PIPE_BUF` is 512, which the module's page speaks of.
#[cfg(target_os = "linux")]
const _: () = assert!(LINE_MAX == nix::libc::PIPE_BUF);

/// The name of the road of the run `run`, in the records' directory. It
/// is built from a [`RunName`] alone, as a record's is, so it names a file
/// of that directory itself.
#[cfg(unix)]
fn road_name(run: &RunName) -> String {
    format!("{run}{ROAD_SUFFIX}")
}

/// The name of the pipe that is the road of the run `run` on Windows,
/// whose records' directory lies at `dir`, as the system names it from
/// the open directory: `\\.\pipe\lusid-road-`, then 32 hex digits of the
/// SHA-256 of `dir`, a `-` and the run's name.
///
/// Every pipe of a machine has its name in one place, whoever made it.
/// A run's name is unique in its records' directory alone, so the name
/// holds the directory too: two accounts' runs that begin in one
/// millisecond have two roads, and so have two runs under two state
/// directories, as a suite's are. The run and the worker that reads its
/// records each open that directory itself and are given the same path
/// for it, with every link on the way followed.
///
/// The name is no secret and is not held to be unguessable: what closes
/// the road is its access list, and what a reader of the name is held
/// to is the owner and the list of the pipe it opened.
#[cfg(any(windows, test))]
fn pipe_name(dir: &str, run: &RunName) -> String {
    let of_the_directory: String = Sha256::digest(dir.as_bytes())
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(r"\\.\pipe\lusid-road-{of_the_directory}-{run}")
}

/// The security a run's road is made with on Windows, as the text the
/// system reads one from: a list of one entry, which allows `account`,
/// a SID as text, every right to the pipe, and takes nothing from
/// anywhere else. So no other account opens either end. The pipe's
/// owner is whoever the system gives a thing this process makes.
///
/// Every right holds the right to make an instance of the pipe, and so
/// to serve its name (`FILE_CREATE_PIPE_INSTANCE`, which is the bit of
/// `FILE_APPEND_DATA` in `winnt.h`, and so in `FILE_GENERIC_WRITE`). The
/// run and its front ends are one account, so the entry allows it every
/// right. Microsoft's page of a pipe's rights says to give the single
/// rights in place of the generic one for that cause, and nothing is
/// narrowed here.
#[cfg(any(windows, test))]
fn alone_text(account: &str) -> String {
    format!("D:P(A;;GA;;;{account})")
}

/// Why a run cannot be answered: its road could not be made or cannot be
/// listened on, or an ask of it could not be given a token.
///
/// The run does not go on without its road: a front end that attached
/// later could not answer, nobody could cancel the run, and neither would
/// know. Each error of the road names the directory or the file, and
/// comes before anything of the plan is read. [`AnswersError::Token`]
/// comes later, at an ask.
#[derive(Error, Debug)]
pub enum AnswersError {
    /// The records' directory cannot be listed for the roads that runs
    /// which were killed left in it. The run holds the directory open,
    /// and has just made sure of it, so something changed it since: look
    /// at what stands at `dir`, the path the run opened it by, and run
    /// again.
    #[error("the records' directory {} cannot be read for the roads left in it: {source}", dir.display())]
    ReadDir {
        /// The records' directory.
        dir: PathBuf,
        #[source]
        source: io::Error,
    },

    /// A road that a run which was killed left cannot be removed. Remove
    /// what stands at `path` by hand, and run again.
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
    ///
    /// On Windows `path` is the pipe's name. A pipe of that name that
    /// another process made first refuses the making with the system's
    /// error 5: the run takes no pipe it did not make. Run again, which
    /// names another pipe.
    #[error("the road an answer to this run travels, {}, cannot be made: {source}", path.display())]
    Make {
        /// The road's own path.
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The thread that reads the road cannot be started, or the pipe that
    /// wakes it cannot be made: the system is out of threads or of open
    /// files. Run again once it has some to give.
    #[error("the run cannot listen on its road: {0}")]
    Listen(#[source] io::Error),

    /// The system gave no random bytes for an ask's token, so the run
    /// cannot ask: an answer would have nothing to name the ask by. The
    /// ask was not written, and nothing of its epoch was applied. Run
    /// again once the system has randomness to give.
    #[error("the run cannot ask, for want of a token for the ask: {0}")]
    Token(#[source] getrandom::Error),
}

/// A token for one ask, which nothing that has not read the ask could
/// hold: 128 bits from the system's randomness.
pub(crate) fn ask_token() -> Result<AskToken, AnswersError> {
    let mut bytes = [0; AskToken::BYTES];
    getrandom::fill(&mut bytes).map_err(AnswersError::Token)?;
    Ok(AskToken::of(bytes))
}

/// What became of an ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answered {
    /// A front end said yes to it.
    Yes,

    /// A front end said no to it.
    No,

    /// A front end wrote a line that is no answer and no cancel while the
    /// ask stood, which is read as a no: consent is explicit.
    NotAnAnswer,

    /// Nobody was there to answer when the run looked, or everyone who
    /// was has left with no answer.
    Nobody,

    /// The ask has stood for [`ASK_LIMIT`] with no answer. At an ask
    /// about a change a door is open, and whoever holds it has not
    /// answered. At the password's ask a door may be open or none: the run
    /// waited that long for a front end to come and give the password.
    /// The run ends as where nobody was there.
    TimedOut,
}

/// What an ask wants of whoever answers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wants {
    /// A yes or a no to a change: an [`AskAnswer`]. `--yes` answers it.
    Approval,

    /// The password `sudo` asked for: a [`SudoPassword`], or an
    /// [`AskAnswer`] that says `abort`, which refuses one. `--yes` is no
    /// answer to it.
    Password,
}

/// The ask a run stands at, as its front ends' lines are read for it: the
/// token an answer names it by, and what it wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Standing<'ask> {
    token: &'ask AskToken,
    wants: Wants,
}

impl<'ask> Standing<'ask> {
    /// The ask that holds `token` and wants `wants`.
    pub(crate) fn of(token: &'ask AskToken, wants: Wants) -> Self {
        Self { token, wants }
    }
}

/// A password a front end gave, as the run holds it for the moment it
/// takes to hand over. Its bytes are zeroed when the last clone is dropped,
/// and the run's redactor holds one. `Debug` prints nothing of it.
#[derive(Debug, Clone)]
pub(crate) struct Password(pub(crate) Secret);

impl PartialEq for Password {
    fn eq(&self, other: &Self) -> bool {
        self.0.expose_secret() == other.0.expose_secret()
    }
}

impl Eq for Password {}

/// A clock that only goes forward, which the time an ask has stood is
/// read off. The worker's is [`Monotonic`], and a test steps one of its
/// own.
pub(crate) trait Clock: Send {
    /// How long the clock has run.
    fn now(&self) -> Duration;
}

/// The worker's clock: [`Instant`], from when the run began to listen.
///
/// On Linux it does not count the time a machine is suspended
/// (`CLOCK_MONOTONIC`, clock_gettime(2)), so a run on a laptop that sleeps
/// at its ask keeps the ask.
pub(crate) struct Monotonic(Instant);

impl Monotonic {
    /// A clock that starts now.
    pub(crate) fn start() -> Self {
        Self(Instant::now())
    }
}

impl Clock for Monotonic {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// How much is left of the time an ask stands, by a clock that reads
/// `now`, where the ask was written as it read `written`. `None` once the
/// time has run out.
fn left_of_the_ask(written: Duration, now: Duration) -> Option<Duration> {
    ASK_LIMIT
        .checked_sub(now.saturating_sub(written))
        .filter(|left| !left.is_zero())
}

/// What ended one wait on the front ends ([`Answers::attend`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Heard {
    /// The ask that stands was answered, or has nobody to answer it.
    Answered(Answered),

    /// The ask that stands wants a password, and was given this one.
    Password(Password),

    /// A cancel was read.
    Cancel,

    /// The wait was woken: whoever holds the other end of the wake pipe
    /// wrote to it, or closed it.
    Woken,
}

/// Who a run hears from: whoever answers its asks, and whoever cancels it.
pub(crate) struct Answers {
    /// Every ask about a change is answered yes, unseen: `--yes`. An ask
    /// for a password is answered by a front end alone.
    yes: bool,

    /// The stdin the worker was started with, where whoever started it
    /// answers there, until it closes.
    stdin: Option<Front>,

    /// The run's road, where it has one.
    road: Option<Road>,

    /// What the time an ask has stood is read off.
    clock: Box<dyn Clock>,
}

impl Answers {
    /// Every ask about a change is answered yes, and no answer to one is
    /// read. A cancel is still read, and so is the answer to an ask for a
    /// password, which a yes is not: on `stdin`, where whoever started the
    /// worker answers there, and on `road`.
    pub(crate) fn yes(stdin: Option<File>, road: Option<Road>) -> Self {
        Self {
            yes: true,
            stdin: stdin.map(Front::waited_for),
            road,
            // Under `--yes` only the password's ask waits.
            clock: Box::new(Monotonic::start()),
        }
    }

    /// What a run that answers nothing itself hears: on `stdin`, where
    /// whoever started the worker answers there, and on `road`. A run that
    /// asks nothing, as a preview, hears a cancel on its road.
    ///
    /// `clock` is what the time an ask has stood is read off, and
    /// whether that time has run out is worked out from its reading alone.
    pub(crate) fn of(stdin: Option<File>, road: Option<Road>, clock: impl Clock + 'static) -> Self {
        Self {
            yes: false,
            stdin: stdin.map(Front::waited_for),
            road,
            clock: Box::new(clock),
        }
    }

    /// The worker's own stdin, as a file of this process's own to read.
    #[cfg(unix)]
    pub(crate) fn stdin() -> Result<File, AnswersError> {
        let stdin = io::stdin().as_fd().try_clone_to_owned();
        stdin.map(File::from).map_err(AnswersError::Stdin)
    }

    /// Windows's case: the same, through a handle of this process's
    /// own.
    #[cfg(windows)]
    pub(crate) fn stdin() -> Result<File, AnswersError> {
        use std::os::windows::io::AsHandle;

        let stdin = io::stdin().as_handle().try_clone_to_owned();
        stdin.map(File::from).map_err(AnswersError::Stdin)
    }

    /// Read the front ends until something ends the wait. `asked` is the
    /// ask that stands, which the run has just written, and `None` between
    /// asks.
    ///
    /// - A cancel ends it, with or without an ask.
    /// - With an ask: an answer that holds its token, a line that is no
    ///   answer, or nobody there to answer: every door closed, or
    ///   [`ASK_LIMIT`] passed since this call, which the run makes as it
    ///   has written the ask. Nothing a front end writes moves that end.
    /// - The password's ask differs in one thing: where every door is
    ///   closed it still waits, for a front end to attach by the road and
    ///   give the password, and ends only by the time
    ///   ([`Answers::waits_for_a_door`]).
    /// - `wake` becoming readable, or closing, ends it too.
    ///
    /// With no ask, every line that is no cancel is dropped, and kept for
    /// no later ask, and the wait has no limit. The wait blocks, so it is
    /// made off the runtime's own threads.
    pub(crate) fn attend(&mut self, asked: Option<Standing<'_>>, wake: &PipeReader) -> Heard {
        if self.yes && asked.is_some_and(|asked| asked.wants == Wants::Approval) {
            return match self.hear(None) {
                Took::Cancel => Heard::Cancel,
                _ => Heard::Answered(Answered::Yes),
            };
        }
        let written = self.clock.now();
        self.attend_since(asked, written, wake)
    }

    /// As [`Answers::attend`], for an ask that was written as the clock
    /// read `written`.
    fn attend_since(
        &mut self,
        asked: Option<Standing<'_>>,
        written: Duration,
        wake: &PipeReader,
    ) -> Heard {
        loop {
            if let Some(heard) = self.look(asked, written) {
                return heard;
            }
            // The clock may read past the time by now, though the look
            // found some left: the wait then ends at once, and the next
            // look ends the ask. An ask never waits with no limit.
            let left = left_of_the_ask(written, self.clock.now()).unwrap_or(Duration::ZERO);
            let limit = asked.map(|_| left);
            match self.wait(wake, limit) {
                Ok(true) => return Heard::Woken,
                Ok(false) => {}
                Err(error) if asked.is_some() => {
                    // Never a yes: a run that cannot wait for its answer
                    // has nobody it can hear.
                    warn!(%error, "the wait for an answer failed, which is read as nobody there");
                    return Heard::Answered(Answered::Nobody);
                }
                // The listener then waits on the wake pipe alone, by its
                // read of it.
                Err(error) => {
                    warn!(%error, "the wait on the run's front ends failed, so nothing is read from them until the run next looks");
                    return Heard::Woken;
                }
            }
        }
    }

    /// One look at the front ends, with no wait: what ends the wait at
    /// the ask whose token is `asked`, or with no ask standing, and `None`
    /// where the wait goes on. `written` is what the clock read as the ask
    /// was written.
    ///
    /// What was written is read before the clock is, so an answer that is
    /// in counts, however late the run comes to read it.
    fn look(&mut self, asked: Option<Standing<'_>>, written: Duration) -> Option<Heard> {
        match self.hear(asked) {
            Took::Answer(answer) => Some(Heard::Answered(answer)),
            Took::Password(password) => Some(Heard::Password(password)),
            Took::Cancel => Some(Heard::Cancel),
            Took::Closed if asked.is_some_and(|asked| !self.waits_for_a_door(asked)) => {
                Some(Heard::Answered(Answered::Nobody))
            }
            Took::Open | Took::Closed
                if asked.is_some() && left_of_the_ask(written, self.clock.now()).is_none() =>
            {
                info!(
                    limit = ?ASK_LIMIT,
                    "the time ran out: the ask has stood that long with no answer, so it has nobody to answer it"
                );
                Some(Heard::Answered(Answered::TimedOut))
            }
            Took::Open | Took::Closed => None,
        }
    }

    /// Whether the ask `asked` goes on standing where every door is
    /// closed: the password's ask does, for as long as the run has a road
    /// a front end can attach by. A person gives the password at a
    /// terminal, and a run that nobody can type into has nobody there as
    /// it asks, so such a run waits for one to come. An ask about a
    /// change with every door closed has nobody there, with no wait.
    fn waits_for_a_door(&self, asked: Standing<'_>) -> bool {
        asked.wants == Wants::Password && self.road.is_some()
    }

    /// One look at both doors, with no wait: read what is there now, and
    /// say what it gave. [`Took::Open`] where nothing was said and someone
    /// is there, and [`Took::Closed`] where nobody is.
    fn hear(&mut self, asked: Option<Standing<'_>>) -> Took {
        let mut there = false;
        if let Some(stdin) = &mut self.stdin {
            match stdin.take(asked) {
                Took::Open => there = true,
                Took::Closed => {
                    info!("whoever started this run has closed its stdin, and answers no ask more");
                    self.stdin = None;
                }
                said => return said,
            }
        }
        if let Some(road) = &mut self.road {
            match road.take(asked) {
                Ok(Took::Open) => there = true,
                Ok(Took::Closed) => {}
                Ok(said) => return said,
                // A road that cannot be waited on again is read no
                // more: a wait on it would return at once, for good.
                Err(error) => {
                    warn!(road = %road.path().display(), %error, "the road cannot take its next front end, so no front end answers by it from here on, and no cancel comes by it");
                    self.road = None;
                }
            }
        }
        if there { Took::Open } else { Took::Closed }
    }

    /// Wait until a front end that is there has written something, or has
    /// left, or `wake` is readable or closed, which `true` says, or
    /// `limit` has passed, where there is one: what is left of the ask
    /// that stands, and none between asks. This is the one wait of the
    /// run on its front ends.
    ///
    /// At an ask of a run that reads a road it ends sooner, for the run
    /// to look again ([`until_the_next_look`]): a Mac's wait does not
    /// tell a leaving by the road.
    #[cfg(unix)]
    fn wait(&self, wake: &PipeReader, limit: Option<Duration>) -> io::Result<bool> {
        let limit = until_the_next_look(limit, self.road.is_some());
        let fronts = [
            self.stdin.as_ref(),
            self.road.as_ref().map(|road| &road.front),
        ];
        let mut waited = vec![PollFd::new(wake.as_fd(), PollFlags::POLLIN)];
        waited.extend(
            fronts
                .iter()
                .flatten()
                .map(|front| PollFd::new(front.file.as_fd(), PollFlags::POLLIN)),
        );
        match poll(&mut waited, poll_timeout(limit)) {
            Ok(_) => Ok(waited[0].revents().is_some_and(|woken| !woken.is_empty())),
            Err(Errno::EINTR) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Windows's case. No call there waits on two pipes that are not
    /// overlapped, so this looks at each in turn, with no read, and
    /// sleeps [`BETWEEN_LOOKS`] between two looks: at `wake`, at the
    /// starter's stdin, at each instance of the road a front end holds,
    /// and at the one no front end has opened yet.
    ///
    /// With no front end to read, no road and no limit, the one thing
    /// left to wait on is `wake`, and the caller's own read of it is
    /// that wait: this returns at once, as woken.
    #[cfg(windows)]
    fn wait(&self, wake: &PipeReader, limit: Option<Duration>) -> io::Result<bool> {
        let stdin = self.stdin.as_ref().map(|stdin| &stdin.file);
        let road = self.road.as_ref();
        if stdin.is_none() && road.is_none() && limit.is_none() {
            return Ok(true);
        }
        let held = road.into_iter().flat_map(|road| &road.fronts);
        let fronts: Vec<&File> = stdin
            .into_iter()
            .chain(held.map(|front| &front.file))
            .collect();
        let free = road.map(|road| &road.free);
        Ok(waited(wake, &fronts, free, limit)? == Waited::Woken)
    }
}

/// How long Windows's wait sleeps between two looks at its pipes
/// ([`Answers::wait`]): what an answer, a cancel and the run's own look
/// for one each wait at most while the listener waits, and how long a
/// road then stands with no instance for the next front end once one
/// is taken.
#[cfg(windows)]
const BETWEEN_LOOKS: Duration = Duration::from_millis(10);

/// What ended Windows's wait.
#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
enum Waited {
    /// The wake pipe is readable, or closed.
    Woken,

    /// A front end has written something, has left or has come, or the
    /// limit has passed.
    Look,
}

/// Wait until `wake` is readable or closed, or one of `fronts` is, or a
/// front end has opened `free`, the instance of a road that none had,
/// or `limit` has passed, where there is one. Nothing is read from any
/// of them.
#[cfg(windows)]
fn waited(
    wake: &PipeReader,
    fronts: &[&File],
    free: Option<&File>,
    limit: Option<Duration>,
) -> io::Result<Waited> {
    use std::os::windows::io::AsRawHandle;

    let began = Instant::now();
    loop {
        if !matches!(pipe_holds(wake.as_raw_handle())?, Some(0)) {
            return Ok(Waited::Woken);
        }
        for front in fronts {
            if !matches!(pipe_holds(front.as_raw_handle())?, Some(0)) {
                return Ok(Waited::Look);
            }
        }
        if let Some(free) = free
            && is_taken(free)?
        {
            return Ok(Waited::Look);
        }
        let left = match limit {
            Some(limit) => match limit.checked_sub(began.elapsed()) {
                Some(left) if !left.is_zero() => left,
                _ => return Ok(Waited::Look),
            },
            None => BETWEEN_LOOKS,
        };
        std::thread::sleep(left.min(BETWEEN_LOOKS));
    }
}

/// How many bytes the pipe `pipe` holds to read now, with nothing read
/// and no wait, and `None` for one that holds none and whose every
/// writer has closed it (`PeekNamedPipe`, which reads an anonymous pipe
/// too). Anything that is no pipe is an error.
///
/// Read on Windows 11 26H2 on 2026-12-23: an empty pipe gave 0, one
/// with three bytes written gave 3, with its writer closed too, and one
/// read to its end whose writer had closed failed with the system's
/// error 109. The device `NUL` and a file on a disk each failed with 1.
///
/// The call waits behind a read of the same pipe that another thread
/// has out, as any call on a handle that is not overlapped does
/// (`PeekNamedPipe`'s page, Remarks). So the listener is the one reader
/// of each pipe it looks at, and reads one only once it holds something.
#[cfg(windows)]
fn pipe_holds(pipe: std::os::windows::io::RawHandle) -> io::Result<Option<u32>> {
    use windows_sys::Win32::{Foundation::ERROR_BROKEN_PIPE, System::Pipes::PeekNamedPipe};

    let mut holds = 0;
    // SAFETY: the handle is open for as long as its owner is borrowed
    // by the caller. With no buffer the call reads nothing, and writes
    // the count of bytes into `holds`. The pointers that are not asked
    // for are null, as the call allows.
    let peeked = unsafe {
        PeekNamedPipe(
            pipe as windows_sys::Win32::Foundation::HANDLE,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut holds,
            std::ptr::null_mut(),
        )
    };
    if peeked != 0 {
        return Ok(Some(holds));
    }
    let refused = io::Error::last_os_error();
    if refused.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
        Ok(None)
    } else {
        Err(refused)
    }
}

/// Whether a front end has opened `instance`, an instance of a road's
/// pipe that the run made and no front end had: it holds one, or held
/// one that has left.
///
/// Read on Windows 11 26H2 on 2026-12-23: `PeekNamedPipe` on an
/// instance nobody had opened failed with the system's error 230, "the
/// pipe state is invalid". Once a client had opened it the call gave
/// the bytes it held, 0 at first, and once that client had closed it
/// and its bytes were read, error 109.
#[cfg(windows)]
fn is_taken(instance: &File) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::ERROR_BAD_PIPE;

    match pipe_holds(instance.as_raw_handle()) {
        Ok(_) => Ok(true),
        Err(nobody) if nobody.raw_os_error() == Some(ERROR_BAD_PIPE as i32) => Ok(false),
        Err(error) => Err(error),
    }
}

/// How long a run that reads a road waits at an ask before it looks
/// again ([`until_the_next_look`]): how soon, at the latest, it learns
/// that the last front end on the road has left.
///
/// A look reads the road, and a read says that nobody holds it. The wait
/// does not on a Mac: `poll` there says nothing of a FIFO whose last
/// writer closed with nothing written, so a front end that left after the
/// run's look would keep an ask about a change for the rest of
/// [`ASK_LIMIT`]. Linux's `poll` does say it, and a run there looks again
/// all the same: one wait for every Unix. A look costs a read of the
/// road, and an open of it where nobody holds it ([`Road::take`]).
///
/// Between asks the wait has no such end: no ask waits on who is there,
/// and the next ask's first look reads the road.
#[cfg(any(unix, test))]
const LOOK_AGAIN: Duration = Duration::from_millis(100);

/// How long one wait lasts at most, where `limit` is what is left of the
/// ask that stands, and `None` between asks: at an ask of a run that
/// reads a road, no longer than [`LOOK_AGAIN`].
#[cfg(any(unix, test))]
fn until_the_next_look(limit: Option<Duration>, reads_a_road: bool) -> Option<Duration> {
    match limit {
        Some(limit) if reads_a_road => Some(limit.min(LOOK_AGAIN)),
        limit => limit,
    }
}

/// What `poll` is given to wait `limit` at most, and with no limit where
/// there is none. It is rounded up to the next millisecond, so a wait
/// that ends by it ends past the limit, and the run does not spin through
/// the limit's last millisecond.
#[cfg(unix)]
fn poll_timeout(limit: Option<Duration>) -> PollTimeout {
    let Some(limit) = limit else {
        return PollTimeout::NONE;
    };
    let millis = limit.as_millis().saturating_add(1);
    // A longer limit than `poll` takes is waited in parts: the wait ends
    // early, and the run looks at its clock and waits again.
    PollTimeout::try_from(millis).unwrap_or(PollTimeout::MAX)
}

/// What one look at a front end's lines gave.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Took {
    /// An answer to the ask that stands.
    Answer(Answered),

    /// The password the ask that stands wants.
    Password(Password),

    /// A cancel.
    Cancel,

    /// Nothing said, and someone holds it open.
    Open,

    /// Nothing said, and nobody holds it open.
    Closed,
}

/// One file that lines are read from: the worker's stdin, or the read end
/// of a road.
struct Front {
    file: File,

    /// What was read and is not yet a whole line.
    buffered: Vec<u8>,

    /// Whether the line in hand is longer than a line can be, and its
    /// newline is not in yet: what is read up to that newline is the rest
    /// of it, and no line.
    overlong: bool,

    /// Whether a read of `file` waits where nothing is there to read: the
    /// worker's stdin does, and so does an instance of a road's pipe on
    /// Windows. A FIFO's read end does not.
    waits: bool,
}

impl Front {
    /// A file whose read waits, so it is read only once it is ready.
    fn waited_for(file: File) -> Self {
        Self {
            file,
            buffered: Vec::new(),
            overlong: false,
            waits: true,
        }
    }

    /// A file whose read never waits.
    #[cfg(unix)]
    fn unwaited(file: File) -> Self {
        Self {
            file,
            buffered: Vec::new(),
            overlong: false,
            waits: false,
        }
    }

    /// Read what is there now, with no wait, and say what it gave: of the
    /// ask whose token is `asked`, or with no ask standing.
    fn take(&mut self, asked: Option<Standing<'_>>) -> Took {
        loop {
            if let Some(said) = said_in(&mut self.buffered, &mut self.overlong, asked) {
                return said;
            }
            // A line may hold a password, so no copy of one outlives its
            // read.
            let mut chunk = Zeroizing::new([0; LINE_MAX]);
            match self.read_now(chunk.as_mut_slice()) {
                Ok(Some(0)) => return Took::Closed,
                Ok(Some(read)) => self.buffered.extend_from_slice(&chunk[..read]),
                Ok(None) => return Took::Open,
                Err(error) => {
                    warn!(%error, "a front end's lines cannot be read, which is read as nobody there");
                    return Took::Closed;
                }
            }
        }
    }

    /// One read that does not wait: how many bytes it gave, with 0 for a
    /// file nobody holds open to write, or `None` where nothing is there
    /// to read now and someone does.
    ///
    /// Windows: a front end that is waited for is read only where it
    /// is a pipe, which says with no read what it holds
    /// (`pipe_holds`). Anything else, as a console or a file, is an
    /// error, which [`Front::take`] reads as nobody there: never as a
    /// yes.
    fn read_now(&mut self, chunk: &mut [u8]) -> io::Result<Option<usize>> {
        #[cfg(windows)]
        if self.waits {
            use std::os::windows::io::AsRawHandle;

            match pipe_holds(self.file.as_raw_handle())? {
                Some(0) => return Ok(None),
                Some(_) => {}
                None => return Ok(Some(0)),
            }
        }
        #[cfg(unix)]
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
/// that says something to the run, and return what it said: a cancel, or
/// an answer to the ask `asked`. `None` where no line that is in says
/// anything. Never [`Took::Open`] or [`Took::Closed`].
///
/// - A cancel is one whether or not an ask stands.
/// - An answer that holds another token than that of `asked` is dropped,
///   and so is every answer while no ask stands: none is kept for a later
///   ask.
/// - A password's line is the answer to an ask that wants one
///   ([`Wants::Password`]) and holds its token, and is dropped everywhere
///   else. At such an ask an answer that says `abort` is a no, and one
///   that says `apply` is no answer: a yes is no password.
/// - A line that is none of these is a no where an ask stands: consent is
///   explicit, and anything else is not consent. With no ask it is
///   dropped, since outside an ask only a cancel stops a run.
/// - A line longer than [`LINE_MAX`] is neither, whether its newline is in
///   yet or not, so that what a line is read as never turns on how many
///   reads it came in. `overlong` holds that such a line's newline is
///   still to come, so the rest of it is read as no line of its own.
///
/// Nothing of a line is logged but its length, and neither is the error it
/// failed to read with, which can quote the line: a line may hold a
/// password whatever it reads as. Each line is zeroed once it is read, and
/// so is `buffered` once it holds no part of one.
fn said_in(
    buffered: &mut Vec<u8>,
    overlong: &mut bool,
    asked: Option<Standing<'_>>,
) -> Option<Took> {
    let said = said_by_the_lines_of(buffered, overlong, asked);
    if buffered.is_empty() {
        // What a drained line leaves behind in the buffer's spare room.
        buffered.zeroize();
    }
    said
}

/// [`said_in`], less the zeroing of a buffer that was read empty.
fn said_by_the_lines_of(
    buffered: &mut Vec<u8>,
    overlong: &mut bool,
    asked: Option<Standing<'_>>,
) -> Option<Took> {
    loop {
        let line = match buffered.iter().position(|byte| *byte == b'\n') {
            Some(newline) => {
                let line: Zeroizing<Vec<u8>> = Zeroizing::new(buffered.drain(..=newline).collect());
                if std::mem::take(overlong) {
                    continue;
                }
                (line.len() <= LINE_MAX).then_some(line)
            }
            None if *overlong => {
                buffered.zeroize();
                return None;
            }
            None if buffered.len() >= LINE_MAX => {
                buffered.zeroize();
                *overlong = true;
                None
            }
            None => return None,
        };
        let Some(line) = line else {
            match asked {
                Some(Standing {
                    wants: Wants::Password,
                    ..
                }) => warn!(
                    most = LINE_MAX,
                    "a line a front end wrote is longer than a line can be, which is read as a no: a password that makes its line that long cannot be given to a run"
                ),
                Some(_) => warn!(
                    "a line a front end wrote is longer than an answer can be, which is read as a no"
                ),
                None => {
                    warn!(
                        "dropped a line a front end wrote that is longer than a line can be: no ask stands"
                    );
                    continue;
                }
            }
            return Some(Took::Answer(Answered::NotAnAnswer));
        };
        if serde_json::from_slice::<CancelRun>(&line).is_ok() {
            return Some(Took::Cancel);
        }
        let holds = asked.map(|asked| asked.token);
        if let Ok(given) = serde_json::from_slice::<SudoPassword>(&line) {
            match asked {
                Some(Standing {
                    token,
                    wants: Wants::Password,
                }) if given.token == *token => {
                    // One line is what a helper of `sudo` reads, so a
                    // password of two would answer two asks. And `sudo`
                    // takes a password as far as its first carriage
                    // return, seen with sudo 1.9.16p2, and a NUL ends a
                    // string in C: past either, `sudo` would be granted
                    // by another text than the one the redactor holds.
                    if given.password.expose_secret().contains(['\n', '\r', '\0']) {
                        warn!(
                            "a front end gave a password that holds a line end, a carriage return or a NUL, which sudo cannot be handed whole and is read as no answer"
                        );
                        return Some(Took::Answer(Answered::NotAnAnswer));
                    }
                    return Some(Took::Password(Password(Secret::new(given.password))));
                }
                _ => debug!(
                    holds = ?given.token,
                    asked = ?holds,
                    "dropped a password's line that does not hold the token of an ask for a password the run stands at, or that came while none stands"
                ),
            }
            continue;
        }
        match (serde_json::from_slice::<AskAnswer>(&line), asked) {
            (Ok(answer), Some(asked)) if answer.token == *asked.token => {
                return Some(Took::Answer(match (answer.action, asked.wants) {
                    (AckAction::Apply, Wants::Approval) => Answered::Yes,
                    (AckAction::Abort, _) => Answered::No,
                    (AckAction::Apply, Wants::Password) => {
                        warn!(
                            "a front end said yes to the ask for a password, which is no password and is read as a no"
                        );
                        Answered::NotAnAnswer
                    }
                }));
            }
            (Ok(answer), _) => debug!(
                holds = ?answer.token,
                asked = ?holds,
                "dropped an answer that does not hold the token of the ask the run stands at, or that came while none stands"
            ),
            (Err(_), Some(_)) => {
                warn!(
                    bytes = line.len(),
                    "a line a front end wrote is no answer, which is read as a no"
                );
                return Some(Took::Answer(Answered::NotAnAnswer));
            }
            (Err(_), None) => {
                warn!(
                    bytes = line.len(),
                    "dropped a line a front end wrote that is no answer and no cancel: no ask stands"
                );
            }
        }
    }
}

/// The road of one run: the FIFO a front end that attached after the
/// run's start writes its answers into, and a cancel is written into. The
/// run holds its read end from its start to its end, and removes the FIFO
/// as this is dropped.
#[cfg(unix)]
pub(crate) struct Road {
    /// The records' directory the road was made in, held open since it
    /// was checked. The road is opened again and removed through this.
    dir: Held,

    /// The road's name in `dir`.
    name: String,

    /// The device and the inode of the FIFO this run made, which every
    /// later open of the road is held to.
    made: (u64, u64),

    front: Front,
}

#[cfg(unix)]
impl Road {
    /// Make the road of the run `run` in the records' directory `dir`,
    /// and open it to read.
    ///
    /// `dir` is the directory the run holds, the one it began its record
    /// through, and the road keeps it: the road is made in what was
    /// checked as it was opened, and what the road's name then opens is
    /// checked to be a road ([`held_as_a_road`]).
    ///
    /// First every road in the directory whose run is not in flight is
    /// removed: it was left by a run that was killed.
    pub(crate) fn open(dir: Held, run: &RunName) -> Result<Self, AnswersError> {
        Self::open_on(OsKind::BUILT_FOR, dir, run)
    }

    /// As [`Road::open`], with the FIFO made as the system `os` makes it
    /// ([`make_fifo`]).
    fn open_on(os: OsKind, dir: Held, run: &RunName) -> Result<Self, AnswersError> {
        clear_left(&dir)?;
        let name = road_name(run);
        let made = make_fifo(os, &dir, &name)
            .and_then(|()| open_to_read(&dir, &name))
            .and_then(|file| {
                let found = held_as_a_road(&file, &dir, &name)?;
                Ok((file, (found.dev(), found.ino())))
            });
        match made {
            Ok((file, made)) => Ok(Self {
                dir,
                name,
                made,
                front: Front::unwaited(file),
            }),
            Err(source) => Err(AnswersError::Make {
                path: dir.path().join(name),
                source,
            }),
        }
    }

    /// Where the road was made, to name it in a message. What stands
    /// there now may be another: the run opens nothing by this.
    fn path(&self) -> PathBuf {
        self.dir.path().join(&self.name)
    }

    /// As [`Front::take`]. A road that every front end has left is opened
    /// again, so that the next wait on it is for the next front end, and
    /// does not return at once for the ones that have gone (poll(2): a
    /// FIFO's read end keeps `POLLHUP` once its last writer has closed).
    /// `Err` is a road that could not be opened again.
    fn take(&mut self, asked: Option<Standing<'_>>) -> io::Result<Took> {
        let took = self.front.take(asked);
        if let Took::Closed = took {
            // What was read with no newline before every front end was
            // seen gone is no line, and is dropped. It is no rule that two
            // writers' bytes never join: a part of a line that is still in
            // the pipe when the next writer writes does join that writer's
            // line, since a FIFO does not tell its writers apart.
            self.front.buffered.zeroize();
            self.front.overlong = false;
            // The new read end is opened before the old one is closed, so
            // the FIFO is never without a reader, and what a front end
            // wrote meanwhile is still there to read.
            self.front.file = self.opened_again()?;
        }
        Ok(took)
    }

    /// Open the road once more to read, through the directory this run
    /// holds, and hold that what was opened is the FIFO this run made.
    ///
    /// The read end in hand keeps that FIFO's inode from being given to
    /// another file, so one device and one inode are one file. A road
    /// that was taken out of the directory is not opened again.
    fn opened_again(&self) -> io::Result<File> {
        let file = open_to_read(&self.dir, &self.name)?;
        let found = file.metadata()?;
        if (found.dev(), found.ino()) != self.made {
            return Err(io::Error::other(
                "what stands under the road's name in the records' directory is not the road this run made",
            ));
        }
        Ok(file)
    }
}

#[cfg(unix)]
impl Drop for Road {
    fn drop(&mut self) {
        // Only the road this run made is removed: what else stands under
        // its name is not the run's to take away.
        let removed = self.opened_again().and_then(|_road| {
            unlinkat(&self.dir, self.name.as_str(), UnlinkatFlags::NoRemoveDir)?;
            Ok(())
        });
        if let Err(error) = removed {
            debug!(road = %self.path().display(), %error, "the run's road was not removed");
        }
    }
}

/// Windows's case of a run's road: a named pipe, named for the records'
/// directory and the run ([`pipe_name`]), which only the account the
/// run is as may open ([`alone_text`]).
///
/// A front end that attaches opens an instance of the pipe, and holds it
/// for as long as it is there. The run holds one instance that no front
/// end has opened, makes the next as that one is taken, and reads each
/// taken one for its own lines. So two front ends' lines never mix.
///
/// The pipe is no file. It is there while a handle on it is open, and
/// goes with the run's process, whether that ends or is killed: read on
/// Windows 11 26H2 on 2026-12-23, an open of a pipe whose every server's
/// handle was closed failed with the system's error 2, while a client
/// still held its end. So a run finds no road that a killed run left,
/// and clears none.
#[cfg(windows)]
pub(crate) struct Road {
    /// The records' directory the road is named for, held open for as
    /// long as the run reads its road, so that it stays where its name
    /// was read. Nothing is opened through it.
    _dir: Held,

    /// The pipe's name.
    name: String,

    /// The account the pipe's list allows: the one this run is as.
    account: String,

    /// The instance no front end has opened yet.
    free: File,

    /// The instances front ends opened, in the order they came, each
    /// with what was read of its lines. One whose front end has left is
    /// dropped at the next look.
    fronts: Vec<Front>,
}

#[cfg(windows)]
impl Road {
    /// Make the road of the run `run`, whose records' directory is
    /// `dir`: the first instance of its pipe, which is refused where a
    /// pipe of that name is there already.
    pub(crate) fn open(dir: Held, run: &RunName) -> Result<Self, AnswersError> {
        let name = pipe_name(&dir.lies_at().to_string_lossy(), run);
        let made = crate::alone::this_account().and_then(|account| {
            let free = pipes::make(&name, &alone_text(&account), true)?;
            Ok((account, free))
        });
        match made {
            Ok((account, free)) => Ok(Self {
                _dir: dir,
                name,
                account,
                free,
                fronts: Vec::new(),
            }),
            Err(source) => Err(AnswersError::Make {
                path: PathBuf::from(name),
                source,
            }),
        }
    }

    /// The pipe's name, to name the road in a message.
    fn path(&self) -> PathBuf {
        PathBuf::from(&self.name)
    }

    /// As [`Front::take`], over every front end on the road: what the
    /// first of them that says something said. A front end that has
    /// opened the free instance since the last look is one more that is
    /// there, and the next gets an instance of its own. `Err` is a road
    /// whose next instance could not be made, which no front end could
    /// come by again.
    fn take(&mut self, asked: Option<Standing<'_>>) -> io::Result<Took> {
        while is_taken(&self.free)? {
            let next = pipes::make(&self.name, &alone_text(&self.account), false)?;
            let taken = std::mem::replace(&mut self.free, next);
            self.fronts.push(Front::waited_for(taken));
        }
        let mut there = false;
        let mut index = 0;
        while index < self.fronts.len() {
            match self.fronts[index].take(asked) {
                Took::Open => {
                    there = true;
                    index += 1;
                }
                // What it wrote with no newline goes with it.
                Took::Closed => drop(self.fronts.remove(index)),
                said => return Ok(said),
            }
        }
        Ok(if there { Took::Open } else { Took::Closed })
    }
}

/// The makings and the opens of a road's pipe on Windows. Each call is
/// thin: what a pipe is named and what its list says are [`pipe_name`]
/// and [`alone_text`], and what is read of one is held by
/// [`alone`](crate::alone::alone).
#[cfg(windows)]
mod pipes {
    use std::{
        fs::{File, OpenOptions},
        io,
        os::windows::{fs::OpenOptionsExt, io::FromRawHandle},
    };

    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, SECURITY_IDENTIFICATION,
        },
        System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
            PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
        },
    };

    use super::LINE_MAX;
    use crate::alone::{attributes_of, descriptor_of};

    /// How many bytes an instance is asked to hold unread before a
    /// front end's write waits on the run: sixteen lines of the longest,
    /// which is what a FIFO holds on Linux (pipe(7), "Pipe capacity").
    /// The system takes the number as advice (`CreateNamedPipeW`'s
    /// page), and what it then holds was not read.
    const HOLDS_UNREAD: u32 = 16 * LINE_MAX as u32;

    /// Make an instance of the pipe `name` with the security `security`
    /// says, for this process to read: the pipe's first where `first`,
    /// which is refused where the name is taken, and else one more of a
    /// pipe this process made.
    ///
    /// The pipe carries bytes one way, to the run. A client on another
    /// machine is refused, which is not the system's default for a
    /// named pipe (`CreateNamedPipeW`'s page). The count of instances
    /// has no bound of the pipe's own: each is held by a process of the
    /// run's account, as a FIFO's writers are.
    pub(super) fn make(name: &str, security: &str, first: bool) -> io::Result<File> {
        let descriptor = descriptor_of(security)?;
        let attributes = attributes_of(&descriptor);
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let first = match first {
            true => FILE_FLAG_FIRST_PIPE_INSTANCE,
            false => 0,
        };
        // SAFETY: `name` ends in a zero, and `attributes` points to a
        // descriptor that lives to the end of this function. The other
        // arguments are numbers.
        let made = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_INBOUND | first,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                0,
                HOLDS_UNREAD,
                0,
                &attributes,
            )
        };
        if made == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so `made` is an open handle that
        // nothing else owns.
        Ok(unsafe { File::from_raw_handle(made) })
    }

    /// Open the pipe `name` to write, as a front end does, and `None`
    /// where no instance of it is free: no pipe of that name is there,
    /// or each instance of it is taken.
    ///
    /// The pipe's maker is given this process's identity to read and
    /// never to act with (`SECURITY_IDENTIFICATION`): any account can
    /// make a pipe of this name, and a pipe's server may otherwise take
    /// its client's place (`ImpersonateNamedPipeClient`'s page).
    pub(super) fn open(name: &str) -> io::Result<Option<File>> {
        let opened = OpenOptions::new()
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name);
        match opened {
            Ok(road) => Ok(Some(road)),
            Err(error)
                if [ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY]
                    .map(|code| Some(code as i32))
                    .contains(&error.raw_os_error()) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

/// Windows's case: open an instance of the run's pipe to write, and hold
/// that what was opened is this account's alone, by its owner and its
/// access list, before anything is written into it. `None` where the
/// run has no road, as [`cancel`] says, or where another front end took
/// the road's free instance an instant ago and the run has not made the
/// next: the caller tries again while the run is in flight.
///
/// The name of a pipe says nothing of who made it: a standard user's
/// process makes one under a road's name, as a test does. The pipe a
/// run made is its account's, with a list that allows that account
/// alone. One whose owner is another account, or whose list lets
/// another account in, is refused by name, and so is one this account
/// may not open to write, as a pipe another account made with the
/// system's default security. A person's answer goes nowhere another
/// account could read it.
#[cfg(windows)]
pub(crate) fn attach(dir: &Held, run: &RunName) -> io::Result<Option<File>> {
    let name = pipe_name(&dir.lies_at().to_string_lossy(), run);
    let opened = pipes::open(&name).map_err(|error| {
        let refused = format!("the pipe {name} cannot be opened to write: {error}");
        io::Error::new(error.kind(), refused)
    })?;
    let Some(road) = opened else {
        return Ok(None);
    };
    let found = crate::alone::security_of_a_pipe(&road)?;
    let account = crate::alone::this_account()?;
    crate::alone::alone(&found, &account).map_err(|why| {
        io::Error::other(format!(
            "the pipe {name} is no run's road, which is its account's alone: {why}"
        ))
    })?;
    Ok(Some(road))
}

/// The mode a road is made with: its owner reads and writes it, and
/// nobody else does either.
#[cfg(unix)]
const ROAD_MODE: Mode = Mode::S_IRUSR.union(Mode::S_IWUSR);

/// Make the FIFO of a road under `name` in `dir`, as a worker built for
/// `os` does. Either way the FIFO is made with [`ROAD_MODE`] in the one
/// call, so at no moment can another user write it, and a name that is
/// taken is refused: nothing that was there is taken for a road.
///
/// A worker built for Windows makes no FIFO, and is refused by name: its
/// road is a named pipe ([`Road`]), and it takes neither case here.
#[cfg(unix)]
fn make_fifo(os: OsKind, dir: &Held, name: &str) -> io::Result<()> {
    match os {
        OsKind::Linux => fifo_through(dir, name),
        OsKind::Macos => fifo_by_path(dir, name),
        OsKind::Windows => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a run's road on Windows is a named pipe, and no FIFO",
        )),
    }
}

/// Linux's case: through the directory the run holds (mkfifoat(2)), so
/// the FIFO is in that directory whatever stands at its path by now.
#[cfg(target_os = "linux")]
fn fifo_through(dir: &Held, name: &str) -> io::Result<()> {
    Ok(nix::unistd::mkfifoat(dir, name, ROAD_MODE)?)
}

/// `nix` has `mkfifoat` on no Apple target, and no worker built for
/// another system takes Linux's case.
#[cfg(all(unix, not(target_os = "linux")))]
fn fifo_through(_dir: &Held, _name: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "a FIFO made through an open directory is Linux's case alone",
    ))
}

/// macOS's case: by the path of the directory the run holds (mkfifo(2)).
///
/// A path can lead to another directory than the one held: a user who
/// can write a directory above the records' can put one of their own
/// there, or a link. The FIFO is then made where the path leads, this
/// user's and with [`ROAD_MODE`], so they cannot write it, and it is no
/// run's road: the run opens its road through the directory it holds,
/// and one that is not there is refused here, by name. The stray FIFO is
/// left: this module removes nothing by a path.
#[cfg(unix)]
fn fifo_by_path(dir: &Held, name: &str) -> io::Result<()> {
    let path = dir.path().join(name);
    mkfifo(&path, ROAD_MODE)?;
    match fstatat(dir, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(()),
        Err(Errno::ENOENT) => Err(io::Error::other(format!(
            "the FIFO was made at {}, and it is not in the records' directory this run holds: another directory stands at that path now",
            path.display()
        ))),
        Err(error) => Err(error.into()),
    }
}

/// Open the FIFO under `name` in `dir` to read, with reads that never
/// wait. The open does not wait for a front end either.
#[cfg(unix)]
fn open_to_read(dir: &Held, name: &str) -> io::Result<File> {
    let flags = OFlag::O_RDONLY | OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    Ok(openat(dir, name, flags, Mode::empty())?.into())
}

/// Hold that `road`, which was opened under `name` in `dir`, is a road
/// only this user and root can write on: a FIFO, this user's, with mode
/// `0600`. The open file is read (fstat(2)), not what stands under its
/// name. Returns what was read of it.
#[cfg(unix)]
fn held_as_a_road(road: &File, dir: &Held, name: &str) -> io::Result<Metadata> {
    let found = road.metadata()?;
    let uid = geteuid().as_raw();
    let mode = found.mode() & 0o7777;
    if !found.file_type().is_fifo() || found.uid() != uid || mode != 0o600 {
        let fifo = match found.file_type().is_fifo() {
            true => "a FIFO",
            false => "no FIFO",
        };
        return Err(io::Error::other(format!(
            "{} is no FIFO of this user's (uid {uid}) with mode 600, so it is no run's road: it is {fifo}, its owner is uid {} and its mode is {mode:o}",
            dir.path().join(name).display(),
            found.uid()
        )));
    }
    Ok(found)
}

/// Remove every road in `dir` whose run is not in flight: one a run that
/// was killed left. A run holds the lock on its record from before it
/// makes its road to the end of its process ([`Held::in_flight`]), so the
/// road of a run in flight, which a preview beside an apply may be, is
/// never taken from under it.
///
/// It has no Windows case: a pipe goes with its run's process, so none
/// is left to remove ([`Road`]).
///
/// The directory is listed, each record's lock is read and each road is
/// removed through `dir` as it is held.
#[cfg(unix)]
fn clear_left(dir: &Held) -> Result<(), AnswersError> {
    let unread = |source: Errno| AnswersError::ReadDir {
        dir: dir.path().to_owned(),
        source: source.into(),
    };
    let mut listing = dir.listing().map_err(unread)?;
    for entry in listing.iter() {
        let entry = entry.map_err(unread)?;
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        let run = name
            .strip_suffix(ROAD_SUFFIX)
            .and_then(|name| name.parse::<RunName>().ok());
        let Some(run) = run else {
            continue;
        };
        let path = dir.path().join(name);
        match dir.in_flight(&run) {
            Ok(false) => {}
            Ok(true) => continue,
            Err(error) => {
                debug!(road = %path.display(), %error, "left a road whose run's record cannot be read");
                continue;
            }
        }
        match unlinkat(dir, name, UnlinkatFlags::NoRemoveDir) {
            Ok(()) => debug!(road = %path.display(), "removed the road a run that was killed left"),
            Err(Errno::ENOENT) => {}
            Err(source) => {
                return Err(AnswersError::Clear {
                    path,
                    source: source.into(),
                });
            }
        }
    }
    Ok(())
}

/// Attach to the run `run` as a front end that answers: open its road in
/// `dir` to write, which is what the run reads as someone there. `None`
/// where the run has no road, or no run reads it: a run that reads no
/// plan's epochs, one that is over, or one that has not made its road yet.
///
/// What is attached to is a road, in a directory of this user's alone:
/// `dir` is the directory this start holds, which was checked as it was
/// opened and is the one the run's record is read through. The road is
/// opened through it, and what was opened is checked to be a road
/// ([`held_as_a_road`]). `Err` is a road that is not so, and nothing is
/// attached to: whoever answers by this start is told an ask by the run's
/// record, and their yes goes nowhere another user could have put in the
/// road's place.
#[cfg(unix)]
pub(crate) fn attach(dir: &Held, run: &RunName) -> io::Result<Option<File>> {
    let name = road_name(run);
    // The open does not wait for a reader: with none it is refused, as a
    // road whose run has gone (`ENXIO`, fifo(7)).
    let flags = OFlag::O_WRONLY | OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let road: File = match openat(dir, name.as_str(), flags, Mode::empty()) {
        Ok(road) => road.into(),
        Err(Errno::ENOENT | Errno::ENXIO) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    held_as_a_road(&road, dir, &name)?;
    // A write waits for the run to read, where the road is full: an
    // answer is never dropped on the way.
    fcntl(&road, FcntlArg::F_SETFL(OFlag::empty()))?;
    Ok(Some(road))
}

/// Ask the run `run` to stop: write a cancel onto its road in `dir`, in
/// one write, and close the road. `false` where the run has no road to
/// open, as [`attach`] says.
///
/// Whoever cancels is there for the instant it holds the road open, which
/// changes nothing of the run: the cancel ends it. The road is opened as
/// [`attach`] opens it, and refused where that refuses it.
pub(crate) fn cancel(dir: &Held, run: &RunName) -> io::Result<bool> {
    let Some(mut road) = attach(dir, run)? else {
        return Ok(false);
    };
    road.write_all(CancelRun::LINE.as_bytes())?;
    Ok(true)
}

/// What the run tells its listener, each with a byte on the wake pipe.
enum Told {
    /// Look at what is there now, and say whether a cancel has been read,
    /// now or before.
    Look(oneshot::Sender<bool>),

    /// An ask is about to be written: read nothing until it is asked, so
    /// that an answer written from here on is still there for it.
    Stand(oneshot::Sender<()>),

    /// The ask that holds this token is written, and wants this: say
    /// what becomes of it.
    Ask(AskToken, Wants, oneshot::Sender<Asked>),
}

/// What became of an ask, as the listener says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Asked {
    /// It was answered, or has nobody to answer it.
    Answered(Answered),

    /// It wanted a password, and was given this one.
    Password(Password),

    /// A cancel was read, before the ask or while it stood.
    Cancel,
}

/// The run's ear: a thread of the process's own that reads the run's
/// front ends from the run's start to its end ([`Answers::attend`]).
///
/// It says once a cancel is read, as it reads it, to whoever holds the
/// other end of what it was started with: that is how the stream comes to
/// say that the run was told to stop while the driver waits on what the
/// run has out.
///
/// The driver asks it three things: whether a cancel has been read, which
/// it answers after one more look at what is there now, so a cancel that
/// was written before the question is seen by it; to stand still for an
/// ask that is about to be written; and what becomes of that ask.
///
/// Dropping it ends the thread and waits for it, which removes the run's
/// road.
pub(crate) struct Listener {
    told: mpsc::Sender<Told>,
    wake: Option<PipeWriter>,
    thread: Option<JoinHandle<()>>,
}

impl Listener {
    /// Start listening to `answers`. `canceled` is told once the first
    /// cancel is read, as it is read, for whoever waits on one with no
    /// look of its own.
    pub(crate) fn start(
        answers: Answers,
        canceled: watch::Sender<bool>,
    ) -> Result<Self, AnswersError> {
        let (woken, wake) = io::pipe().map_err(AnswersError::Listen)?;
        let (told, tells) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("lusid-apply-listener".to_owned())
            .spawn(move || listen(answers, &tells, woken, &canceled))
            .map_err(AnswersError::Listen)?;
        Ok(Self {
            told,
            wake: Some(wake),
            thread: Some(thread),
        })
    }

    /// Tell the listener `told`, and wake it. `false` where it is gone.
    fn tell(&self, told: Told) -> bool {
        let woken = self.told.send(told).is_ok()
            && self
                .wake
                .as_ref()
                .is_some_and(|mut wake| wake.write_all(&[0]).is_ok());
        if !woken {
            warn!("the run's listener has gone, so the run hears no front end");
        }
        woken
    }

    /// Whether a cancel has been read from a front end, after one more
    /// look at what is there now.
    pub(crate) async fn canceled(&self) -> bool {
        let (reply, heard) = oneshot::channel();
        self.tell(Told::Look(reply)) && heard.await.unwrap_or(false)
    }

    /// An ask is about to be written: from when this returns, an answer a
    /// front end writes is kept for that ask.
    pub(crate) async fn stand(&self) {
        let (reply, stood) = oneshot::channel();
        if self.tell(Told::Stand(reply)) {
            let _ = stood.await;
        }
    }

    /// What becomes of the ask that holds `token` and wants `wants`, which
    /// is written. It waits for as long as someone is there and has not
    /// answered: a door is open, and the ask was written within the last
    /// [`ASK_LIMIT`]. With no listener the ask has nobody to answer it,
    /// and never a yes. [`Asked::Password`] is the answer to an ask that
    /// wants one, and to no other.
    pub(crate) async fn ask(&self, token: AskToken, wants: Wants) -> Asked {
        let nobody = Asked::Answered(Answered::Nobody);
        let (reply, answered) = oneshot::channel();
        if !self.tell(Told::Ask(token, wants, reply)) {
            return nobody;
        }
        answered.await.unwrap_or(nobody)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // Closing the wake pipe ends the listener's wait, whatever it
        // waits on.
        drop(self.wake.take());
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            warn!("the run's listener ended by a panic");
        }
    }
}

/// Tell `says` that a cancel was read, and say so in the log the first
/// time.
fn say_canceled(says: &watch::Sender<bool>) {
    if !says.send_replace(true) {
        info!("a cancel was read: the run stops before the next thing it would start");
    }
}

/// The listener's thread: read `answers` until `wake` closes, and tell
/// `says` once a cancel is read.
fn listen(
    mut answers: Answers,
    tells: &mpsc::Receiver<Told>,
    mut wake: PipeReader,
    says: &watch::Sender<bool>,
) {
    // A cancel that was read stands from then on.
    let mut canceled = false;
    // Between `Stand` and `Ask` nothing is read.
    let mut standing = false;
    loop {
        if !standing {
            match answers.attend(None, &wake) {
                Heard::Cancel => {
                    canceled = true;
                    say_canceled(says);
                    continue;
                }
                Heard::Woken => {}
                Heard::Answered(_) | Heard::Password(_) => unreachable!("no ask stands"),
            }
        }
        // One byte for each thing told. None is a wake pipe that closed:
        // the run is over.
        let mut byte = [0];
        if !matches!(wake.read(&mut byte), Ok(1)) {
            return;
        }
        let Ok(told) = tells.recv() else {
            return;
        };
        match told {
            Told::Look(reply) => {
                // A look reads with no ask standing, so it would drop an
                // answer that was written for an ask about to be asked.
                debug_assert!(
                    !standing,
                    "the run looks for a cancel between `Stand` and `Ask`"
                );
                canceled |= matches!(answers.hear(None), Took::Cancel);
                // Said ahead of the reply, so whoever the reply wakes
                // finds it said.
                if canceled {
                    say_canceled(says);
                }
                let _ = reply.send(canceled);
            }
            Told::Stand(reply) => {
                standing = true;
                let _ = reply.send(());
            }
            Told::Ask(token, wants, reply) => {
                standing = false;
                let asked = if canceled {
                    Asked::Cancel
                } else {
                    match answers.attend(Some(Standing::of(&token, wants)), &wake) {
                        Heard::Answered(answered) => Asked::Answered(answered),
                        Heard::Password(password) => Asked::Password(password),
                        Heard::Cancel => {
                            canceled = true;
                            say_canceled(says);
                            Asked::Cancel
                        }
                        // The run waits on this ask no more, and what it
                        // tells next says why.
                        Heard::Woken => continue,
                    }
                };
                let _ = reply.send(asked);
            }
        }
    }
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
///
/// Nothing of a line is logged, and the line in hand is zeroed once it is
/// passed on: it may hold a password.
pub(crate) fn pass_on(from: impl Read, mut road: File) {
    let mut from = io::BufReader::new(from);
    let mut line = Zeroizing::new(Vec::new());
    loop {
        line.zeroize();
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
        line.zeroize();
        let read = from.take(LINE_MAX as u64).read_until(b'\n', line)?;
        if line.ends_with(b"\n") || read < LINE_MAX {
            return Ok(Line::TooLong);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The token of the ask a test calls `ask`: each of its bytes is that
    /// number. A run's own is random, and a test names the asks it stands
    /// at, so that a line can hold the token of this ask or of another.
    pub(super) fn token(ask: u8) -> AskToken {
        AskToken::of([ask; AskToken::BYTES])
    }

    /// A stand-in for the worker's stdin: what the test writes into the
    /// writer, the run reads as whoever started it.
    pub(super) fn starter() -> (File, PipeWriter) {
        let (read, write) = io::pipe().unwrap();
        #[cfg(unix)]
        let read = File::from(std::os::fd::OwnedFd::from(read));
        #[cfg(windows)]
        let read = File::from(std::os::windows::io::OwnedHandle::from(read));
        (read, write)
    }

    /// A yes to the ask `ask`, as a front end that read it writes one.
    pub(super) fn yes(ask: u8) -> String {
        answer(ask, AckAction::Apply)
    }

    /// A no to the ask `ask`.
    pub(super) fn no(ask: u8) -> String {
        answer(ask, AckAction::Abort)
    }

    fn answer(ask: u8, action: AckAction) -> String {
        let answer = AskAnswer {
            token: token(ask),
            action,
        };
        format!("{}\n", serde_json::to_string(&answer).unwrap())
    }

    /// A yes to the ask 1.
    pub(super) const YES: &str =
        "{\"token\":\"01010101010101010101010101010101\",\"action\":\"apply\"}\n";

    /// A password's line for the ask `ask`, as a front end writes one.
    pub(super) fn password_for(ask: u8, password: &str) -> String {
        SudoPassword::line(&token(ask), password)
            .unwrap()
            .to_string()
    }

    /// Everything logged on this thread while `run` runs, at every level.
    fn logged<T>(run: impl FnOnce() -> T) -> (T, String) {
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Kept(Arc<Mutex<Vec<u8>>>);

        impl Write for Kept {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl tracing_subscriber::fmt::MakeWriter<'_> for Kept {
            type Writer = Kept;

            fn make_writer(&self) -> Kept {
                self.clone()
            }
        }

        let kept = Kept::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(kept.clone())
            .finish();
        let returned = tracing::subscriber::with_default(subscriber, run);
        let log = String::from_utf8(kept.0.lock().unwrap().clone()).unwrap();
        (returned, log)
    }

    /// One look at `lines` for the ask 1, which wants a password.
    fn said_at_the_password_s_ask(lines: &str) -> Option<Took> {
        let mut buffered = lines.as_bytes().to_vec();
        let asked = token(1);
        said_in(
            &mut buffered,
            &mut false,
            Some(Standing::of(&asked, Wants::Password)),
        )
    }

    /// The rest of a line too long to be one is no line of its own: read
    /// in two pieces with no ask standing, its end is no cancel and no
    /// answer to the ask that then stands.
    #[test]
    fn the_rest_of_a_line_too_long_is_no_line_of_its_own() {
        for tail in [CancelRun::LINE, YES] {
            let mut overlong = false;
            let mut buffered = vec![b' '; LINE_MAX];
            assert_eq!(said_in(&mut buffered, &mut overlong, None), None);
            assert!(overlong, "the line's newline is still to come");

            buffered.extend_from_slice(tail.as_bytes());
            assert_eq!(
                said_in(
                    &mut buffered,
                    &mut overlong,
                    Some(Standing::of(&token(1), Wants::Approval))
                ),
                None
            );
            assert!(!overlong);

            // The line after it is read as itself.
            buffered.extend_from_slice(tail.as_bytes());
            assert!(
                said_in(
                    &mut buffered,
                    &mut overlong,
                    Some(Standing::of(&token(1), Wants::Approval))
                )
                .is_some()
            );
        }
    }

    #[test]
    fn at_the_password_s_ask_an_abort_is_a_no_a_yes_a_line_too_long_and_a_password_sudo_would_cut_are_no_answer_and_a_password_for_another_ask_is_dropped()
     {
        assert_eq!(
            said_at_the_password_s_ask(&no(1)),
            Some(Took::Answer(Answered::No))
        );
        assert_eq!(
            said_at_the_password_s_ask(&yes(1)),
            Some(Took::Answer(Answered::NotAnAnswer))
        );
        assert_eq!(said_at_the_password_s_ask(&password_for(2, "x")), None);
        assert_eq!(said_at_the_password_s_ask(&yes(2)), None);
        // A password that makes its line longer than a line can be.
        let too_long = format!(
            "{{\"token\":\"{}\",\"action\":\"password\",\"password\":\"{}\"}}\n",
            "01".repeat(AskToken::BYTES),
            "x".repeat(LINE_MAX)
        );
        assert_eq!(
            said_at_the_password_s_ask(&too_long),
            Some(Took::Answer(Answered::NotAnAnswer))
        );
        // A password `sudo` would take a part of.
        for cut in ["first\nsecond", "first\rsecond", "first\0second"] {
            assert_eq!(
                said_at_the_password_s_ask(&password_for(1, cut)),
                Some(Took::Answer(Answered::NotAnAnswer)),
                "{cut:?}"
            );
        }
        // And an ask about a change takes no password for its answer.
        let mut buffered = password_for(1, "x").into_bytes();
        let asked = token(1);
        assert_eq!(
            said_in(
                &mut buffered,
                &mut false,
                Some(Standing::of(&asked, Wants::Approval))
            ),
            None
        );
    }

    /// Any line a front end wrote may hold a password: one that is a good
    /// answer, one that fails to read, which the error of the read would
    /// quote, and one that comes while no ask stands. The log says that
    /// each came, and nothing of what it held.
    #[test]
    fn no_line_a_front_end_wrote_is_logged_whether_it_is_a_good_answer_fails_to_read_or_came_while_no_ask_stood()
     {
        const SECRET: &str = "hunter2-hunter2";
        let whole = password_for(1, SECRET);
        let lines = [
            whole.clone(),
            password_for(2, SECRET),
            // Each fails to read, and an error of the read quotes it.
            format!("{SECRET}\n"),
            format!("\"{SECRET}\"\n"),
            format!(
                "{{\"token\":\"{0}\",\"action\":\"{SECRET}\"}}\n",
                "01".repeat(16)
            ),
            format!("{{\"{SECRET}\":1}}\n"),
            whole.replace("}\n", ",\"more\":1}\n"),
            whole.replace("\"password\":", "\"password\":1,\"x\":"),
            format!("{SECRET}{}\n", "x".repeat(LINE_MAX)),
        ];
        let asked = token(1);
        let standing = [
            None,
            Some(Standing::of(&asked, Wants::Approval)),
            Some(Standing::of(&asked, Wants::Password)),
        ];
        let ((), log) = logged(|| {
            for line in &lines {
                for asked in standing {
                    let mut buffered = line.clone().into_bytes();
                    let _ = said_in(&mut buffered, &mut false, asked);
                    assert!(buffered.is_empty(), "{line}");
                }
            }
        });

        assert!(!log.contains(SECRET), "{log}");
        assert!(!log.contains("hunter2"), "{log}");
        // The log did hear of them.
        for said in [
            "dropped a password's line",
            "is no answer, which is read as a no",
            "dropped a line a front end wrote that is no answer and no cancel",
            "longer than a line can be",
        ] {
            assert!(log.contains(said), "{said}: {log}");
        }
    }
}

/// The door every system's run has: the stdin of whoever started it,
/// heard through the listener, with no road. The wait on it is each
/// system's own ([`Answers::wait`]).
#[cfg(test)]
mod starter_tests {
    use super::tests::{YES, no, starter, token};
    use super::*;

    /// How long a test waits on the listener. Each ask is answered at
    /// once, so only one that hangs meets it.
    const BUDGET: Duration = Duration::from_secs(300);

    /// A listener over a run with no road, whose starter answers, with
    /// the starter's end.
    fn heard_by_its_starter() -> (Listener, PipeWriter) {
        let (stdin, starter) = starter();
        let answers = Answers::of(Some(stdin), None, Monotonic::start());
        let listener = Listener::start(answers, watch::channel(false).0).unwrap();
        (listener, starter)
    }

    async fn within_budget(asked: impl Future<Output = ()>) {
        tokio::time::timeout(BUDGET, asked)
            .await
            .unwrap_or_else(|_| panic!("the listener had not said after {BUDGET:?}"));
    }

    /// Each ask waits on the starter while it is there and silent, and
    /// takes the answer that holds its token once that is written. A
    /// cancel written between asks is seen by the run's next look, and
    /// stands.
    #[tokio::test]
    async fn a_run_with_no_road_takes_each_answer_and_a_cancel_from_its_starter_s_stdin() {
        let (listener, mut starter) = heard_by_its_starter();
        let asks = async {
            assert!(!listener.canceled().await);

            listener.stand().await;
            starter.write_all(YES.as_bytes()).unwrap();
            assert_eq!(
                listener.ask(token(1), Wants::Approval).await,
                Asked::Answered(Answered::Yes)
            );

            // Written once the ask is made, whether or not the listener
            // waits on it yet.
            listener.stand().await;
            let (answered, ()) = tokio::join!(listener.ask(token(2), Wants::Approval), async {
                starter.write_all(no(2).as_bytes()).unwrap();
            });
            assert_eq!(answered, Asked::Answered(Answered::No));

            assert!(!listener.canceled().await);
            starter.write_all(CancelRun::LINE.as_bytes()).unwrap();
            assert!(listener.canceled().await);
            listener.stand().await;
            assert_eq!(listener.ask(token(3), Wants::Approval).await, Asked::Cancel);
        };
        within_budget(asks).await;
    }

    /// A starter that leaves with no answer leaves nobody there, at once
    /// and for every later ask: a run with no road has no other door.
    /// So has a run nobody answers from its start.
    #[tokio::test]
    async fn a_run_with_no_road_whose_starter_left_or_never_answered_finds_nobody_at_each_ask() {
        let (listener, starter) = heard_by_its_starter();
        let nobody = Asked::Answered(Answered::Nobody);
        let asks = async {
            listener.stand().await;
            drop(starter);
            assert_eq!(listener.ask(token(1), Wants::Approval).await, nobody);
            assert!(!listener.canceled().await);
            listener.stand().await;
            // The password's ask waits for a front end to come by the
            // road, and this run has none.
            assert_eq!(listener.ask(token(2), Wants::Password).await, nobody);
        };
        within_budget(asks).await;

        let no_door = Answers::of(None, None, Monotonic::start());
        let listener = Listener::start(no_door, watch::channel(false).0).unwrap();
        let asks = async {
            assert!(!listener.canceled().await);
            listener.stand().await;
            assert_eq!(listener.ask(token(1), Wants::Approval).await, nobody);
            assert!(!listener.canceled().await);
        };
        within_budget(asks).await;
    }

    /// A stdin that is no pipe, as a file on a disk, is nobody there:
    /// the yes it holds is never read as an answer.
    // Rests on Windows's look at a pipe, which nothing but a pipe
    // answers: Unix's wait takes a file.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_starter_s_stdin_that_is_no_pipe_is_nobody_there_and_what_it_holds_is_never_a_yes() {
        use std::io::{Seek as _, SeekFrom};

        let mut stdin = tempfile::tempfile().unwrap();
        stdin.write_all(YES.as_bytes()).unwrap();
        stdin.seek(SeekFrom::Start(0)).unwrap();
        let answers = Answers::of(Some(stdin), None, Monotonic::start());
        let listener = Listener::start(answers, watch::channel(false).0).unwrap();

        let asks = async {
            listener.stand().await;
            assert_eq!(
                listener.ask(token(1), Wants::Approval).await,
                Asked::Answered(Answered::Nobody)
            );
            assert!(!listener.canceled().await);
        };
        within_budget(asks).await;
    }

    /// A listener whose run waits on an ask no more is ended with the
    /// run: dropping it returns, though the starter is there and silent.
    #[tokio::test]
    async fn a_listener_at_an_ask_its_starter_never_answers_ends_with_its_run() {
        let (listener, _silent) = heard_by_its_starter();
        listener.stand().await;
        let (reply, _unread) = oneshot::channel();
        assert!(listener.tell(Told::Ask(token(1), Wants::Approval, reply)));

        let ended = tokio::task::spawn_blocking(move || drop(listener));
        tokio::time::timeout(BUDGET, ended)
            .await
            .expect("the listener ended with its run")
            .unwrap();
    }
}

/// A run's two doors, its starter's stdin and its road, on every system:
/// the road is a FIFO on Linux and on a Mac, and a named pipe on Windows.
/// A test that rests on the FIFO, a file beside the run's record, is
/// marked for Unix, and `windows_tests` holds what the pipe alone shows.
#[cfg(test)]
mod door_tests {
    #[cfg(unix)]
    use std::{
        fs::{DirBuilder, OpenOptions},
        os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    };
    use std::{io::PipeWriter, path::Path, time::Duration};

    use jiff::Timestamp;
    use tempfile::TempDir;

    use lusid_apply_stdio::RunKind;

    use super::tests::{YES, no, password_for, starter, token, yes};
    use super::*;
    use crate::record::RecordError;

    /// A no to the ask 1.
    const NO: &str = "{\"token\":\"01010101010101010101010101010101\",\"action\":\"abort\"}\n";

    /// How long an ask may wait in a test. Each is answered at once, so
    /// only one that hangs meets it.
    const BUDGET: Duration = Duration::from_secs(300);

    /// The answers of a run under test, with every ask bounded: an ask
    /// that hangs fails its test within [`BUDGET`], and does not hang the
    /// suite. The ask is made on a thread of its own, which hands the
    /// answers back with what it was given. Nothing wakes its wait: the
    /// other end of the wake pipe is held, and never written.
    struct Bounded {
        answers: Option<Answers>,
        wake: Option<(PipeReader, PipeWriter)>,
    }

    impl Bounded {
        fn yes() -> Self {
            Self::over(Answers::yes(None, None))
        }

        fn of(stdin: Option<File>, road: Option<Road>) -> Self {
            Self::over(Answers::of(stdin, road, Monotonic::start()))
        }

        /// As [`Bounded::of`], with the time an ask has stood read off
        /// `clock`.
        fn timed_by(stdin: Option<File>, road: Option<Road>, clock: Driven) -> Self {
            Self::over(Answers::of(stdin, road, clock))
        }

        fn over(answers: Answers) -> Self {
            Self {
                answers: Some(answers),
                wake: Some(io::pipe().unwrap()),
            }
        }

        /// What ends the wait at the ask a test calls `ask`, which holds
        /// [`token`] of that number.
        fn heard_at(&mut self, ask: u8) -> Heard {
            self.heard(ask, None)
        }

        /// As [`Bounded::heard_at`], for an ask written as the clock read
        /// `written`, where the test says when that was.
        fn heard(&mut self, ask: u8, written: Option<Duration>) -> Heard {
            self.heard_wanting(ask, Wants::Approval, written)
        }

        /// What ends the wait at the ask `ask` for a password.
        fn heard_for_a_password(&mut self, ask: u8) -> Heard {
            self.heard_wanting(ask, Wants::Password, None)
        }

        fn heard_wanting(&mut self, ask: u8, wants: Wants, written: Option<Duration>) -> Heard {
            let mut answers = self
                .answers
                .take()
                .expect("the last ask handed the answers back");
            let wake = self.wake.take().expect("the last ask handed the pipe back");
            let (done, waited) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let asked = token(ask);
                let asked = Standing::of(&asked, wants);
                let heard = match written {
                    Some(written) => answers.attend_since(Some(asked), written, &wake.0),
                    None => answers.attend(Some(asked), &wake.0),
                };
                let _ = done.send((answers, wake, heard));
            });
            let (answers, wake, heard) = waited
                .recv_timeout(BUDGET)
                .unwrap_or_else(|_| panic!("the ask had no answer after {BUDGET:?}"));
            self.answers = Some(answers);
            self.wake = Some(wake);
            heard
        }

        /// What becomes of the ask `ask`, which no cancel ends.
        fn next(&mut self, ask: u8) -> Answered {
            match self.heard_at(ask) {
                Heard::Answered(answered) => answered,
                other => panic!("the ask was ended by {other:?}"),
            }
        }

        /// One look at what the front ends have written, with no ask
        /// standing: whether a cancel was among it.
        fn canceled_between_asks(&mut self) -> bool {
            let answers = self
                .answers
                .as_mut()
                .expect("the last ask handed the answers back");
            matches!(answers.hear(None), Took::Cancel)
        }

        /// One look at what the front ends have written for the ask
        /// `ask`, with no wait: what the run does each time its wait at
        /// that ask ends.
        // Used by tests that rest on Unix alone.
        #[cfg(unix)]
        fn looks_at(&mut self, ask: u8) -> Took {
            let answers = self
                .answers
                .as_mut()
                .expect("the last ask handed the answers back");
            answers.hear(Some(Standing::of(&token(ask), Wants::Approval)))
        }

        /// One look at the ask `ask`, as the run makes each time its wait
        /// there ends: what ends the wait, and `None` where the ask still
        /// stands. `written` is what the clock read as the ask was
        /// written.
        fn stands_at(&mut self, ask: u8, written: Duration) -> Option<Heard> {
            let answers = self
                .answers
                .as_mut()
                .expect("the last ask handed the answers back");
            answers.look(Some(Standing::of(&token(ask), Wants::Approval)), written)
        }

        /// As [`Bounded::stands_at`], for an ask for a password.
        fn password_stands_at(&mut self, ask: u8, written: Duration) -> Option<Heard> {
            let answers = self
                .answers
                .as_mut()
                .expect("the last ask handed the answers back");
            answers.look(Some(Standing::of(&token(ask), Wants::Password)), written)
        }

        /// Whether the run still reads its road.
        // Used by tests that rest on Unix alone.
        #[cfg(unix)]
        fn reads_its_road(&self) -> bool {
            let answers = self
                .answers
                .as_ref()
                .expect("the last ask handed the answers back");
            answers.road.is_some()
        }
    }

    /// What a run that has a road and no starter hears.
    fn of_a_road(road: Road) -> Answers {
        Answers::of(None, Some(road), Monotonic::start())
    }

    /// A clock a test drives: it reads what the test last set it to.
    #[derive(Clone, Default)]
    struct Driven(std::sync::Arc<std::sync::Mutex<Duration>>);

    impl Driven {
        /// Set the clock to `at`, which is no earlier than it reads.
        fn advance_to(&self, at: Duration) {
            let mut reads = self.0.lock().unwrap();
            assert!(at >= *reads, "a clock only goes forward");
            *reads = at;
        }
    }

    impl Clock for Driven {
        fn now(&self) -> Duration {
            *self.0.lock().unwrap()
        }
    }

    /// The least a clock goes forward by that a test can tell.
    const TICK: Duration = Duration::from_millis(1);

    /// A line that says yes to an epoch and holds no token. An epoch names
    /// no ask: anyone could count it ahead.
    const NAMES_AN_EPOCH: &str = "{\"resource_epoch\":1,\"action\":\"apply\"}\n";

    /// Where the road of the run `run` stands in the records' directory
    /// `dir`, for a test to look at it or to put something in its place.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn road_path(dir: &Path, run: &RunName) -> PathBuf {
        dir.join(road_name(run))
    }

    pub(super) fn run_name() -> RunName {
        let began: Timestamp = "2026-12-06T02:36:43.123Z".parse().unwrap();
        RunName::after(None, began, RunKind::Apply).unwrap()
    }

    /// The pipe's name is what a run and each worker that reads its
    /// records work out apart, a build of one version and of the next,
    /// so its form is held here: a change to it leaves a run in flight
    /// with a road no newer worker finds.
    #[test]
    fn a_road_s_pipe_on_windows_is_named_for_its_records_directory_and_its_run_so_one_run_s_name_in_two_directories_is_two_pipes()
     {
        let run = run_name();
        let users = pipe_name(r"C:\Users\ada\AppData\Local\lusid\state\runs", &run);
        assert_eq!(
            users,
            r"\\.\pipe\lusid-road-f5b5d7e261c70338cabceab44d878543-20261206-023643-123-apply"
        );
        let others = pipe_name(r"D:\state\runs", &run);
        assert_eq!(
            others,
            r"\\.\pipe\lusid-road-2aeee94546401a3c91a8062d4770db90-20261206-023643-123-apply"
        );
        let later = run.later(RunKind::Preview).unwrap();
        assert_ne!(pipe_name(r"D:\state\runs", &later), others);
    }

    /// The list a road's pipe is made with holds one entry, for the
    /// run's account, and is marked to take none from anywhere else.
    #[test]
    fn the_list_of_a_road_s_pipe_on_windows_allows_the_one_account_it_is_handed_and_takes_no_entry_from_elsewhere()
     {
        assert_eq!(
            alone_text("S-1-5-21-1-2-3-1001"),
            "D:P(A;;GA;;;S-1-5-21-1-2-3-1001)"
        );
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
    fn a_yes_and_a_no_on_the_starter_s_stdin_each_answer_the_ask_whose_token_they_hold() {
        assert_eq!((YES, NO), (yes(1).as_str(), no(1).as_str()));
        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(YES.as_bytes()).unwrap();
        assert_eq!(answers.next(1), Answered::Yes);

        starter.write_all(no(2).as_bytes()).unwrap();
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

    /// A yes that holds the token of an earlier ask approves nothing of
    /// this one: it is dropped, and the ask waits on.
    #[test]
    fn an_answer_that_holds_another_ask_s_token_is_dropped_and_approves_nothing() {
        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(yes(0).as_bytes()).unwrap();
        drop(starter);
        assert_eq!(answers.next(1), Answered::Nobody);
    }

    #[test]
    fn a_line_that_is_no_answer_is_a_no_that_says_so() {
        for line in [
            "yes\n",
            "{\"action\":\"apply\"}\n",
            // A yes to an epoch holds no token, so it is no answer.
            NAMES_AN_EPOCH,
            "{\"token\":\"01010101010101010101010101010101\"}\n",
            "{\"token\":\"01010101010101010101010101010101\",\"action\":\"cancel\"}\n",
            "\n",
        ] {
            let (mut answers, mut starter) = answered_by_its_starter();
            starter.write_all(line.as_bytes()).unwrap();
            assert_eq!(answers.next(1), Answered::NotAnAnswer, "{line:?}");
        }
    }

    #[test]
    fn what_is_longer_than_a_line_can_be_is_a_no() {
        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(&vec![b' '; LINE_MAX]).unwrap();
        assert_eq!(answers.next(1), Answered::NotAnAnswer);
    }

    /// A yes padded past the longest size is a no on the worker's stdin
    /// too, in however many reads it comes: here whole, and in two pieces
    /// of which the first is short, read apart.
    #[test]
    fn a_line_longer_than_a_line_can_be_is_a_no_on_stdin_however_it_is_read() {
        let padded = format!("{:<width$}\n", YES.trim_end(), width = LINE_MAX);
        assert_eq!(padded.len(), LINE_MAX + 1);

        // Written beside the run's read: the pipe a test's starter
        // writes holds no more than a line on Windows.
        let (mut answers, mut starter) = answered_by_its_starter();
        let line = padded.clone();
        let writing = std::thread::spawn(move || starter.write_all(line.as_bytes()).unwrap());
        assert_eq!(answers.next(1), Answered::NotAnAnswer);
        writing.join().unwrap();

        let mut overlong = false;
        let mut buffered = padded.as_bytes()[..100].to_vec();
        assert_eq!(
            said_in(
                &mut buffered,
                &mut overlong,
                Some(Standing::of(&token(1), Wants::Approval))
            ),
            None,
            "no newline is in yet"
        );
        buffered.extend_from_slice(&padded.as_bytes()[100..]);
        assert_eq!(
            said_in(
                &mut buffered,
                &mut overlong,
                Some(Standing::of(&token(1), Wants::Approval))
            ),
            Some(Took::Answer(Answered::NotAnAnswer))
        );

        // The longest line that is one is still read.
        let mut longest =
            format!("{:<width$}\n", YES.trim_end(), width = LINE_MAX - 1).into_bytes();
        assert_eq!(longest.len(), LINE_MAX);
        assert_eq!(
            said_in(
                &mut longest,
                &mut overlong,
                Some(Standing::of(&token(1), Wants::Approval))
            ),
            Some(Took::Answer(Answered::Yes))
        );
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
        let mut left = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        left.write_all(YES.trim_end().as_bytes()).unwrap();
        drop(left);
        assert_eq!(answers.next(1), Answered::Nobody);

        let mut next = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        next.write_all(b"\n").unwrap();
        assert_eq!(answers.next(1), Answered::NotAnAnswer);
    }

    /// A records' directory as a run finds it, this user's alone, in a
    /// scratch directory of the test's: what stands above it is the test's
    /// to write, so a test can play a user who can write there.
    pub(super) struct Records {
        // Read by tests that rest on Unix alone, and held by every test:
        // the directory goes as this is dropped.
        #[cfg_attr(windows, expect(dead_code))]
        scratch: TempDir,
        dir: PathBuf,
    }

    impl Records {
        pub(super) fn new() -> Self {
            let scratch = TempDir::new().unwrap();
            let dir = scratch.path().join("runs");
            private_dir(&dir);
            Self { scratch, dir }
        }

        pub(super) fn path(&self) -> &Path {
            &self.dir
        }
    }

    /// Attach to the run `run` as a reading worker does whose records'
    /// directory is at `dir`: it opens the directory once, and attaches
    /// through what it opened. No directory is no road.
    pub(super) fn attach_at(dir: &Path, run: &RunName) -> io::Result<Option<File>> {
        match Held::open(dir) {
            Ok(dir) => attach(&dir, run),
            Err(RecordError::ReadDir { source, .. })
                if source.kind() == io::ErrorKind::NotFound =>
            {
                Ok(None)
            }
            Err(error) => Err(io::Error::other(error)),
        }
    }

    /// Cancel the run `run` as a reading worker does whose records'
    /// directory is at `dir`, which is there.
    fn cancel_at(dir: &Path, run: &RunName) -> io::Result<bool> {
        cancel(&Held::open(dir).unwrap(), run)
    }

    /// Make `dir`, with no bit for group or other.
    #[cfg(unix)]
    fn private_dir(dir: &Path) {
        DirBuilder::new().mode(0o700).create(dir).unwrap();
    }

    /// Windows's case: a directory under the test's scratch directory
    /// takes that one's list, which is this account's alone, as a user's
    /// own temporary directory hands it on.
    #[cfg(windows)]
    fn private_dir(dir: &Path) {
        std::fs::create_dir(dir).unwrap();
    }

    /// Attach to the run `run` as [`attach_at`] does, trying until its
    /// road takes a front end: on Windows a road has no instance free
    /// from when a front end takes one until the run next looks.
    fn attached_once_free(dir: &Path, run: &RunName) -> File {
        let began = Instant::now();
        loop {
            if let Some(road) = attach_at(dir, run).unwrap() {
                return road;
            }
            assert!(began.elapsed() < BUDGET, "no road to attach to");
            std::thread::yield_now();
        }
    }

    /// A run with a road and nobody on it: no front end has attached.
    fn a_road() -> (Records, RunName, Road) {
        let dir = Records::new();
        let run = run_name();
        let road = Road::open(Held::open(dir.path()).unwrap(), &run).unwrap();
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

        let mut front_end = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        front_end.write_all(YES.as_bytes()).unwrap();
        assert_eq!(answers.next(1), Answered::Yes);

        // It leaves before the next ask, and a second one attaches, which
        // says no.
        drop(front_end);
        assert_eq!(answers.next(2), Answered::Nobody);
        let mut second = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        second.write_all(no(3).as_bytes()).unwrap();
        assert_eq!(answers.next(3), Answered::No);
    }

    /// Two front ends that answer: the first answer read counts, and the
    /// other's, which holds the same ask's token, approves nothing of the
    /// next.
    #[test]
    fn of_two_front_ends_the_first_answer_counts_and_the_late_one_is_dropped() {
        let (dir, run, road) = a_road();
        let (stdin, mut starter) = starter();
        let mut answers = Bounded::of(Some(stdin), Some(road));
        let mut later = attach_at(dir.path(), &run)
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
        let mut front_end = attach_at(dir.path(), &run)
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
        let mut later = attach_at(dir.path(), &run)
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
    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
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
        assert!(attach_at(dir.path(), &run).unwrap().is_none());
    }

    /// macOS's case of how a road is made, by its path, which Linux has
    /// the calls for too. The road is what Linux's is: a FIFO of this
    /// user's that only its owner may open, which a front end attaches to
    /// through the directory, and which is removed with its run.
    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_road_a_worker_for_macos_makes_by_its_path_is_a_fifo_only_its_owner_may_write_which_a_front_end_answers_by()
     {
        let dir = Records::new();
        let run = run_name();
        let road = Road::open_on(OsKind::Macos, Held::open(dir.path()).unwrap(), &run).unwrap();
        let path = road_path(dir.path(), &run);
        let found = std::fs::symlink_metadata(&path).unwrap();
        assert!(found.file_type().is_fifo());
        assert_eq!(found.mode() & 0o7777, 0o600);
        assert_eq!(found.uid(), nix::unistd::geteuid().as_raw());

        let mut answers = Bounded::of(None, Some(road));
        let mut front_end = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        front_end.write_all(YES.as_bytes()).unwrap();
        assert_eq!(answers.next(1), Answered::Yes);

        drop(front_end);
        drop(answers);
        assert!(!path.exists());
    }

    /// Whatever stands under a road's name as the FIFO is made is taken
    /// for no road, by either system's case: a FIFO, a file, and a link
    /// that leads to a FIFO or to nothing. What stood there is left as it
    /// was. [`Road::open`] clears what a killed run left first, so this is
    /// what is put there after that.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn a_name_that_is_taken_is_refused_on(os: OsKind) {
        type Plant = fn(&Path);
        let plant: [(&str, Plant); 4] = [
            ("a FIFO", |path| mkfifo(path, ROAD_MODE).unwrap()),
            ("a file", |path| std::fs::write(path, "").unwrap()),
            ("a link to a FIFO", |path| {
                let fifo = path.with_extension("theirs");
                mkfifo(&fifo, ROAD_MODE).unwrap();
                std::os::unix::fs::symlink(&fifo, path).unwrap();
            }),
            ("a link to nothing", |path| {
                std::os::unix::fs::symlink(path.with_extension("nothing"), path).unwrap();
            }),
        ];
        for (what, plant) in plant {
            let dir = Records::new();
            let name = road_name(&run_name());
            let path = dir.path().join(&name);
            plant(&path);
            let before = std::fs::symlink_metadata(&path).unwrap();

            let error = make_fifo(os, &Held::open(dir.path()).unwrap(), &name).expect_err(what);
            assert_eq!(
                error.kind(),
                io::ErrorKind::AlreadyExists,
                "{what}: {error}"
            );
            let after = std::fs::symlink_metadata(&path).unwrap();
            assert_eq!(
                (after.ino(), after.file_type()),
                (before.ino(), before.file_type()),
                "{what}"
            );
        }
    }

    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_worker_for_macos_refuses_a_path_already_there_as_its_road_and_leaves_it() {
        a_name_that_is_taken_is_refused_on(OsKind::Macos);
    }

    // Rests on Linux's case, `mkfifoat`, which `nix` has on no Apple target.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_worker_for_linux_makes_its_road_through_the_directory_it_holds_and_refuses_a_name_already_there()
     {
        let dir = Records::new();
        let name = road_name(&run_name());
        make_fifo(OsKind::Linux, &Held::open(dir.path()).unwrap(), &name).unwrap();
        let found = std::fs::symlink_metadata(dir.path().join(&name)).unwrap();
        assert!(found.file_type().is_fifo());
        assert_eq!(found.mode() & 0o7777, 0o600);

        a_name_that_is_taken_is_refused_on(OsKind::Linux);
    }

    /// A worker for macOS makes its FIFO by the path, so a swap of the
    /// records' directory between its open and the road's making puts
    /// the FIFO in the directory that stands at the path. The run finds
    /// none in the one it holds and is refused: it reads no road there.
    /// The stray FIFO is this user's, and only its owner may write it.
    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_worker_for_macos_whose_records_directory_is_swapped_before_its_road_is_made_is_refused_and_has_no_road()
     {
        let records = Records::new();
        let run = run_name();
        let held = Held::open(records.path()).unwrap();
        let moved = records.scratch.path().join("moved");
        std::fs::rename(records.path(), &moved).unwrap();
        private_dir(records.path());

        let Err(error) = Road::open_on(OsKind::Macos, held, &run) else {
            panic!("a road was made in a directory the run does not hold");
        };
        assert!(
            error
                .to_string()
                .contains("it is not in the records' directory this run holds"),
            "{error}"
        );
        assert_eq!(std::fs::read_dir(&moved).unwrap().count(), 0);
        assert!(attach_at(&moved, &run).unwrap().is_none());
        let stray = std::fs::symlink_metadata(road_path(records.path(), &run)).unwrap();
        assert!(stray.file_type().is_fifo());
        assert_eq!(stray.mode() & 0o7777, 0o600);
        assert_eq!(stray.uid(), nix::unistd::geteuid().as_raw());
        // Nobody reads it, so nobody attaches to it.
        assert!(attach_at(records.path(), &run).unwrap().is_none());
    }

    /// A run that ends removes the road it made, and nothing else that
    /// stands under the road's name by then.
    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_run_that_ends_leaves_what_stands_under_its_road_s_name_and_is_not_the_road_it_made() {
        let (dir, run, road) = a_road();
        let path = road_path(dir.path(), &run);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "").unwrap();

        drop(road);
        assert!(path.exists());
    }

    /// A road a killed run left has no reader, so nobody attaches to it,
    /// and the next apply's road takes its place.
    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_road_left_by_a_killed_run_takes_no_front_end_and_is_removed_as_the_next_road_is_made() {
        let dir = Records::new();
        let killed = run_name();
        let left = road_path(dir.path(), &killed);
        mkfifo(&left, ROAD_MODE).unwrap();
        assert!(attach_at(dir.path(), &killed).unwrap().is_none());
        // A file that is no road is left as it is.
        let beside = dir.path().join("notes.answers");
        std::fs::write(&beside, "").unwrap();

        let next = killed.later(RunKind::Apply).unwrap();
        let _road = Road::open(Held::open(dir.path()).unwrap(), &next).unwrap();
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
        let front_end = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");

        let stdin = format!("{}{}{}", yes(0), yes(1), yes(2).trim_end());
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
        let front_end = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        let padded = format!("{:<width$}\n", YES.trim_end(), width = LINE_MAX - 1);
        assert_eq!(padded.len(), LINE_MAX);
        pass_on(format!("{padded}{NO}").as_bytes(), front_end);

        assert_eq!(answers.next(1), Answered::Yes);
        // Nothing of the first line is left over as a line of its own: the
        // next line read is the no, which holds another ask's token than
        // that of 2.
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
            let front_end = attach_at(dir.path(), &run)
                .unwrap()
                .expect("a road to attach to");
            let padded = format!("{:<long$}junk\n", YES.trim_end());
            let next = yes(2);
            pass_on(format!("{padded}{next}").as_bytes(), front_end);

            assert_eq!(
                answers.next(1),
                Answered::NotAnAnswer,
                "{long} bytes and more"
            );
            assert_eq!(answers.next(2), Answered::Yes, "{long} bytes and more");
        }
    }

    /// What a stdin ends on with no newline, where that is longer than a
    /// line can be, is a no by either door: the run's own stdin reads it
    /// so, and the reading worker passes it on as a line that is no answer.
    #[test]
    fn what_a_stdin_ends_on_unended_and_too_long_is_a_no_by_either_door() {
        let unended = format!("{:<width$}", YES.trim_end(), width = LINE_MAX + 1);

        // Written beside the run's read: the pipe a test's starter
        // writes holds no more than a line on Windows.
        let (mut answers, mut starter) = answered_by_its_starter();
        let line = unended.clone();
        let writing = std::thread::spawn(move || starter.write_all(line.as_bytes()).unwrap());
        assert_eq!(answers.next(1), Answered::NotAnAnswer);
        writing.join().unwrap();

        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        let front_end = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        pass_on(unended.as_bytes(), front_end);
        assert_eq!(answers.next(1), Answered::NotAnAnswer);
    }

    /// A front end is there as the ask begins to wait, and leaves from
    /// another thread: whichever comes first, nobody is left.
    #[test]
    fn a_front_end_that_leaves_while_the_ask_waits_leaves_nobody_there() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        let front_end = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        let leaving = std::thread::spawn(move || drop(front_end));
        assert_eq!(answers.next(1), Answered::Nobody);
        leaving.join().unwrap();
    }

    /// A clock that says each time it is read, so a test knows how far an
    /// ask has come. [`Answers::attend`] reads it once as the ask is
    /// written, and next once a look has found someone there.
    struct Telling {
        clock: Monotonic,
        read: mpsc::Sender<()>,
    }

    impl Clock for Telling {
        fn now(&self) -> Duration {
            // Nobody listens once the test has heard what it waited for.
            let _ = self.read.send(());
            self.clock.now()
        }
    }

    /// A front end is there at the run's look, and leaves with no answer
    /// once the run has looked: the wait is what has to end, and nobody is
    /// left. A Mac's `poll` says nothing of that leaving, so the wait
    /// there ends by its time (`LOOK_AGAIN`).
    #[test]
    fn a_front_end_that_leaves_once_the_run_has_looked_and_found_it_there_leaves_nobody_there() {
        let (dir, run, road) = a_road();
        let (read, readings) = mpsc::channel();
        let clock = Telling {
            clock: Monotonic::start(),
            read,
        };
        let mut answers = Bounded::over(Answers::of(None, Some(road), clock));
        let front_end = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        let leaving = std::thread::spawn(move || {
            for reading in ["as the ask was written", "once a look found someone there"] {
                readings
                    .recv_timeout(BUDGET)
                    .unwrap_or_else(|_| panic!("the clock was not read {reading}"));
            }
            drop(front_end);
        });
        assert_eq!(answers.next(1), Answered::Nobody);
        leaving.join().unwrap();
    }

    /// A road that is gone from under its run cannot be opened again, so no
    /// wait on it could end: the run reads it no more.
    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_road_that_cannot_be_opened_again_is_read_no_more() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        std::fs::remove_file(road_path(dir.path(), &run)).unwrap();

        assert_eq!(answers.next(1), Answered::Nobody);
        assert!(!answers.reads_its_road());
        assert_eq!(answers.next(2), Answered::Nobody);
    }

    /// What stands at the records' path once another user has swapped it.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    #[derive(Debug, Clone, Copy)]
    enum Swap {
        /// A directory of theirs.
        Directory,

        /// A link to a directory of theirs.
        Link,
    }

    /// Play a user who can write the directory above the records', once
    /// the run `run` has made its road: move the records' directory away,
    /// and put at its path a directory, or a link to one, that holds a FIFO
    /// under the road's name with a yes to each of the asks 1 to 3 in it.
    ///
    /// The directory is one a check of the path would pass, and the FIFO
    /// one a check of it would: a test runs as one user. Returns what
    /// holds that FIFO open, so that the lines stay in it, and where the
    /// run's own directory went.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn swapped(records: &Records, run: &RunName, swap: Swap) -> (File, PathBuf) {
        let moved = records.scratch.path().join("moved");
        std::fs::rename(records.path(), &moved).unwrap();
        let theirs = match swap {
            Swap::Directory => records.path().to_owned(),
            Swap::Link => {
                let theirs = records.scratch.path().join("theirs");
                std::os::unix::fs::symlink(&theirs, records.path()).unwrap();
                theirs
            }
        };
        private_dir(&theirs);
        let planted = road_path(&theirs, run);
        mkfifo(&planted, ROAD_MODE).unwrap();
        let mut held = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(road_path(records.path(), run))
            .unwrap();
        for ask in 1..=3 {
            held.write_all(yes(ask).as_bytes()).unwrap();
        }
        (held, moved)
    }

    /// The run reads answers only from the road it made, in the directory
    /// it checked. Its starter is there and says nothing, so the ask
    /// waits, and each time the wait ends the run looks again: the first
    /// look finds the road it made with nobody on it, and opens it again.
    /// No look reads the yes that waits at the road's path, and once the
    /// starter leaves the ask has nobody.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn reads_no_yes_once_its_records_directory_is_swapped_for(swap: Swap) {
        let (records, run, road) = a_road();
        let (stdin, starter) = starter();
        let mut answers = Bounded::of(Some(stdin), Some(road));
        let _theirs = swapped(&records, &run, swap);

        for look in 1..=3 {
            assert_eq!(answers.looks_at(1), Took::Open, "look {look}");
        }
        let leaving = std::thread::spawn(move || drop(starter));
        assert_eq!(answers.next(1), Answered::Nobody);
        leaving.join().unwrap();
        assert!(answers.reads_its_road(), "the road it made is still read");
    }

    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_run_whose_records_directory_is_renamed_away_reads_no_yes_from_a_road_in_the_directory_put_at_its_path()
     {
        reads_no_yes_once_its_records_directory_is_swapped_for(Swap::Directory);
    }

    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_run_whose_records_directory_gives_way_to_a_link_reads_no_yes_from_a_road_in_the_directory_it_leads_to()
     {
        reads_no_yes_once_its_records_directory_is_swapped_for(Swap::Link);
    }

    /// A run makes its road in the directory it began its record
    /// through, which it holds: a swap between the two leaves the road
    /// where the record is, and nothing at the path.
    // Rests on Linux's case, `mkfifoat`: a worker for macOS is refused
    // there, as its own test of the swap holds.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_run_whose_records_directory_is_swapped_before_its_road_is_made_makes_the_road_in_the_directory_it_opened()
     {
        let records = Records::new();
        let run = run_name();
        let held = Held::open(records.path()).unwrap();
        let moved = records.scratch.path().join("moved");
        std::fs::rename(records.path(), &moved).unwrap();
        private_dir(records.path());

        let _road = Road::open(held, &run).unwrap();

        let made = std::fs::symlink_metadata(road_path(&moved, &run)).unwrap();
        assert!(made.file_type().is_fifo());
        assert_eq!(std::fs::read_dir(records.path()).unwrap().count(), 0);
        assert!(attach_at(&moved, &run).unwrap().is_some());
        assert!(attach_at(records.path(), &run).unwrap().is_none());
    }

    /// A front end that attached before the swap holds the road the run
    /// made, and still answers. Once it leaves, the run opens that road
    /// again, through the directory it holds: the next ask has nobody,
    /// whatever waits at the path, and a front end that finds the road
    /// where the directory went answers the one after.
    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_front_end_that_attached_before_the_records_directory_was_swapped_still_answers_the_run() {
        for swap in [Swap::Directory, Swap::Link] {
            let (records, run, road) = a_road();
            let mut answers = Bounded::of(None, Some(road));
            let mut front_end = attach_at(records.path(), &run)
                .unwrap()
                .expect("a road to attach to");
            let (_theirs, moved) = swapped(&records, &run, swap);

            front_end.write_all(yes(1).as_bytes()).unwrap();
            assert_eq!(answers.next(1), Answered::Yes, "{swap:?}");

            drop(front_end);
            // The first of these opens the road again, and the second
            // reads what was opened.
            assert_eq!(answers.next(2), Answered::Nobody, "{swap:?}");
            assert_eq!(answers.next(2), Answered::Nobody, "{swap:?}");
            assert!(answers.reads_its_road(), "{swap:?}");

            let mut found = attach_at(&moved, &run)
                .unwrap()
                .expect("the road the run made, where its directory went");
            found.write_all(yes(3).as_bytes()).unwrap();
            assert_eq!(answers.next(3), Answered::Yes, "{swap:?}");
        }
    }

    /// A FIFO made at `path` with the permission bits `mode`, held open to
    /// read as a run holds its road.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn a_fifo_read_at(path: &Path, mode: u32) -> File {
        mkfifo(path, ROAD_MODE).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(path)
            .unwrap()
    }

    /// Whether some process holds the FIFO behind `reader` open to write:
    /// a read of it finds nothing and no end.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn has_a_writer(mut reader: &File) -> bool {
        match reader.read(&mut [0]) {
            Ok(0) => false,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => true,
            read => panic!("the FIFO holds a line nobody wrote: {read:?}"),
        }
    }

    /// A reading worker passes a person's answers on, so it attaches to
    /// nothing but a road only this user and root can write on, in a
    /// directory of this user's alone. Each thing here is read by a
    /// reader, as a run reads its road, so an open of it to write is not
    /// refused for want of one.
    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_reading_worker_refuses_a_road_that_is_no_fifo_of_its_user_s_with_mode_0600_and_attaches_to_none()
     {
        let run = run_name();

        // A FIFO that more than its owner may open, or that is not as a
        // run makes its road.
        for mode in [0o660, 0o620, 0o606, 0o602, 0o640, 0o604, 0o700] {
            let records = Records::new();
            let reader = a_fifo_read_at(&road_path(records.path(), &run), mode);
            let refused = attach_at(records.path(), &run);
            assert!(refused.is_err(), "mode {mode:o}: {refused:?}");
            assert!(!has_a_writer(&reader), "mode {mode:o}");
        }

        // A file that is no FIFO.
        let records = Records::new();
        std::fs::write(road_path(records.path(), &run), "").unwrap();
        let refused = attach_at(records.path(), &run);
        assert!(refused.is_err(), "a file: {refused:?}");

        // A link to a road, which is not the road.
        let records = Records::new();
        let elsewhere = records.scratch.path().join("elsewhere");
        let reader = a_fifo_read_at(&elsewhere, 0o600);
        std::os::unix::fs::symlink(&elsewhere, road_path(records.path(), &run)).unwrap();
        let refused = attach_at(records.path(), &run);
        assert!(refused.is_err(), "a link: {refused:?}");
        assert!(!has_a_writer(&reader), "a link");

        // A road in a directory that is not this user's alone.
        let records = Records::new();
        let reader = a_fifo_read_at(&road_path(records.path(), &run), 0o600);
        std::fs::set_permissions(records.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
        let refused = attach_at(records.path(), &run);
        assert!(
            refused.is_err(),
            "a directory a group may read: {refused:?}"
        );
        assert!(!has_a_writer(&reader), "a directory a group may read");

        // And the road a run makes takes one.
        let (records, run, _road) = a_road();
        let attached = attach_at(records.path(), &run).unwrap();
        assert!(attached.is_some());
    }

    /// A cancel is heard while an ask stands, by either door, ahead of
    /// nothing its front end wrote before it: a front end's lines are
    /// read in order.
    #[test]
    fn a_cancel_ends_an_ask_by_either_door_and_an_answer_its_front_end_wrote_before_it_still_counts()
     {
        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(CancelRun::LINE.as_bytes()).unwrap();
        assert_eq!(answers.heard_at(1), Heard::Cancel);

        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        assert!(cancel_at(dir.path(), &run).unwrap(), "a road to cancel by");
        assert_eq!(answers.heard_at(1), Heard::Cancel);

        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        let mut front_end = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        front_end.write_all(YES.as_bytes()).unwrap();
        front_end.write_all(CancelRun::LINE.as_bytes()).unwrap();
        assert_eq!(answers.next(1), Answered::Yes);
        assert_eq!(answers.heard_at(2), Heard::Cancel);
    }

    /// Two front ends' lines are read in the order they were written.
    // Rests on a FIFO, which holds what every front end wrote in the
    // order it was written. On Windows each front end has an instance of
    // the pipe to itself, and the run reads them in the order the front
    // ends came.
    #[cfg(unix)]
    #[test]
    fn an_answer_one_front_end_wrote_before_another_s_cancel_still_counts() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        let mut front_end = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        front_end.write_all(YES.as_bytes()).unwrap();
        assert!(cancel_at(dir.path(), &run).unwrap(), "a road to cancel by");
        assert_eq!(answers.next(1), Answered::Yes);
        assert_eq!(answers.heard_at(2), Heard::Cancel);
    }

    /// A cancel reaches a run that answers itself, and one that asks
    /// nothing, by its road.
    #[test]
    fn a_cancel_is_heard_by_a_run_under_yes_at_its_ask_and_between_asks() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::over(Answers::yes(None, Some(road)));
        assert_eq!(answers.next(0), Answered::Yes);
        assert!(!answers.canceled_between_asks());

        assert!(cancel_at(dir.path(), &run).unwrap(), "a road to cancel by");
        assert_eq!(answers.heard_at(1), Heard::Cancel);

        assert!(cancel_at(dir.path(), &run).unwrap(), "a road to cancel by");
        assert!(answers.canceled_between_asks());
    }

    /// The cancel that opens the road, writes and closes is there for
    /// that instant alone: an ask after it finds nobody.
    #[test]
    fn whoever_cancels_is_no_front_end_once_the_cancel_is_written() {
        let (dir, run, road) = a_road();
        let mut answers = Bounded::of(None, Some(road));
        assert!(cancel_at(dir.path(), &run).unwrap(), "a road to cancel by");
        assert!(answers.canceled_between_asks());
        assert_eq!(answers.next(1), Answered::Nobody);
    }

    /// A line that holds the ask's token and a yes, and a key more, is no
    /// answer: at the ask it is a no that says so, and where no ask stands
    /// it is dropped, and answers no later ask.
    #[test]
    fn a_yes_with_a_key_more_is_a_no_at_an_ask_and_dropped_where_none_stands() {
        const KEY_MORE: &str =
            "{\"token\":\"01010101010101010101010101010101\",\"action\":\"apply\",\"x\":1}\n";

        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(KEY_MORE.as_bytes()).unwrap();
        starter.write_all(YES.as_bytes()).unwrap();
        assert_eq!(answers.next(1), Answered::NotAnAnswer);

        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(KEY_MORE.as_bytes()).unwrap();
        assert!(!answers.canceled_between_asks());
        drop(starter);
        assert_eq!(answers.next(1), Answered::Nobody);
    }

    /// What is read while no ask stands is dropped, and kept for no later
    /// ask: a yes that holds the next ask's token, which no front end can
    /// hold yet, and a line that is no answer, which stops nothing outside
    /// an ask.
    #[test]
    fn what_is_read_while_no_ask_stands_is_dropped_and_answers_no_later_ask() {
        let (mut answers, mut starter) = answered_by_its_starter();
        starter.write_all(YES.as_bytes()).unwrap();
        starter.write_all(b"stop it\n").unwrap();
        assert!(!answers.canceled_between_asks());

        drop(starter);
        assert_eq!(answers.next(1), Answered::Nobody);
    }

    /// The road of a run in flight is left as the next road is made: a
    /// preview begins beside an apply. A run holds its record's lock, so
    /// here the test holds it.
    // Rests on a road that is a FIFO, a file beside the run's record,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_road_of_a_run_in_flight_is_left_as_another_run_makes_its_own() {
        let (dir, run, _road) = a_road();
        let record = File::create(dir.path().join(format!("{run}.jsonl"))).unwrap();
        record.lock().unwrap();

        let beside = run.later(RunKind::Preview).unwrap();
        let _preview = Road::open(Held::open(dir.path()).unwrap(), &beside).unwrap();
        assert!(road_path(dir.path(), &run).exists());
        assert!(
            attach_at(dir.path(), &run).unwrap().is_some(),
            "the run in flight still takes a front end"
        );
    }

    /// The answers of a run whose starter answers and that has no road,
    /// timed by a clock the test steps, with the starter's end and the
    /// clock.
    fn timed() -> (Bounded, PipeWriter, Driven) {
        let (stdin, starter) = starter();
        let clock = Driven::default();
        let answers = Bounded::timed_by(Some(stdin), None, clock.clone());
        (answers, starter, clock)
    }

    /// The starter is there by its door all along, and never answers: the
    /// ask stands until ten minutes have passed on the clock, and not
    /// past them, and the wait then ends as `Answered::TimedOut`. Nothing
    /// the front end writes moves that end: an answer to another ask is
    /// dropped, and the time runs on.
    #[test]
    fn a_question_with_an_open_door_and_no_answer_gives_up_once_ten_minutes_have_passed_on_the_clock_and_not_before()
     {
        assert_eq!(ASK_LIMIT, Duration::from_secs(600));
        let (mut answers, mut starter, clock) = timed();
        let written = clock.now();
        assert_eq!(answers.stands_at(1, written), None);
        clock.advance_to(ASK_LIMIT - TICK);
        starter.write_all(yes(2).as_bytes()).unwrap();
        assert_eq!(answers.stands_at(1, written), None);

        clock.advance_to(ASK_LIMIT);
        assert_eq!(
            answers.stands_at(1, written),
            Some(Heard::Answered(Answered::TimedOut))
        );
    }

    /// A line that is in counts, however late the run comes to read it: a
    /// yes written before the limit and read past it is a yes.
    #[test]
    fn a_yes_written_before_the_time_ran_out_counts_though_the_run_reads_it_after() {
        let (mut answers, mut starter, clock) = timed();
        let written = clock.now();
        starter.write_all(yes(1).as_bytes()).unwrap();
        clock.advance_to(ASK_LIMIT * 2);
        assert_eq!(
            answers.stands_at(1, written),
            Some(Heard::Answered(Answered::Yes))
        );
    }

    /// The wait itself, as the listener makes it, for an ask written as
    /// the clock read nothing: the clock reads the limit as the wait
    /// begins, so the wait ends at its first look, with no sleep. What it
    /// returns says which of the two it was, and the worker's log line is
    /// written from that.
    #[test]
    fn an_ask_whose_time_ran_out_is_told_from_one_whose_doors_closed_by_what_the_wait_returns() {
        let (stdin, starter) = starter();
        let clock = Driven::default();
        let mut answers = Bounded::timed_by(Some(stdin), None, clock.clone());
        clock.advance_to(ASK_LIMIT);
        let written = Some(Duration::ZERO);
        assert_eq!(
            answers.heard(1, written),
            Heard::Answered(Answered::TimedOut)
        );
        // The door is still open: the next ask finds it so.
        assert_eq!(answers.stands_at(2, clock.now()), None);

        drop(starter);
        assert_eq!(answers.heard(3, written), Heard::Answered(Answered::Nobody));
    }

    /// The password `heard` holds.
    fn given(heard: Heard) -> String {
        match heard {
            Heard::Password(Password(password)) => password.expose_secret().clone(),
            other => panic!("the ask was ended by {other:?}"),
        }
    }

    #[test]
    fn a_password_s_line_that_holds_the_token_of_the_ask_for_one_is_its_answer_by_the_starter_s_stdin_and_by_the_road()
     {
        let (mut answers, mut starter) = answered_by_its_starter();
        starter
            .write_all(password_for(1, "hunter2 \"quoted\"").as_bytes())
            .unwrap();
        assert_eq!(given(answers.heard_for_a_password(1)), "hunter2 \"quoted\"");

        let (dir, run, road) = a_road();
        let mut answers = Bounded::over(of_a_road(road));
        let road = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        pass_on(password_for(2, "by the road").as_bytes(), road);
        assert_eq!(given(answers.heard_for_a_password(2)), "by the road");
    }

    /// A yes is no password: a run under `--yes` reads its doors at the
    /// password's ask, by its stdin and by its road, and still answers
    /// every ask about a change itself.
    #[test]
    fn under_yes_the_password_s_ask_is_answered_by_a_front_end_alone_and_an_ask_about_a_change_by_the_run()
     {
        let (stdin, mut starter) = starter();
        let (dir, run, road) = a_road();
        let mut answers = Bounded::over(Answers::yes(Some(stdin), Some(road)));

        assert_eq!(answers.next(1), Answered::Yes);
        starter
            .write_all(password_for(2, "by stdin").as_bytes())
            .unwrap();
        assert_eq!(given(answers.heard_for_a_password(2)), "by stdin");
        let by_the_road = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        pass_on(password_for(3, "by the road").as_bytes(), by_the_road);
        assert_eq!(given(answers.heard_for_a_password(3)), "by the road");
        assert_eq!(answers.next(4), Answered::Yes);
    }

    /// The answers of a run that has a road and no starter, timed by a
    /// clock the test steps: a run nobody can type into, as one under the
    /// plain log. Under `--yes` where `yes` says so.
    ///
    /// The records' directory comes first, so a test that takes the four
    /// apart drops it last: on Windows a directory that a road holds open
    /// is not removed.
    fn with_nobody_there(yes: bool) -> (Records, Bounded, RunName, Driven) {
        let (dir, run, road) = a_road();
        let clock = Driven::default();
        let answers = Answers {
            yes,
            ..Answers::of(None, Some(road), clock.clone())
        };
        (dir, Bounded::over(answers), run, clock)
    }

    /// A closed door ends an ask about a change at once: with no starter
    /// and nobody on the road, and once a starter that was there has left.
    /// The password's ask waits its ten minutes with every door closed,
    /// for someone to come, under `--yes` too, and ends there as one
    /// nobody answered. The password's ask of a run with no road, which
    /// nobody can come to, has nobody there at once.
    #[test]
    fn a_closed_door_ends_a_question_s_wait_at_once_and_the_password_s_ask_waits_its_ten_minutes_with_every_door_closed()
     {
        let (_dir, mut answers, _run, clock) = with_nobody_there(false);
        assert_eq!(
            answers.stands_at(1, clock.now()),
            Some(Heard::Answered(Answered::Nobody))
        );
        let (mut answers, starter, clock) = timed();
        assert_eq!(answers.stands_at(1, clock.now()), None);
        drop(starter);
        assert_eq!(
            answers.stands_at(1, clock.now()),
            Some(Heard::Answered(Answered::Nobody)),
            "no time has passed on the clock"
        );

        for yes in [false, true] {
            let (_dir, mut answers, _run, clock) = with_nobody_there(yes);
            let written = clock.now();
            assert_eq!(answers.password_stands_at(1, written), None, "{yes}");
            clock.advance_to(ASK_LIMIT - TICK);
            assert_eq!(answers.password_stands_at(1, written), None, "{yes}");
            clock.advance_to(ASK_LIMIT);
            assert_eq!(
                answers.password_stands_at(1, written),
                Some(Heard::Answered(Answered::TimedOut)),
                "{yes}"
            );
        }
        let mut no_road = Bounded::of(None, None);
        assert_eq!(
            no_road.heard_for_a_password(1),
            Heard::Answered(Answered::Nobody)
        );
    }

    /// The wait is for a person: a front end that attaches by the road
    /// late in it, through a reading worker, and writes the password's
    /// line gives the run its password.
    #[test]
    fn a_front_end_that_attaches_by_the_road_while_a_run_with_nobody_there_waits_gives_the_password_with_its_line()
     {
        let (dir, mut answers, run, clock) = with_nobody_there(true);
        assert_eq!(answers.password_stands_at(1, clock.now()), None);
        clock.advance_to(ASK_LIMIT - TICK);

        let road = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        pass_on(password_for(1, "typed at a terminal").as_bytes(), road);
        assert_eq!(
            given(answers.heard_for_a_password(1)),
            "typed at a terminal"
        );
    }

    /// A front end that shows the box and gives no password keeps the ask
    /// no longer than its ten minutes, and one that left before them
    /// leaves the run to wait the rest out for the next, under `--yes`
    /// too.
    #[test]
    fn a_front_end_at_the_password_s_ask_that_gives_none_keeps_it_no_longer_and_the_run_waits_the_rest_out_once_it_has_left()
     {
        for (yes, leaves) in [(false, false), (true, false), (false, true), (true, true)] {
            let (dir, mut answers, run, clock) = with_nobody_there(yes);
            let front_end = attach_at(dir.path(), &run)
                .unwrap()
                .expect("a road to attach to");
            let written = clock.now();
            let front_end = (!leaves).then_some(front_end);
            clock.advance_to(ASK_LIMIT - TICK);
            let stands = answers.password_stands_at(1, written);
            assert_eq!(stands, None, "{yes} {leaves}");
            clock.advance_to(ASK_LIMIT);
            assert_eq!(
                answers.password_stands_at(1, written),
                Some(Heard::Answered(Answered::TimedOut)),
                "{yes} {leaves}"
            );
            drop(front_end);
        }
    }

    /// A cancel names no ask and needs no front end: it ends the wait of
    /// a run with nobody there.
    #[test]
    fn a_cancel_ends_the_wait_at_the_password_s_ask_of_a_run_with_nobody_there() {
        let (dir, mut answers, run, _clock) = with_nobody_there(true);
        assert_eq!(answers.password_stands_at(1, Duration::ZERO), None);
        assert!(cancel_at(dir.path(), &run).unwrap());
        assert_eq!(answers.heard_for_a_password(1), Heard::Cancel);
    }

    /// What is left of the time is read off the clock's two readings
    /// alone. Once it has run out the wait is given no time, and ends at
    /// once for the next look to end the ask. `poll` is given no less
    /// than the limit it is handed.
    // Rests on `poll`, whose timeout Unix's wait is given.
    #[cfg(unix)]
    #[test]
    fn what_is_left_of_the_time_is_read_off_the_clock_and_poll_is_given_no_less_than_its_limit() {
        let written = Duration::from_secs(7);
        assert_eq!(left_of_the_ask(written, written), Some(ASK_LIMIT));
        assert_eq!(
            left_of_the_ask(written, written + ASK_LIMIT - TICK),
            Some(TICK)
        );
        assert_eq!(left_of_the_ask(written, written + ASK_LIMIT), None);
        assert_eq!(left_of_the_ask(written, written + ASK_LIMIT * 3), None);

        assert_eq!(poll_timeout(None), PollTimeout::NONE);
        let waited = |limit: Duration| poll_timeout(Some(limit)).as_millis().map(u128::from);
        assert_eq!(waited(Duration::ZERO), Some(1));
        assert_eq!(waited(TICK), Some(2));
        assert_eq!(waited(Duration::from_micros(1)), Some(1));
        assert_eq!(waited(ASK_LIMIT), Some(ASK_LIMIT.as_millis() + 1));
    }

    /// At an ask a run that reads a road waits no longer than
    /// [`LOOK_AGAIN`] before it looks again, however much is left of the
    /// ask, and a run with no road waits what is left. Between asks
    /// neither wait has an end. Unix's wait is given this, since a Mac's
    /// `poll` says nothing of a road's last front end leaving.
    #[test]
    fn at_an_ask_a_run_that_reads_a_road_looks_again_within_a_tenth_of_a_second_and_between_asks_no_wait_has_an_end()
     {
        assert_eq!(LOOK_AGAIN, Duration::from_millis(100));
        let left = Some(ASK_LIMIT);
        assert_eq!(until_the_next_look(left, true), Some(LOOK_AGAIN));
        assert_eq!(until_the_next_look(Some(TICK), true), Some(TICK));
        assert_eq!(until_the_next_look(left, false), left);
        assert_eq!(until_the_next_look(None, true), None);
        assert_eq!(until_the_next_look(None, false), None);
    }

    /// What a test asks of a [`Listener`], bounded: a look or an ask that
    /// hangs fails its test within [`BUDGET`], and does not hang the suite.
    async fn within_budget(asked: impl Future<Output = ()>) {
        tokio::time::timeout(BUDGET, asked)
            .await
            .unwrap_or_else(|_| panic!("the listener had not said after {BUDGET:?}"));
    }

    /// The listener reads from the run's start to its end: a cancel that
    /// was written before the run looks is seen by that look, with no wait
    /// on the listener's own thread.
    #[tokio::test]
    async fn a_cancel_written_before_the_run_looks_is_seen_by_that_look() {
        let (dir, run, road) = a_road();
        let listener = Listener::start(of_a_road(road), watch::channel(false).0).unwrap();
        let looks = async {
            assert!(!listener.canceled().await);

            assert!(cancel_at(dir.path(), &run).unwrap(), "a road to cancel by");
            assert!(listener.canceled().await);
            // It stands: every later look says so, and an ask is ended by
            // it.
            assert!(listener.canceled().await);
            listener.stand().await;
            assert_eq!(listener.ask(token(1), Wants::Approval).await, Asked::Cancel);
        };
        within_budget(looks).await;

        drop(listener);
        assert!(
            attach_at(dir.path(), &run).unwrap().is_none(),
            "the road went with it"
        );
        // Rests on a road that is a FIFO, a file beside the run's
        // record, which Unix alone has.
        #[cfg(unix)]
        assert!(!road_path(dir.path(), &run).exists());
    }

    /// An ask stands from before it is written. An answer the listener
    /// read before that is dropped, and one written once the ask stands
    /// is kept for it, though the ask itself is asked later.
    #[tokio::test]
    async fn an_answer_written_once_the_ask_stands_counts_and_one_read_before_it_is_dropped() {
        let (dir, run, road) = a_road();
        let listener = Listener::start(of_a_road(road), watch::channel(false).0).unwrap();
        let mut front_end = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");

        let asks = async {
            front_end.write_all(YES.as_bytes()).unwrap();
            // The look reads the yes, with no ask standing.
            assert!(!listener.canceled().await);
            listener.stand().await;
            front_end.write_all(NO.as_bytes()).unwrap();
            assert_eq!(
                listener.ask(token(1), Wants::Approval).await,
                Asked::Answered(Answered::No)
            );

            listener.stand().await;
            drop(front_end);
            assert_eq!(
                listener.ask(token(2), Wants::Approval).await,
                Asked::Answered(Answered::Nobody)
            );
        };
        within_budget(asks).await;
    }

    /// A line written unseen approves nothing, though it is whole: a
    /// front end writes a yes onto the road with a token it made up, and
    /// leaves, before the ask stands. Then, once the ask stands, another
    /// writes one for each of four asks, and leaves, and so does the
    /// starter on the worker's stdin. Each ask then has nobody to answer
    /// it. One line more says yes to an epoch, which anyone could count
    /// ahead: it holds no token, so it is a no, and never a yes.
    #[tokio::test]
    async fn a_yes_written_unseen_before_the_ask_or_once_it_stands_holds_no_token_of_the_ask_and_approves_nothing()
     {
        let (dir, run, road) = a_road();
        let (stdin, mut starter) = starter();
        let listener = Listener::start(
            Answers::of(Some(stdin), Some(road), Monotonic::start()),
            watch::channel(false).0,
        )
        .unwrap();

        // Before the ask stands. Whenever the run reads the line, with no
        // ask standing or at the ask, it holds no token of that ask.
        let mut early = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        early.write_all(yes(1).as_bytes()).unwrap();
        drop(early);

        // Once it stands.
        let mut front_end = attached_once_free(dir.path(), &run);
        let asks = async {
            listener.stand().await;
            for guessed in 1..=4 {
                front_end.write_all(yes(guessed).as_bytes()).unwrap();
                starter.write_all(yes(guessed).as_bytes()).unwrap();
            }
            drop(front_end);
            drop(starter);
            // The run's asks hold tokens that nothing above could.
            for asked in 11..=14 {
                assert_eq!(
                    listener.ask(token(asked), Wants::Approval).await,
                    Asked::Answered(Answered::Nobody)
                );
                listener.stand().await;
            }

            let front_end = attach_at(dir.path(), &run)
                .unwrap()
                .expect("a road to attach to");
            pass_on(NAMES_AN_EPOCH.as_bytes(), front_end);
            assert_eq!(
                listener.ask(token(15), Wants::Approval).await,
                Asked::Answered(Answered::NotAnAnswer)
            );
        };
        within_budget(asks).await;
    }

    /// A listener whose run waits on an ask no more is ended with the
    /// run: dropping it returns, though a front end is there and silent.
    #[tokio::test]
    async fn a_listener_at_an_ask_nobody_answers_ends_with_its_run() {
        let (dir, run, road) = a_road();
        let listener = Listener::start(of_a_road(road), watch::channel(false).0).unwrap();
        let _silent = attach_at(dir.path(), &run)
            .unwrap()
            .expect("a road to attach to");
        listener.stand().await;
        // The ask is told, and its answer is never waited for: so is an
        // ask a signal ends.
        let (reply, _unread) = oneshot::channel();
        assert!(listener.tell(Told::Ask(token(1), Wants::Approval, reply)));

        let ended = tokio::task::spawn_blocking(move || drop(listener));
        tokio::time::timeout(BUDGET, ended)
            .await
            .expect("the listener ended with its run")
            .unwrap();
    }
}

/// What the road's pipe alone shows, on a Windows machine.
// Rests on a named pipe, its access list and an account taken for one
// thread, which Windows alone has.
#[cfg(all(test, windows))]
mod windows_tests {
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle},
        path::Path,
        ptr::null,
    };

    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Security::{ImpersonateAnonymousToken, RevertToSelf},
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
        System::{
            Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE},
            Threading::GetCurrentThread,
        },
    };

    use lusid_apply_stdio::RunKind;

    use super::door_tests::{Records, attach_at, run_name};
    use super::tests::{no, token, yes};
    use super::*;
    use crate::alone::{Entry, alone, security_of_a_pipe, this_account};

    /// Every right to a file or a pipe, `FILE_ALL_ACCESS` in `winnt.h`:
    /// what the system holds for an entry made as `GA`.
    const EVERY_RIGHT: u32 = 0x001f_01ff;

    /// The machine's users' group, as every Windows machine names it: a
    /// well-known SID.
    const USERS: &str = "S-1-5-32-545";

    fn road_in(dir: &Path, run: &RunName) -> Road {
        Road::open(Held::open(dir).unwrap(), run).unwrap()
    }

    /// One look of the run at its front ends, with no ask standing.
    fn look(answers: &mut Answers) -> Took {
        answers.hear(None)
    }

    /// One look of the run at the ask `ask`.
    fn look_at(answers: &mut Answers, ask: u8) -> Took {
        answers.hear(Some(Standing::of(&token(ask), Wants::Approval)))
    }

    /// What `tried` gives on this thread as the anonymous account,
    /// which every Windows machine has and no password opens: another
    /// account than the one the suite runs as.
    fn as_the_anonymous_account<T>(tried: impl FnOnce() -> T) -> T {
        // SAFETY: the thread's own handle needs no closing. The call
        // changes whose rights this thread's opens are held to, until
        // it is taken back below.
        let taken = unsafe { ImpersonateAnonymousToken(GetCurrentThread()) };
        let refused = io::Error::last_os_error();
        assert_ne!(taken, 0, "take the anonymous account: {refused}");
        let gave = tried();
        // SAFETY: the call takes nothing, and gives this thread its
        // process's own account back.
        let back = unsafe { RevertToSelf() };
        assert_ne!(back, 0, "{}", io::Error::last_os_error());
        gave
    }

    /// A pipe `name` that carries both ways, made with the security the
    /// system gives one that is handed none.
    fn a_pipe_with_the_default_security(name: &str) -> File {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: `wide` ends in a zero, and no security is handed.
        let made = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE,
                1,
                0,
                0,
                0,
                null(),
            )
        };
        assert_ne!(made, INVALID_HANDLE_VALUE, "{}", io::Error::last_os_error());
        // SAFETY: the call succeeded, so `made` is an open handle that
        // nothing else owns.
        unsafe { File::from_raw_handle(made) }
    }

    /// Whoever can write on the road can approve a change to the
    /// machine. The pipe's list allows the run's account and no other,
    /// read back off the pipe the run made, and a second account is
    /// refused the road: the anonymous one, which this thread takes. It
    /// opens a pipe with the system's default security to read, so the
    /// refusal is the list's and not of every pipe to that account.
    #[test]
    fn a_road_s_pipe_allows_the_run_s_account_alone_by_its_list_and_another_account_is_refused_it_while_the_run_s_own_attaches()
     {
        let records = Records::new();
        let dir = records.path();
        let run = run_name();
        let road = road_in(dir, &run);
        let account = this_account().unwrap();

        let found = security_of_a_pipe(&road.free).unwrap();
        assert_eq!(
            found.list,
            Some(vec![Entry::Allows {
                account: account.clone(),
                rights: EVERY_RIGHT,
            }]),
            "{found:?}"
        );
        alone(&found, &account).unwrap();

        let control = format!("{}-default", road.name);
        let _default = a_pipe_with_the_default_security(&control);
        let (to_the_road, to_the_default) = as_the_anonymous_account(|| {
            let write = |name: &str| std::fs::OpenOptions::new().write(true).open(name);
            let read = std::fs::OpenOptions::new().read(true).open(&control);
            (write(&road.name), read)
        });
        let refused = to_the_road.expect_err("another account opened the road");
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{refused}");
        to_the_default.expect("the anonymous account reads a pipe of the default security");
        // Nobody came by the road.
        assert!(!is_taken(&road.free).unwrap());

        let mut answers = Answers::of(None, Some(road), Monotonic::start());
        let mut front_end = attach_at(dir, &run)
            .unwrap()
            .expect("the run's own account");
        front_end.write_all(yes(1).as_bytes()).unwrap();
        assert_eq!(look_at(&mut answers, 1), Took::Answer(Answered::Yes));
    }

    /// A process that is no run makes a pipe under a road's name, as a
    /// standard user here. A reading worker passes a person's answers
    /// on, so it holds what it opened to its account's alone and writes
    /// nothing into any other: a pipe whose list lets every account
    /// read, as the system's default does, and one whose list allows
    /// another account beside this one.
    #[test]
    fn a_reading_worker_refuses_a_pipe_under_a_road_s_name_whose_list_lets_another_account_in_and_writes_nothing_into_it()
     {
        let account = this_account().unwrap();
        let run = run_name();
        let with_the_users = format!("D:P(A;;GA;;;{account})(A;;GA;;;{USERS})");
        for security in [None, Some(with_the_users.as_str())] {
            let records = Records::new();
            let held = Held::open(records.path()).unwrap();
            let name = pipe_name(&held.lies_at().to_string_lossy(), &run);
            let planted = match security {
                None => a_pipe_with_the_default_security(&name),
                Some(security) => pipes::make(&name, security, true).unwrap(),
            };

            let refused = attach(&held, &run).expect_err("a pipe that is not this account's alone");

            assert!(
                refused.to_string().contains("is no run's road"),
                "{security:?}: {refused}"
            );
            // The worker came and left, and wrote no byte.
            assert_eq!(
                pipe_holds(planted.as_raw_handle()).unwrap(),
                None,
                "{security:?}"
            );
            // And a run takes no pipe it did not make.
            let Err(taken) = Road::open(held, &run) else {
                panic!("a run took a pipe another process made");
            };
            assert!(matches!(taken, AnswersError::Make { .. }), "{taken}");
        }
    }

    /// A pipe is no file: it is there while its run holds it, beside
    /// the road of another run of the directory, and goes as its run
    /// lets go of it, with nothing left for a later run to clear. A
    /// front end that still holds its end keeps no road there either.
    #[test]
    fn the_road_of_a_run_in_flight_is_kept_as_another_run_makes_its_own_and_the_road_of_a_run_that_ended_is_gone_with_it()
     {
        let records = Records::new();
        let dir = records.path();
        let run = run_name();
        let road = road_in(dir, &run);
        let beside = run.later(RunKind::Preview).unwrap();
        let preview = road_in(dir, &beside);

        let held = attach_at(dir, &run)
            .unwrap()
            .expect("the run in flight takes a front end");
        assert!(attach_at(dir, &beside).unwrap().is_some());

        drop(preview);
        assert!(attach_at(dir, &beside).unwrap().is_none(), "it ended");
        let mut answers = Answers::of(None, Some(road), Monotonic::start());
        assert_eq!(look(&mut answers), Took::Open, "the first is still read");
        assert!(attach_at(dir, &run).unwrap().is_some());

        drop(answers);
        assert!(attach_at(dir, &run).unwrap().is_none(), "it ended");
        // The front end learns it at its next write.
        let gone = (&held)
            .write_all(yes(1).as_bytes())
            .expect_err("no run reads it");
        assert_eq!(gone.kind(), io::ErrorKind::BrokenPipe, "{gone}");
        // Nothing stands in the records' directory for either.
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
    }

    /// Each front end has an instance of the pipe to itself, so a line
    /// one writes in two parts is that front end's line, whatever
    /// another writes between them: on a FIFO the parts would join the
    /// other's. Until the run has looked, the road has no instance for
    /// the next front end, which finds no road and tries again.
    #[test]
    fn two_front_ends_lines_written_in_parts_never_mix_and_the_second_finds_a_road_once_the_run_has_looked()
     {
        let records = Records::new();
        let dir = records.path();
        let run = run_name();
        let mut answers = Answers::of(None, Some(road_in(dir, &run)), Monotonic::start());
        let mut first = attach_at(dir, &run).unwrap().expect("a road to attach to");
        assert!(
            attach_at(dir, &run).unwrap().is_none(),
            "no instance is free yet"
        );
        assert_eq!(look(&mut answers), Took::Open);
        let mut second = attach_at(dir, &run).unwrap().expect("the next instance");

        let (yes, no) = (yes(1), no(2));
        let (yes_begins, yes_ends) = yes.split_at(yes.len() / 2);
        let (no_begins, no_ends) = no.split_at(no.len() / 2);
        first.write_all(yes_begins.as_bytes()).unwrap();
        second.write_all(no_begins.as_bytes()).unwrap();
        assert_eq!(look_at(&mut answers, 1), Took::Open);
        first.write_all(yes_ends.as_bytes()).unwrap();
        assert_eq!(look_at(&mut answers, 1), Took::Answer(Answered::Yes));
        second.write_all(no_ends.as_bytes()).unwrap();
        assert_eq!(look_at(&mut answers, 2), Took::Answer(Answered::No));

        // Each that leaves is one fewer there.
        drop(first);
        assert_eq!(look(&mut answers), Took::Open);
        drop(second);
        assert_eq!(look(&mut answers), Took::Closed);
    }
}
