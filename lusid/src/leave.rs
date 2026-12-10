//! Leaving a run in flight. A run is its worker's own, by every way in: it
//! goes to its end whatever becomes of the `lusid` that started it, which
//! only watches. So where `lusid` goes before a run it watches has ended,
//! it says which run it leaves, and exits with a code of its own.
//!
//! `lusid` leaves a run four ways: a signal ends it, the operator leaves
//! the terminal UI, the program that reads `--json` goes away, or the
//! session to the run's machine closes with no word of the worker's end.
//! Each ends in a [`LeftRun`].
//!
//! Ctrl-C is none of the four where a person gave the command that started
//! the run, an `apply` or a `preview`: it is a person's stop. The first one
//! tells the run to stop ([`stop_watched`]) and `lusid` stays on the run to
//! its end. A second leaves the run, as any other signal does.
//!
//! A `lusid` that follows a run through its record holds nothing of the
//! run, and leaves it too where it stops watching before it has shown how
//! the run ended. It then says which run it stopped following, and exits
//! with the same code: how the run ended was not read here.

use std::{
    fmt,
    io::Write,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex, Once, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

use serde::Deserialize;
use tokio::{
    io::{AsyncRead, ReadBuf},
    signal::unix::{Signal, SignalKind, signal},
    sync::Notify,
};

use lusid_apply_stdio::RunName;

use crate::{AppError, tui::Canceling};

/// The code `lusid` exits with where it leaves a run in flight, or stops
/// following one before it has shown how the run ended. The worker exits
/// with none of it (`lusid-apply/src/main.rs`), and no run ends with it, so
/// a caller reads it as one thing: there is a run, and how it ended is not
/// known here.
pub(crate) const EXIT_LEFT_RUN: i32 = 6;

/// Whether the terminal UI holds the terminal, so that what is printed as
/// `lusid` leaves on a signal is printed on the operator's own screen.
pub(crate) static TERMINAL_TAKEN: AtomicBool = AtomicBool::new(false);

/// A run that this process watches: what it says of the run it leaves.
#[derive(Debug)]
pub(crate) struct Watched {
    /// The machine the run is of, by its id in `lusid.toml`.
    pub machine_id: String,

    /// Whether the run is in the machine's dev VM.
    dev: bool,

    /// The run's name, once the worker's stream has said it, or from the
    /// first for a run that is followed, which was named to `lusid`. Set
    /// only through [`said_its_name`](Self::said_its_name), which wakes a
    /// wait on it.
    run: OnceLock<RunName>,

    /// Set once the worker is started, through
    /// [`started`](Self::started): its process on this machine, and `None`
    /// for a worker on another machine. For a run that is followed it is
    /// the worker that reads the run's record, and not the run's own.
    worker: OnceLock<Option<u32>>,

    /// The file this process staged the run's change set as. The worker
    /// reads it before it says its name.
    pub staged_change_set: OnceLock<PathBuf>,

    /// Whether the worker was seen to end. Set only through
    /// [`seen_to_end`](Self::seen_to_end), which wakes a wait on it.
    worker_ended: AtomicBool,

    /// Woken where the run says its name, or its worker is seen to end.
    moved: Notify,
}

impl Watched {
    /// A run of the machine `machine_id`, by the way in its entry gives.
    pub fn of(machine_id: &str) -> Arc<Self> {
        Self::new(machine_id, false)
    }

    /// A run in the dev VM of the machine `machine_id`.
    pub fn in_the_dev_vm_of(machine_id: &str) -> Arc<Self> {
        Self::new(machine_id, true)
    }

    fn new(machine_id: &str, dev: bool) -> Arc<Self> {
        Arc::new(Self {
            machine_id: machine_id.to_owned(),
            dev,
            run: OnceLock::new(),
            worker: OnceLock::new(),
            staged_change_set: OnceLock::new(),
            worker_ended: AtomicBool::new(false),
            moved: Notify::new(),
        })
    }

    /// The worker was started, as `process` on this machine, or on another
    /// machine.
    pub fn started(&self, process: Option<u32>) {
        let _ = self.worker.set(process);
    }

    /// The run said its name, `run`.
    pub fn said_its_name(&self, run: RunName) {
        let _ = self.run.set(run);
        self.moved.notify_waiters();
    }

    /// The run's name, once it was said.
    pub fn named(&self) -> Option<&RunName> {
        self.run.get()
    }

    /// The worker was seen to end.
    pub fn seen_to_end(&self) {
        self.worker_ended.store(true, Ordering::Relaxed);
        self.moved.notify_waiters();
    }

    /// Wait until the run is past the instant before its worker has a
    /// session of its own: it has said its name, which its worker does
    /// only after it made the session, or its worker was seen to end.
    ///
    /// In that instant a worker on this machine is in `lusid`'s process
    /// group, so a terminal's Ctrl-C or hangup reaches it too, and ends it
    /// before it has begun anything. Which of the two came is known only
    /// once the run has said its name or ended. A run whose worker is not
    /// started yet is not waited on.
    pub async fn past_its_start(&self) {
        self.until(|run| {
            run.worker.get().is_none()
                || run.run.get().is_some()
                || run.worker_ended.load(Ordering::Relaxed)
        })
        .await;
    }

    /// Wait until the worker was seen to end.
    pub async fn its_worker_seen_to_end(&self) {
        self.until(|run| run.worker_ended.load(Ordering::Relaxed))
            .await;
    }

    /// Wait until `reached` holds of this run, asked again at each wake.
    async fn until(&self, reached: impl Fn(&Self) -> bool) {
        loop {
            let moved = self.moved.notified();
            tokio::pin!(moved);
            // Enabled before the check, so a wake between the two is kept.
            moved.as_mut().enable();
            if reached(self) {
                return;
            }
            moved.await;
        }
    }

    /// The worker's process, where it is on this machine and was not seen
    /// to end.
    pub fn worker_here(&self) -> Option<u32> {
        let process = self.worker.get().copied().flatten();
        process.filter(|_| !self.worker_ended.load(Ordering::Relaxed))
    }

    /// Whether the run is in flight, as far as this process has seen: its
    /// worker was started, and was not seen to end. A screen that shows a
    /// run after its end watches a run that is over.
    pub fn in_flight(&self) -> bool {
        self.worker.get().is_some() && !self.worker_ended.load(Ordering::Relaxed)
    }

    /// The staged change set, where the worker no longer reads it: the
    /// worker has ended, or has said its run's name, which it does after
    /// it read the file. `None` while a worker that goes on may still read
    /// it, and for a run with none staged. So `lusid` removes the file as
    /// it stops watching and takes nothing from a run that goes on. A run
    /// left before it said its name leaves the file in lusid's cache.
    pub fn change_set_to_remove(&self) -> Option<&PathBuf> {
        let read = self.worker_ended.load(Ordering::Relaxed) || self.run.get().is_some();
        self.staged_change_set.get().filter(|_| read)
    }

    /// What `lusid` says of this run as it leaves it, for the reason `why`.
    pub fn left(&self, why: impl Into<String>) -> LeftRun {
        LeftRun {
            machine_id: self.machine_id.clone(),
            dev: self.dev,
            run: self.run.get().cloned(),
            process: self.worker.get().copied().flatten(),
            why: why.into(),
            unseen_end: false,
            followed: false,
        }
    }

    /// What `lusid` says of this run where it followed the run through its
    /// record, and stopped before it had shown how the run ended, for the
    /// reason `why`.
    pub fn stopped_following(&self, why: impl Into<String>) -> LeftRun {
        LeftRun {
            followed: true,
            ..self.left(why)
        }
    }

    /// What `lusid` says of this run where the session to its machine
    /// closed before the server said how its worker ended. A lost
    /// connection closes so, whatever became of the run, which may have
    /// ended while nothing of it came through.
    pub fn lost(&self) -> LeftRun {
        LeftRun {
            unseen_end: true,
            ..self.left("the session to its machine closed with no word of how its worker ended")
        }
    }
}

/// A run `lusid` left in flight, or stopped following: which, why, and how
/// to come back to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftRun {
    machine_id: String,

    /// Whether the run is in the machine's dev VM.
    dev: bool,

    /// `None` where `lusid` left before the worker's stream named the run.
    run: Option<RunName>,

    /// The worker's process, where it is on this machine.
    process: Option<u32>,

    why: String,

    /// Whether the worker may have ended unseen: its session closed with
    /// no word of it. Such a `lusid` knows nothing of how the run goes.
    unseen_end: bool,

    /// Whether `lusid` followed the run through its record, and started no
    /// worker of the run. Such a `lusid` knows nothing of whether the run
    /// is in flight: only that it has not read the run's end.
    followed: bool,
}

impl fmt::Display for LeftRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            machine_id,
            dev,
            run,
            process,
            why,
            unseen_end,
            followed,
        } = self;
        // The machine as `lusid runs` is handed it.
        let machine = if *dev {
            format!("{machine_id} --dev")
        } else {
            machine_id.clone()
        };
        if let (true, Some(run)) = (followed, run) {
            return write!(
                f,
                "stopped following the run {run} of {machine} ({why}): how the run ended was not \
                 read here. `lusid runs {machine} {run}` follows it."
            );
        }
        if *unseen_end {
            return match run {
                Some(run) => write!(
                    f,
                    "left the run {run} of {machine} ({why}): how the run goes is not known \
                     here. `lusid runs {machine} {run}` says."
                ),
                None => write!(
                    f,
                    "left a run of {machine} before it said its name ({why}): how the run goes \
                     is not known here. `lusid runs {machine}` lists it."
                ),
            };
        }
        match run {
            Some(run) => write!(f, "left the run {run} of {machine} in flight ({why})")?,
            None => write!(
                f,
                "left a run of {machine} in flight before it said its name ({why})"
            )?,
        }
        match process {
            Some(process) => write!(f, ": it goes on with nobody watching, as process {process}")?,
            None => write!(f, ": it goes on with nobody watching")?,
        }
        match run {
            Some(run) => write!(
                f,
                ". `lusid runs {machine} {run}` follows it, and with `--cancel` stops it."
            ),
            None => write!(f, ". `lusid runs {machine}` lists it."),
        }
    }
}

impl std::error::Error for LeftRun {}

/// The runs this process watches now, each under the number it was given.
static WATCHING: Mutex<Vec<(u64, Arc<Watched>)>> = Mutex::new(Vec::new());

/// A run that is watched until this is dropped.
#[derive(Debug)]
pub(crate) struct Watching {
    number: u64,
}

impl Drop for Watching {
    fn drop(&mut self) {
        if let Ok(mut watching) = WATCHING.lock() {
            watching.retain(|(number, _)| *number != self.number);
        }
    }
}

/// Watch `run` until what this returns is dropped: a signal that ends
/// `lusid` meanwhile has it say that it leaves the run.
///
/// The first call has this process take the signals a terminal and a
/// service manager end a program with, for the rest of its life. From then
/// on one that comes while no watched run is in flight ends `lusid` with
/// 128 plus the signal's number, where the signal itself ended it before.
/// A command that starts no worker's run never gets here, and keeps the
/// system's own way with them.
pub(crate) fn watch(run: Arc<Watched>) -> Watching {
    static TAKEN: Once = Once::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);

    // The listeners are made here, at the call, so that a signal which
    // comes before the task is first polled is kept for it.
    TAKEN.call_once(|| {
        if let Some((interrupt, hangup, terminate)) = listeners() {
            tokio::spawn(leave_on_a_signal(interrupt, hangup, terminate));
        }
    });
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut watching) = WATCHING.lock() {
        watching.push((number, run));
    }
    Watching { number }
}

/// A listener for each signal that ends `lusid`, the three a terminal and
/// a service manager end a program with: `SIGINT`, `SIGHUP` and `SIGTERM`,
/// in that order. `None`, with a warning, where one cannot be listened
/// for.
fn listeners() -> Option<(Signal, Signal, Signal)> {
    let listen = |kind: SignalKind| {
        signal(kind).inspect_err(|error| {
            tracing::warn!(%error, "a signal cannot be listened for: one that ends lusid will not say which run it leaves");
        })
    };
    match (
        listen(SignalKind::interrupt()),
        listen(SignalKind::hangup()),
        listen(SignalKind::terminate()),
    ) {
        (Ok(interrupt), Ok(hangup), Ok(terminate)) => Some((interrupt, hangup, terminate)),
        _ => None,
    }
}

/// How this process tells a run it watches to stop, where a person's
/// Ctrl-C stops a run: [`cancel_run`](crate::cancel_run), with the run's
/// machine bound.
type Stop = Box<dyn Fn(RunName) -> Canceling + Send + Sync>;

/// Set by a command a person gives that starts a run, `apply` and
/// `preview`, and by no other: `lusid mcp` has no person at its terminal,
/// and a signal that ends it leaves its runs.
static PERSON_S_STOP: OnceLock<Stop> = OnceLock::new();

/// From here on a person's Ctrl-C tells each run this process watches to
/// stop, by `stop`. The first call is kept.
pub(crate) fn a_person_stops_a_run_by(stop: impl Fn(RunName) -> Canceling + Send + Sync + 'static) {
    let _ = PERSON_S_STOP.set(Box::new(stop));
}

/// Whether a person's Ctrl-C stops a run this process watches.
pub(crate) fn a_person_s_ctrl_c_stops() -> bool {
    PERSON_S_STOP.get().is_some()
}

/// The runs this process watches now.
fn watched_now() -> Vec<Arc<Watched>> {
    match WATCHING.lock() {
        Ok(watching) => watching.iter().map(|(_, run)| run.clone()).collect(),
        Err(_) => Vec::new(),
    }
}

/// Tell each run this process watches that is in flight to stop, as a
/// person's Ctrl-C does: the one cancel every front end sends. It returns
/// once each cancel is written, and does not wait on a run's end. A run
/// that has not said its name is waited on first
/// ([`Watched::past_its_start`]), since a cancel names its run. One that
/// ended meanwhile needs no stop, and a process no person's command set up
/// stops nothing.
pub(crate) async fn stop_watched() -> Result<(), AppError> {
    let Some(stop) = PERSON_S_STOP.get() else {
        return Ok(());
    };
    for run in watched_now() {
        run.past_its_start().await;
        let (true, Some(name)) = (run.in_flight(), run.named()) else {
            continue;
        };
        match stop(name.clone()).await {
            Ok(()) | Err(AppError::RunOver { .. }) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Wait for a signal that ends `lusid`, and end it: say which runs it
/// leaves in flight and exit with [`EXIT_LEFT_RUN`], or with none in
/// flight exit as the signal's own ending would read.
///
/// A run that has not said its name is waited on first, until it has said
/// it or its worker has ended ([`Watched::past_its_start`]): on this
/// machine a terminal's signal in the instant before the worker has its
/// session ends the worker too, and that run, which began nothing, is not
/// one `lusid` leaves. The wait is on the worker's first two lines, which `lusid`
/// reads as they come, and a second signal ends it: a run still unnamed
/// then is said to be left before it said its name.
///
/// One signal does not end `lusid`: the first `SIGINT`, where a person's
/// Ctrl-C stops a run ([`a_person_stops_a_run_by`]) and a watched run is
/// in flight. `lusid` tells each such run to stop and goes on watching,
/// so the command ends as the run does. The next signal of any kind then
/// leaves the run, whether or not the cancel is written yet: a cancel waits
/// on what the run has out, which may be long. One that comes before the
/// cancel is written may leave the run untold: on this machine a
/// terminal's signal reaches the cancel's worker too.
///
/// Note(cc): a `SIGINT` sent to `lusid` by hand while its screen is up
/// starts the cancel's worker under the screen, and what that worker logs
/// lands over it. A terminal's own Ctrl-C raises no signal there: the
/// screen reads the key and sends the cancel itself. Trigger: the first
/// report of a screen written over so.
async fn leave_on_a_signal(mut interrupt: Signal, mut hangup: Signal, mut terminate: Signal) {
    let int = ("SIGINT", SignalKind::interrupt().as_raw_value());
    let hup = ("SIGHUP", SignalKind::hangup().as_raw_value());
    let term = ("SIGTERM", SignalKind::terminate().as_raw_value());
    // unbiased: the first signal is the one acted on, whichever it is.
    let mut by = tokio::select! {
        _ = interrupt.recv() => int,
        _ = hangup.recv() => hup,
        _ = terminate.recv() => term,
    };

    let watched = watched_now();
    let all_past_their_start = async {
        for run in &watched {
            run.past_its_start().await;
        }
    };
    // unbiased: a second signal of any kind ends the wait.
    let waited = tokio::select! {
        () = all_past_their_start => true,
        _ = interrupt.recv() => false,
        _ = hangup.recv() => false,
        _ = terminate.recv() => false,
    };
    let stops = waited
        && by == int
        && a_person_s_ctrl_c_stops()
        && watched.iter().any(|run| run.in_flight());
    if stops {
        let stopping = async {
            let told = stop_watched().await;
            let screen_is_up = TERMINAL_TAKEN.load(Ordering::Relaxed);
            match told {
                // A screen that is up says so itself, from the run's stream.
                Ok(()) if screen_is_up => {}
                Ok(()) => {
                    let _ = writeln!(std::io::stderr(), "{TOLD_TO_STOP}");
                }
                // No event says that a cancel was not sent, so the log
                // does, which holds the line until the terminal is given
                // back.
                Err(error) if screen_is_up => {
                    tracing::warn!(%error, "a SIGINT's cancel was not sent: the run goes on");
                }
                Err(error) => {
                    let _ = writeln!(std::io::stderr(), "{STOP_NOT_SENT}: {error}");
                }
            }
            std::future::pending::<()>().await
        };
        // unbiased: the next signal leaves the run, wherever the cancel
        // stands. The process ends here by no other road: once the run has
        // ended, the command's own return ends it.
        by = tokio::select! {
            () = stopping => unreachable!("it waits for good once the cancel has come back"),
            _ = interrupt.recv() => int,
            _ = hangup.recv() => hup,
            _ = terminate.recv() => term,
        };
    }
    let (name, number) = by;
    if TERMINAL_TAKEN.load(Ordering::Relaxed) {
        // The terminal may be gone, as after a hangup.
        let _ = ratatui::try_restore();
    }
    // What the log held while a screen was up, now that none is.
    crate::log::give_back();
    give_back_what_was_read();
    let mut left_a_run = false;
    for run in watched {
        if !run.in_flight() {
            continue;
        }
        left_a_run = true;
        // Written straight to stderr, and a stderr that is gone is no
        // failure: a hangup comes from a terminal that has closed, and the
        // log reports a line it cannot write in a way that panics there.
        let left = run.left(format!("lusid was ended by {name}"));
        let _ = writeln!(std::io::stderr(), "{left}");
    }
    std::process::exit(if left_a_run {
        EXIT_LEFT_RUN
    } else {
        128 + number
    });
}

/// What `lusid` says on stderr once a person's Ctrl-C has told its run to
/// stop, where no screen is up to say it.
const TOLD_TO_STOP: &str = "Ctrl-C told the run to stop: it starts nothing more once what it has out has ended, and lusid stays to its end. Ctrl-C again leaves the run.";

/// What `lusid` says of a Ctrl-C whose cancel could not be sent, before
/// why.
const STOP_NOT_SENT: &str = "Ctrl-C did not stop the run, which goes on, and Ctrl-C again leaves it. The cancel was not sent";

/// Remove the change set this process staged for each run it watches,
/// where that run's worker no longer reads it
/// ([`Watched::change_set_to_remove`]). For a process that ends while it
/// still watches a run: one a signal ends, and a `lusid mcp` whose client
/// has gone while an apply it started goes on. Nothing else would remove
/// the file, since the way that staged it gives it back at the run's end.
pub(crate) fn give_back_what_was_read() {
    for run in watched_now() {
        if let Some(staged) = run.change_set_to_remove() {
            let _ = std::fs::remove_file(staged);
        }
    }
}

/// What `lusid` says of each run it watches that is in flight still, as
/// it goes for the reason `why`: for a process that ends by itself while a
/// run it started goes on, as `lusid mcp` does once its client has gone.
pub(crate) fn left_in_flight(why: &str) -> Vec<LeftRun> {
    let Ok(watching) = WATCHING.lock() else {
        return Vec::new();
    };
    let in_flight = watching.iter().filter(|(_, run)| run.in_flight());
    in_flight.map(|(_, run)| run.left(why)).collect()
}

/// Take the signals that end `lusid`, and return a wait for the first of
/// them, which resolves with its name.
///
/// The listeners are made here, at the call, so that a signal which comes
/// before the wait is first polled is kept for it. From the call on, this
/// process takes those signals for the rest of its life, and none of them
/// ends it as the system would. So it is called only where `lusid` has
/// something to say as it goes, and its caller ends the process once the
/// wait resolves.
pub(crate) fn a_signal_that_ends_lusid() -> impl Future<Output = &'static str> {
    let listeners = listeners();
    async move {
        let Some((mut interrupt, mut hangup, mut terminate)) = listeners else {
            return std::future::pending().await;
        };
        // unbiased: the first signal is the one that ends the process.
        tokio::select! {
            _ = interrupt.recv() => "SIGINT",
            _ = hangup.recv() => "SIGHUP",
            _ = terminate.recv() => "SIGTERM",
        }
    }
}

/// A worker's stdout, read through to whoever renders it, with the run's
/// name read off its second line on the way: the line of
/// `AppUpdate::RunStarted`. Every byte is passed on as it came.
pub(crate) struct NameTap<R> {
    inner: R,
    watched: Arc<Watched>,

    /// The stream's bytes as far as its second newline, and `None` once
    /// that line was read, or the stream holds no such line.
    head: Option<Vec<u8>>,
}

impl<R> NameTap<R> {
    pub fn new(inner: R, watched: Arc<Watched>) -> Self {
        Self {
            inner,
            watched,
            head: Some(Vec::new()),
        }
    }
}

/// The second line of a stream, read for the run's name alone.
#[derive(Deserialize)]
struct SecondLine {
    event: Said,
}

#[derive(Deserialize)]
enum Said {
    RunStarted { run: RunName },
}

impl<R: AsyncRead + Unpin> AsyncRead for NameTap<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        let this = &mut *self;
        if let (Poll::Ready(Ok(())), Some(head)) = (&polled, &mut this.head) {
            let read = &buf.filled()[before..];
            head.extend_from_slice(read);
            let mut lines = head.split_inclusive(|byte| *byte == b'\n');
            let second = lines.nth(1).filter(|line| line.ends_with(b"\n"));
            if let Some(second) = second {
                // A stream whose second line is another event names no
                // run: its record could not be begun.
                if let Ok(SecondLine {
                    event: Said::RunStarted { run },
                }) = serde_json::from_slice(second)
                {
                    this.watched.said_its_name(run);
                }
                this.head = None;
            } else if read.is_empty() {
                // The stream ended before its second line.
                this.head = None;
            }
        }
        polled
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;

    const RUN: &str = "20261206-023643-123-apply";

    fn stream() -> String {
        format!(
            "{{\"seq\":0,\"at\":\"2026-12-06T02:36:43.123Z\",\"event\":{{\"StreamVersion\":{{\"version\":19}}}}}}\n\
             {{\"seq\":1,\"at\":\"2026-12-06T02:36:43.124Z\",\"event\":{{\"RunStarted\":{{\"run\":\"{RUN}\",\"kind\":\"Apply\",\"plan\":\"plans/web.lusid\",\"selection\":[],\"change_set\":null}}}}}}\n\
             {{\"seq\":2,\"at\":\"2026-12-06T02:36:44.001Z\",\"event\":{{\"RunEnded\":{{\"Succeeded\":{{\"had_changes\":true}}}}}}}}\n"
        )
    }

    /// Read `stream` through a tap a few bytes at a time, and return what
    /// came through and the name the tap read.
    async fn tapped(stream: &str) -> (String, Option<RunName>) {
        let watched = Watched::of("web");
        let mut tap = NameTap::new(stream.as_bytes(), watched.clone());
        let mut through = Vec::new();
        let mut chunk = [0; 7];
        loop {
            let read = tap.read(&mut chunk).await.unwrap();
            if read == 0 {
                break;
            }
            through.extend_from_slice(&chunk[..read]);
        }
        (
            String::from_utf8(through).unwrap(),
            watched.run.get().cloned(),
        )
    }

    #[tokio::test]
    async fn the_run_s_name_is_read_off_the_stream_s_second_line_and_every_byte_is_passed_on() {
        let stream = stream();

        let (through, run) = tapped(&stream).await;

        assert_eq!(through, stream);
        assert_eq!(run, Some(RUN.parse().unwrap()));
    }

    #[tokio::test]
    async fn a_stream_whose_second_line_names_no_run_gives_no_name() {
        // The stream of a run whose record could not be begun, a stream
        // cut in its second line, and one of one line.
        let no_record = "{\"seq\":0,\"at\":\"2026-12-06T02:36:43.123Z\",\"event\":{\"StreamVersion\":{\"version\":19}}}\n{\"seq\":1,\"at\":\"2026-12-06T02:36:43.124Z\",\"event\":{\"RunEnded\":{\"Aborted\":{\"resource_epoch\":0,\"at\":\"Ask\",\"by\":\"No\"}}}}\n";
        let whole = stream();
        let cut = &whole[..whole.len() / 2];
        let one_line = whole.lines().next().unwrap();

        for stream in [no_record, cut, one_line, ""] {
            let (through, run) = tapped(stream).await;

            assert_eq!(through, stream);
            assert_eq!(run, None, "{stream}");
        }
    }

    #[test]
    fn a_staged_change_set_goes_only_once_the_worker_has_read_it_or_has_ended() {
        let staged = PathBuf::from("/cache/1.change-set.json");
        let watching = || {
            let watched = Watched::of("web");
            watched.staged_change_set.set(staged.clone()).unwrap();
            watched
        };

        // A worker that goes on and has not said its name may still read
        // the file.
        assert_eq!(watching().change_set_to_remove(), None);

        let named = watching();
        named.run.set(RUN.parse().unwrap()).unwrap();
        assert_eq!(named.change_set_to_remove(), Some(&staged));

        let ended = watching();
        ended.worker_ended.store(true, Ordering::Relaxed);
        assert_eq!(ended.change_set_to_remove(), Some(&staged));

        // A run with none staged has none to remove.
        let none_staged = Watched::of("web");
        none_staged.worker_ended.store(true, Ordering::Relaxed);
        assert_eq!(none_staged.change_set_to_remove(), None);
    }

    #[test]
    fn a_run_is_in_flight_from_its_worker_s_start_until_the_worker_is_seen_to_end() {
        let watched = Watched::of("web");
        assert!(!watched.in_flight(), "no worker is started yet");

        watched.started(Some(4242));
        assert!(watched.in_flight());

        watched.worker_ended.store(true, Ordering::Relaxed);
        assert!(!watched.in_flight(), "the worker was seen to end");
    }

    /// Whether `waiting` has come to its end, polled once more.
    fn done(waiting: &mut Pin<&mut impl Future<Output = ()>>) -> bool {
        let mut context = Context::from_waker(std::task::Waker::noop());
        waiting.as_mut().poll(&mut context).is_ready()
    }

    #[test]
    fn a_signal_waits_on_a_started_run_until_it_says_its_name_or_its_worker_is_seen_to_end() {
        // A run whose worker's process is not known yet is not waited on.
        let unknown = Watched::of("web");
        assert!(done(&mut std::pin::pin!(unknown.past_its_start())));

        let started = || {
            let watched = Watched::of("web");
            watched.started(Some(4242));
            watched
        };

        let named = started();
        let mut waiting = std::pin::pin!(named.past_its_start());
        assert!(!done(&mut waiting), "the run has not said its name");
        named.said_its_name(RUN.parse().unwrap());
        assert!(done(&mut waiting), "the run said its name");

        let ended = started();
        let mut waiting = std::pin::pin!(ended.past_its_start());
        assert!(!done(&mut waiting));
        ended.seen_to_end();
        assert!(done(&mut waiting), "the worker was seen to end");
        assert!(!ended.in_flight());
    }

    #[test]
    fn a_left_run_is_said_by_its_name_its_machine_and_its_worker_s_process() {
        let watched = Watched::of("web");
        let unnamed = watched.left("lusid was ended by SIGINT");
        watched.run.set(RUN.parse().unwrap()).unwrap();
        watched.started(Some(4242));
        let named = watched.left("the terminal UI was left");

        assert_eq!(
            named.to_string(),
            format!(
                "left the run {RUN} of web in flight (the terminal UI was left): it goes on with \
                 nobody watching, as process 4242. `lusid runs web {RUN}` follows it, and with \
                 `--cancel` stops it."
            )
        );
        assert_eq!(
            unnamed.to_string(),
            "left a run of web in flight before it said its name (lusid was ended by SIGINT): it \
             goes on with nobody watching. `lusid runs web` lists it."
        );
    }

    #[test]
    fn a_run_left_on_another_machine_or_in_a_dev_vm_names_no_process_and_how_to_follow_it_there() {
        let remote = Watched::of("web");
        remote.started(None);
        remote.run.set(RUN.parse().unwrap()).unwrap();
        assert!(remote.in_flight(), "its worker was started");
        assert_eq!(
            remote.left("the terminal UI was left").to_string(),
            format!(
                "left the run {RUN} of web in flight (the terminal UI was left): it goes on with \
                 nobody watching. `lusid runs web {RUN}` follows it, and with `--cancel` stops it."
            )
        );

        let dev = Watched::in_the_dev_vm_of("web");
        dev.started(None);
        let unnamed = dev.left("lusid was ended by SIGHUP");
        dev.run.set(RUN.parse().unwrap()).unwrap();
        assert_eq!(
            dev.left("the terminal UI was left").to_string(),
            format!(
                "left the run {RUN} of web --dev in flight (the terminal UI was left): it goes \
                 on with nobody watching. `lusid runs web --dev {RUN}` follows it, and with \
                 `--cancel` stops it."
            )
        );
        assert_eq!(
            unnamed.to_string(),
            "left a run of web --dev in flight before it said its name (lusid was ended by \
             SIGHUP): it goes on with nobody watching. `lusid runs web --dev` lists it."
        );

        // A run that was followed, and not started: the line says that its
        // end was not read, and nothing of whether it is in flight.
        assert_eq!(
            remote
                .stopped_following("lusid was ended by SIGINT")
                .to_string(),
            format!(
                "stopped following the run {RUN} of web (lusid was ended by SIGINT): how the run \
                 ended was not read here. `lusid runs web {RUN}` follows it."
            )
        );
        assert_eq!(
            dev.stopped_following("lusid was ended by SIGTERM")
                .to_string(),
            format!(
                "stopped following the run {RUN} of web --dev (lusid was ended by SIGTERM): how \
                 the run ended was not read here. `lusid runs web --dev {RUN}` follows it."
            )
        );

        // A session that closed with no word of the worker's end, which
        // says nothing of how the run goes.
        assert_eq!(
            remote.lost().to_string(),
            format!(
                "left the run {RUN} of web (the session to its machine closed with no word of \
                 how its worker ended): how the run goes is not known here. `lusid runs web \
                 {RUN}` says."
            )
        );
    }
}
