//! Ratatui-based TUI for the apply pipeline. Three structural pages:
//!
//! - **Tree** (`1`): plan-item tree on the left with per-atom status badges,
//!   detail pane on the right (or stacked vertically below 100 columns).
//!   This is the default page and the surface most operators spend time on.
//! - **Epochs** (`2`): one section per resource epoch, each showing the
//!   epoch's atoms, change-phase ops, and on-change-phase handlers, with a
//!   detail pane on the right (same layout breakpoint as Tree).
//! - **Stderr** (`e`): apply stderr scrollback.
//!
//! A preview is drawn on the same pages. Once its change set is in, a pane
//! above the page holds the digest and the counts, each atom's row says
//! what the preview found for it, and the row of each plan item whose
//! handlers would fire says so. The header says that a preview ended and
//! what it found.
//!
//! `lusid apply` with no flag that approves it shows two runs, one after
//! the other ([`preview_then_apply`]): the preview, whose screen asks once
//! whether to apply its change set, and on a yes the apply held to it.
//! Where that apply stops short of its change set, a pane above the pages
//! says why, and the screen offers a fresh preview, whose Tree page shows
//! what differs from the change set that was approved.
//!
//! `lusid runs <machine> <run>` on a terminal draws the same pages over a
//! run's record ([`Screen::of_a_record`]): a run that has ended as its
//! live screen ended, and a run in flight as it goes. That screen answers
//! an ask that stands, and tells the run to stop on a key, once it has
//! asked.
//!
//! Where a run asks for the password `sudo` wants, every one of these
//! screens shows a box that takes it ([`SudoBox`]): what is typed there is
//! drawn as a mark for each character, and goes to the run alone.
//!
//! Input: crossterm events are read on a dedicated OS thread (blocking read)
//! and forwarded into a tokio mpsc channel so the main select loop stays
//! responsive. Terminal raw-mode is acquired via `ratatui::init` and
//! restored in the [`TerminalSession`]'s `Drop` so panics don't leave the
//! terminal in a bad state. [`tui`] takes both and hands them to the loop,
//! [`show_on`], which a test runs over a test backend and a channel of keys.
//!
//! [`plain`] is the non-interactive sibling: it folds the same `AppUpdate`s
//! into the same [`AppView`] but emits a human digest to stderr instead of
//! drawing. Selected when stdout is not a TTY or `--no-tui` is set.
//!
//! [`pass_through`] is for a program: it renders nothing, and passes the
//! worker's stream on to stdout as it is. Selected by `--json`.
//!
//! [`collect`] is for a caller inside `lusid`, an MCP tool: it renders
//! nothing, and keeps the worker's events for the caller.
//!
//! All four read the worker's stream through one reader,
//! [`StreamReader`], which refuses a stream of a version it does not know
//! and one that ends with no final event.

#![allow(clippy::collapsible_if)]

mod collect;
mod palette;
mod pass_through;
mod plain;

pub use collect::{PassedOn, collect, keep};
pub use pass_through::{PassedTo, pass_record_through, pass_through};
pub(crate) use plain::{
    attach_command, count_tree_leaves, counts as counts_in_words, kind_of_change, left_by,
    listed_ending, owed_handlers,
};
pub use plain::{plain, plain_of_record};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::io;
use std::io::{IsTerminal, Write};
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lusid_apply_stdio::{
    ASK_LIMIT, AbortedAt, AckAction, Answer, AppUpdate, AppView, AppViewError, AskAnswer, AskToken,
    AtomAnswer, ChangeSet, ChangeSetDiff, Differs, EpochAsk, EpochSummary, FiredHandler, LINE_MAX,
    LeafState, OperationView, OutputStream, PackageManager, Phase, RemovedChange, ResourcesNode,
    RunEnding, RunError, RunErrorKind, RunKind, Side, StreamError, StreamReader, SudoPassword,
    Unapproved, VersionLists,
};
use lusid_cmd::CommandError;
use lusid_plan::{PlanMeta, PlanNodeId, PlanPath, SelectionName};
use lusid_render::{DiffOptions, Palette as RenderPalette, Render, RenderedNode, render_change};
use lusid_resource::{AtomKey, Left};
#[cfg(target_os = "linux")]
use lusid_ssh::SshError;
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
};
use secrecy::zeroize::{Zeroize, Zeroizing};
use serde_json::Error as SerdeJsonError;
use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::mpsc::{UnboundedReceiver, unbounded_channel},
};

use crate::AppError;
use crate::leave::TERMINAL_TAKEN;
use crate::reach::{Approval, Mode};
use crate::tui::palette::{Badge, rollup};
use crate::worker::WorkerFailure;

/// The kind of a failed run's error in a word, as the renderers and an
/// MCP tool's error show it.
pub(crate) fn kind_word(kind: &RunErrorKind) -> &'static str {
    match kind {
        RunErrorKind::Plan { .. } => "plan",
        RunErrorKind::KeyConflict { .. } => "key-conflict",
        RunErrorKind::Dependencies => "dependencies",
        RunErrorKind::Secrets => "secrets",
        RunErrorKind::HostPath { .. } => "host-path",
        RunErrorKind::Probe { .. } => "probe",
        RunErrorKind::Probes { .. } => "probes",
        RunErrorKind::Operation { .. } => "operation",
        RunErrorKind::Removal { .. } => "removal",
        RunErrorKind::ChangeSet => "change-set",
        RunErrorKind::NotAsApproved { .. } => "not-as-approved",
        RunErrorKind::Selection { .. } => "selection",
        RunErrorKind::Environment => "environment",
        RunErrorKind::ApplyInFlight { .. } => "apply-in-flight",
        RunErrorKind::OffTheList { .. } => "off-the-list",
        RunErrorKind::Session { .. } => "session",
    }
}

/// A failed run's `message` with where the error is before it, as the
/// renderers and an MCP tool's error show it: the plan file of a plan
/// error, or of a host-path error whose source a plan file writes, then
/// the line and the column where the error has a span. An error of
/// another kind, or a host-path error placed in no file, has no place,
/// and its message stands alone.
pub(crate) fn placed(kind: &RunErrorKind, message: &str) -> String {
    let (file, span) = match kind {
        RunErrorKind::Plan { file, span }
        | RunErrorKind::HostPath {
            file: Some(file),
            span,
        } => (file, span),
        _ => return message.to_string(),
    };
    match span {
        Some(span) => format!(
            "{file}:{}:{}: {message}",
            span.start.line, span.start.column
        ),
        None => format!("{file}: {message}"),
    }
}

/// True if the current process's stdout is connected to a terminal. The CLI
/// pairs this with `--no-tui` to choose between [`tui`] and [`plain`]: the
/// TUI is selected only when stdout is a TTY *and* the operator has not
/// opted out via `--no-tui`. Under `--json` neither is, whatever stdout is.
pub fn is_tty_stdout() -> bool {
    io::stdout().is_terminal()
}

#[derive(Error, Debug)]
pub enum TuiError {
    #[error(transparent)]
    Io(#[from] io::Error),

    /// The worker's stream was refused: it opens with a version this
    /// `lusid` does not know or with none, a line of it is no event, or it
    /// ended with no final event.
    #[error(transparent)]
    Stream(#[from] StreamError),

    #[error("failed to read stdout from apply")]
    ReadApplyStdout(#[source] tokio::io::Error),

    #[error("failed to read stderr from apply")]
    ReadApplyStderr(#[source] tokio::io::Error),

    /// Under `--json`, a line of the worker's stdout could not be read, or
    /// could not be written to `lusid`'s stdout, as when the program that
    /// reads it has gone. The run ends there, and the worker may still be
    /// running.
    #[error("failed to pass the worker's stdout on to stdout: {0}")]
    PassStdout(#[source] tokio::io::Error),

    /// Under `--json`, or where a caller reads the events itself, a line of
    /// the worker's stderr could not be read, or could not be written to
    /// `lusid`'s stderr. Or a line of the plain log could not be written
    /// there. The run ends there, as for [`TuiError::PassStdout`].
    #[error("failed to pass the worker's stderr on to stderr: {0}")]
    PassStderr(#[source] tokio::io::Error),

    #[error(transparent)]
    AppView(#[from] AppViewError),

    #[error("apply command failed: {0}")]
    Command(#[from] CommandError),

    #[cfg(target_os = "linux")]
    #[error("ssh failed: {0}")]
    Ssh(#[from] SshError),

    #[error(transparent)]
    Worker(#[from] WorkerFailure),

    #[error("failed to join task: {0}")]
    TaskJoin(#[from] tokio::task::JoinError),

    #[error("failed to write ack to apply stdin: {0}")]
    WriteAck(#[source] tokio::io::Error),

    /// The operator left the terminal UI before the run had ended: no
    /// final event was read, and the worker was not seen to end. What
    /// becomes of the run is its way in's to say: a run on this machine
    /// goes on, one in a dev VM or over SSH ends with its session, and
    /// one inside a root ends with `lusid`.
    #[error("the terminal UI was left before the run had ended")]
    Left,

    #[error("failed to serialize ack: {0}")]
    SerializeAck(#[source] SerdeJsonError),
}

/// What the terminal UI holds across the runs one command shows: the state
/// [`tui`] draws, and the reader of the terminal's keys.
///
/// `lusid apply` with no flag that approves it shows its runs on one
/// screen, a preview and then an apply, and both again after an apply that
/// stopped ([`preview_then_apply`]). Every other command shows one run.
pub struct Screen {
    app: TuiApp,

    /// The keys, read on a thread that starts with the first run shown and
    /// reads the terminal for as long as the process lives. A second run
    /// reads its keys from the same thread: a thread of its own would lose
    /// keys to the first.
    ///
    /// Note(cc): the thread reads the terminal between two runs too, when
    /// no screen is up, and [`tui`] drops what it read there. Nothing asks
    /// on the terminal: a run that wants the password `sudo` asks for
    /// asks through this screen, which shows a box for it ([`SudoBox`]),
    /// `lusid`'s own `sudo`, before a worker is there, is `sudo -n`, or
    /// in a dev VM `sudo -S`, which reads its SSH channel, and a key with
    /// a passphrase is refused. A step that did ask on the
    /// terminal would lose its answer to this thread. Trigger: the first
    /// step of `lusid` that reads the terminal itself.
    keys: Option<UnboundedReceiver<Event>>,

    /// How the screen tells its run to stop. The screen of a run `lusid`
    /// came back to sends it on a key, once it has asked. The screen of
    /// a run a person's command started sends it on the first Ctrl-C
    /// ([`Screen::whose_ctrl_c_stops_its_run`]), and any other screen of a
    /// run `lusid` started holds `None`.
    cancel: Option<Canceler>,

    /// What the time an ask of its run has left is read off, while the
    /// screen shows the ask. A test puts one it drives in its place.
    clock: AskClock,
}

/// Tells one run to stop, each time it is called:
/// [`cancel_run`](crate::cancel_run), with the run and its machine bound.
pub(crate) type Canceler = Box<dyn FnMut() -> Canceling + Send>;

/// A cancel on its way to its run, which resolves once it is written or
/// refused.
pub(crate) type Canceling = Pin<Box<dyn Future<Output = Result<(), AppError>> + Send>>;

// The state it draws holds a terminal emulator for each operation, which
// has no `Debug`.
impl std::fmt::Debug for Screen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Screen").finish_non_exhaustive()
    }
}

impl Screen {
    /// The screen of one run, which asks what its worker asks and no more.
    pub(crate) fn new() -> Self {
        Self {
            app: TuiApp::new(String::new()),
            keys: None,
            cancel: None,
            clock: AskClock::Live,
        }
    }

    /// The screen of a run `lusid` came back to, which it reads from the
    /// run's record: a run that has ended whole, and a run in flight to
    /// its end. `cancel` tells the run to stop, which the screen does on a
    /// key, once it has asked.
    pub(crate) fn of_a_record(cancel: Canceler) -> Self {
        let mut screen = Self::new();
        screen.app.came_back = true;
        screen.cancel = Some(cancel);
        screen
    }

    /// Have the first Ctrl-C on this screen tell its run to stop, by
    /// `cancel`, where the screen holds no way to yet: Ctrl-C is a
    /// person's stop, and no going away. The screen stays up to the run's
    /// end, and a second Ctrl-C leaves the run, as `q` does. A screen of a
    /// run `lusid` came back to keeps its own cancel and its key, and its
    /// Ctrl-C leaves.
    pub(crate) fn whose_ctrl_c_stops_its_run(&mut self, cancel: Canceler) {
        self.cancel.get_or_insert(cancel);
    }

    /// Say that the run this screen shows next is `lusid`'s own, as a run
    /// inside a root is: it ends when `lusid` does, where every other
    /// run goes on. The screen then says that leaving ends the run.
    pub(crate) fn of_a_run_that_ends_with_lusid(&mut self) {
        self.app.ends_with_lusid = true;
    }

    /// How the run ended, once the screen has read its final event.
    pub(crate) fn ending(&self) -> Option<&RunEnding> {
        self.app.app_view.ending.as_ref()
    }
}

/// What a refusal calls the change set of [`preview_then_apply`]: no file
/// holds it, so the worker is told what the operator knows it as. The
/// worker's message reads `the change set at <this> cannot be applied`.
pub(crate) const SHOWN_CHANGE_SET: &str = "the preview shown before this apply";

/// `lusid apply` on a terminal, with no flag that approves it: a preview,
/// shown whole, then one answer, and on a yes the apply, held to the change
/// set the screen showed. Where that apply stops short of its change set,
/// the two are run again, for as long as the operator says so.
///
/// `run` runs one worker in the mode it is handed and shows the run on the
/// screen it is handed, until the operator leaves that screen. It is
/// called for a preview first, and for an apply only on a yes to that
/// preview: an apply whose approval is the change set of the preview's
/// screen. This screen answers, so a change the preview could not know is
/// asked about there.
///
/// - A preview that finds nothing to change asks nothing, and ends the
///   command with no apply of it and no error.
/// - A preview whose change set holds a removal lists each in the change
///   set's pane, which holds what the yes approves, and the apply held
///   to it makes them before anything else. A removal alone is something
///   to change.
/// - A no, or a screen the operator leaves before a yes, ends it as
///   [`AppError::NotApproved`]. But where `run` says the screen was left
///   with its run in flight, as the local way does of a preview that still
///   runs, the command ends as `run` ended ([`AppError::LeftRun`]).
/// - A preview that failed ends it with that failure.
/// - An apply that stopped short of its change set says why
///   ([`Stop`]) and offers a fresh preview. On a yes the flow starts over,
///   and the screen of that preview shows what differs from the change
///   set the apply was held to. A yes there approves the new change set,
///   whole. On a no the command ends as that apply ended.
/// - Any other apply ends the command as it ended.
///
/// Each of the two is a run of its own, and asks for itself where `sudo`
/// wants a password. The operator types it once: the preview's screen
/// keeps what was typed in its box, and the apply's screen answers the
/// apply's ask with it and drops it ([`TuiApp::kept_password`]). A preview
/// that asked nothing keeps nothing, so the box comes up at the apply's
/// ask, and each fresh preview after a stop asks again.
pub(crate) async fn preview_then_apply<Run>(
    selection: Vec<SelectionName>,
    mut run: Run,
) -> Result<(), AppError>
where
    Run: AsyncFnMut(Mode, &mut Screen) -> Result<(), AppError>,
{
    let mut keys = None;
    // The change set of the apply that stopped, once one has.
    let mut approved: Option<ChangeSet> = None;
    loop {
        let mut screen = Screen {
            keys,
            ..Screen::new()
        };
        screen.app.asks_to_apply = true;
        screen.app.approved = approved;
        // The screen is a front end that answers.
        let preview = Mode::Preview {
            selection: selection.clone(),
            answers: true,
        };
        run(preview, &mut screen).await?;

        let Screen {
            mut app,
            keys: read,
            ..
        } = screen;
        // Dropped, and so zeroed, where no apply follows.
        let typed = app.kept_password.take();
        let change_set = match app.previewed() {
            Previewed::Approved(change_set) => change_set,
            Previewed::NothingToChange => return Ok(()),
            Previewed::NotApproved => return Err(AppError::NotApproved),
        };
        let approval = Approval::ChangeSet {
            change_set: change_set.clone(),
            answers: true,
            name: SHOWN_CHANGE_SET.to_owned(),
        };
        let mut screen = Screen {
            keys: read,
            ..Screen::new()
        };
        screen.app.offers_preview = true;
        screen.app.kept_password = typed;
        let ended = run(Mode::Apply { approval }, &mut screen).await;
        match ended {
            // The worker's own exit over the stop its final event told of.
            // Any other failure is not the run's, and ends the command.
            Err(AppError::Tui(TuiError::Worker(_))) if screen.app.previews_again() => {}
            ended => return ended,
        }
        keys = screen.keys;
        approved = Some(change_set);
    }
}

/// Drive the TUI. Reads `stdout` line-by-line as the worker's stream and
/// `stderr` line-by-line as raw text, while racing a `wait` future that
/// resolves when the apply process exits. Returns when the user quits, with
/// the apply's exit error if any, and else with the refusal of a stream
/// that was seen to end with no final event. A stream that is refused
/// while it is read ends the TUI at once.
///
/// A user who quits while the run is in flight leaves it
/// ([`TuiApp::leaves_a_run_in_flight`]), and gets [`TuiError::Left`].
///
/// Note(cc): a user who quits after the worker ended, before the stream's
/// end was read, gets `Ok` from a worker that exited 0, whatever the unread
/// lines hold. Asking the reader at the return instead would fail a whole
/// stream that was only not read yet. Trigger to revisit: the TUI reading
/// its stream to the end before it returns.
///
/// `screen` is what the run is drawn on. The terminal is taken for the
/// length of this call and given back at its end, so what `lusid` does
/// between two runs of one screen is done on the operator's own terminal:
/// its log lines show, and Ctrl-C raises its signal.
///
/// The screen of the preview `lusid apply` shows first is left on the
/// operator's answer too ([`TuiApp::asked`]), and so is the screen of its
/// apply that stopped ([`TuiApp::offered`]).
///
/// Where a person's command started the run ([`crate::leave`]), the first
/// Ctrl-C on its screen tells the run to stop, with no ask, and the screen
/// stays up to the run's end. A second one leaves the run, as `q` does.
///
/// The screen of a run `lusid` came back to ([`Screen::of_a_record`])
/// reads a worker that follows the run through its record, so `wait` is
/// that worker's end and `stdin` takes an answer for the run's road. It
/// sends a cancel the operator said yes to, and goes on drawing while the
/// cancel is on its way. One still on its way as the screen is left is
/// waited on, with the terminal given back: a yes is kept.
///
/// `subcommand` is the human label shown in the header strip (e.g.
/// `"apply web"`, `"preview web --dev"`), so the operator can confirm at a
/// glance which command they're watching.
///
/// `stdin` is the apply child's stdin handle, held for the lifetime of the
/// apply so per-epoch confirm acks can be written back.
///
/// Generic over the IO and wait types so the same function works for a
/// subprocess (`lusid-cmd`) and an SSH command handle (`lusid-ssh`).
pub async fn tui<Stdin, Stdout, Stderr, Wait, WaitError>(
    screen: &mut Screen,
    subcommand: &str,
    stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
) -> Result<(), TuiError>
where
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Wait: Future<Output = Result<(), WaitError>>,
    WaitError: Into<TuiError>,
{
    screen.app.subcommand = subcommand.to_string();
    if crate::leave::a_person_s_ctrl_c_stops() {
        screen.whose_ctrl_c_stops_its_run(Box::new(crate::leave::stop_watched));
    }
    let open = TerminalSession::init;
    show_on(open, read_events, screen, stdin, stdout, stderr, wait).await
}

/// The loop of [`tui`], with nothing of the operator's terminal in it: the
/// run is drawn on the terminal `open` takes, and its keys are those
/// `screen` reads already, or else those `keys` starts reading.
///
/// The terminal is held while the screen is up and dropped as the screen is
/// left, which is where [`tui`] gives the operator's terminal back. A test
/// hands it a closure that makes a terminal over `TestBackend`, and a
/// channel of keys.
///
/// From before the terminal is taken until it is given back, `lusid`'s own
/// log holds its lines, which would land over the screen on the terminal it
/// draws on, and then writes them ([`crate::log`]).
async fn show_on<Open, Terminal, Backend, Keys, Stdin, Stdout, Stderr, Wait, WaitError>(
    open: Open,
    keys: Keys,
    screen: &mut Screen,
    mut stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
) -> Result<(), TuiError>
where
    Open: FnOnce() -> Terminal,
    Terminal: DerefMut<Target = ratatui::Terminal<Backend>>,
    Backend: ratatui::backend::Backend,
    TuiError: From<Backend::Error>,
    Keys: FnOnce() -> UnboundedReceiver<Event>,
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Wait: Future<Output = Result<(), WaitError>>,
    WaitError: Into<TuiError>,
{
    // Held before the terminal is taken, and bound before it, so dropped
    // after it on every way out: the held lines are written once the
    // terminal is given back.
    let log_held = crate::log::hold();
    let mut terminal = open();
    let Screen {
        app,
        keys: read,
        cancel,
        clock,
    } = screen;
    // The cancel a yes or a Ctrl-C sent, until it is written or refused.
    let mut canceling: Option<Canceling> = None;
    app.can_stop = cancel.is_some();

    let mut stdout_lines = BufReader::new(stdout).lines();
    let mut stderr_lines = BufReader::new(stderr).lines();
    let mut stdout_done = false;
    let mut stderr_done = false;

    let events = read.get_or_insert_with(keys);
    // A key pressed while no screen was up answers nothing on this one.
    while events.try_recv().is_ok() {}

    let mut outcome: Option<Result<(), TuiError>> = None;
    // What the reader said of the stream's end, once it was seen.
    let mut stream_end: Result<(), StreamError> = Ok(());
    let mut should_quit = false;

    tokio::pin!(wait);

    loop {
        // The screen writes its run nothing while it shows an ask: the
        // ask gives up by the run's own clock, and the screen only says
        // how long that is.
        app.now = Some(clock.now());
        terminal.draw(|frame| draw_ui(frame, app, outcome.as_ref()))?;

        // unbiased: each arm folds what it read into the screen, or only
        // turns the loop so the time an ask has left is drawn again, and
        // the screen is drawn before the next read, so no order among
        // them shows.
        tokio::select! {
            // Turns the loop, which draws the time the ask has left.
            () = clock.tick(), if app.ask_left().is_some() => {}

            result = &mut wait, if outcome.is_none() => {
                let result = result.map_err(Into::into);
                app.child_exited = true;
                app.child_failed = result.is_err();
                app.end_not_reported = end_not_reported(&result);
                outcome = Some(result);
            }

            told = async { canceling.as_mut().expect("polled only while set").await },
                if canceling.is_some() =>
            {
                canceling = None;
                // What the cancel's worker wrote on stderr is on the
                // terminal, so what the terminal holds is forgotten, and
                // the next draw is of the whole screen.
                //
                // Note(cc): those words are lost with it, and the screen
                // shows the error `cancel_run` returned, which names a run
                // that is over or has no record and for any other refusal
                // holds the worker's exit code alone. Trigger to keep the
                // words: a cancel refused for a cause its error does not
                // name.
                terminal.clear()?;
                app.cancel_came_to(told);
            }

            line = stdout_lines.next_line(), if !stdout_done => {
                match line {
                    Ok(Some(line)) => app.read_line(&line)?,
                    Ok(None) => {
                        stdout_done = true;
                        stream_end = app.end_stream();
                    }
                    Err(err) => return Err(err.into()),
                }
            }

            line = stderr_lines.next_line(), if !stderr_done => {
                match line {
                    Ok(Some(line)) => {
                        if !line.trim().is_empty() {
                            app.push_stderr(line)
                        }
                    }
                    Ok(None) => stderr_done = true,
                    Err(err) => return Err(err.into()),
                }
            }

            Some(event) = events.recv() => {
                should_quit = app.handle_event(event)?;
            }
        }

        if let Some(answer) = app.pending_answer.take() {
            write_answer(&mut stdin, answer).await?;
        }
        if let Some(line) = app.pending_password.take() {
            write_line(&mut stdin, line.as_bytes()).await?;
        }
        if app.take_cancel()
            && let Some(cancel) = cancel.as_mut()
        {
            canceling = Some(cancel());
        }

        if should_quit || app.read_was_refused() {
            break;
        }
    }

    drop(terminal);
    drop(log_held);
    if let Some(canceling) = canceling
        && let Err(error) = canceling.await
    {
        writeln!(io::stderr(), "{CANCEL_NOT_SENT}: {error}").map_err(TuiError::PassStderr)?;
    }
    left_as(app, outcome, stream_end)
}

/// What a screen that was left comes to. `outcome` is how the worker
/// ended, where it was seen to, and `stream_end` what the reader said of
/// the stream's end. For a run `lusid` came back to, the worker is the one
/// that read the run's record.
///
/// The worker's own failure comes first: it holds the exit code, and a
/// worker that failed is why its stream has no final event. A screen left
/// before the worker was seen to end is left with its run in flight
/// ([`TuiError::Left`]), unless the stream has already said how the run
/// ended.
fn left_as(
    app: &TuiApp,
    outcome: Option<Result<(), TuiError>>,
    stream_end: Result<(), StreamError>,
) -> Result<(), TuiError> {
    match outcome {
        None if app.leaves_a_run_in_flight() => Err(TuiError::Left),
        None => Ok(()),
        // A record with no final event is a run that did not end, which
        // `lusid` says of the run: the read of it did not fail.
        Some(result) if app.came_back => result,
        Some(result) => result.and(stream_end.map_err(Into::into)),
    }
}

/// Write `answer` as one JSON line on `stdin`, the stdin of a worker that
/// was started with `--answers`, and flush: how a front end that answers
/// sends its answer, to the run it started or to one it follows. Called at
/// most once per `EpochReady`, after the operator presses a key that
/// answers it.
async fn write_answer<W>(stdin: &mut W, answer: AskAnswer) -> Result<(), TuiError>
where
    W: AsyncWrite + Unpin,
{
    let mut bytes = serde_json::to_vec(&answer).map_err(TuiError::SerializeAck)?;
    bytes.push(b'\n');
    write_line(stdin, &bytes).await
}

/// Write `line`, which ends in its newline, on `stdin`, and flush. The
/// line may be a password's ([`SudoPassword::line`]): a failure holds the
/// system's error alone, and nothing here logs the line.
async fn write_line<W>(stdin: &mut W, line: &[u8]) -> Result<(), TuiError>
where
    W: AsyncWrite + Unpin,
{
    stdin.write_all(line).await.map_err(TuiError::WriteAck)?;
    stdin.flush().await.map_err(TuiError::WriteAck)?;
    Ok(())
}

/// The clock a screen reads the time an ask has left off: the time of
/// day, which an ask's line in the stream holds too, and a wait until it
/// reads another. It has two arms, chosen as it is made: the machine's
/// own, and one a test drives.
enum AskClock {
    /// The machine's clock, read again each second.
    Live,

    /// A clock that reads what its other end last set it to.
    #[cfg(test)]
    Driven(tokio::sync::watch::Receiver<SystemTime>),
}

impl AskClock {
    /// What the clock reads.
    fn now(&self) -> SystemTime {
        match self {
            Self::Live => SystemTime::now(),
            #[cfg(test)]
            Self::Driven(reads) => *reads.borrow(),
        }
    }

    /// Wait until the clock reads another time than it last read.
    async fn tick(&mut self) {
        match self {
            Self::Live => tokio::time::sleep(Duration::from_secs(1)).await,
            #[cfg(test)]
            Self::Driven(reads) => {
                // A clock whose other end has gone reads the same for good.
                if reads.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
    }
}

/// The line a screen shows beside an ask that has `left` before its run
/// gives it up, with the seconds rounded up: `10m 00s` as it is asked.
fn gives_up_line(left: Duration) -> Line<'static> {
    let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    let words = format!(
        "unanswered, this question gives up in {}m {:02}s",
        secs / 60,
        secs % 60
    );
    Line::styled(words, Style::default().fg(Color::DarkGray))
}

struct TerminalSession {
    terminal: DefaultTerminal,
}

impl TerminalSession {
    fn init() -> Self {
        let terminal = ratatui::init();
        TERMINAL_TAKEN.store(true, Ordering::Relaxed);
        Self { terminal }
    }
}

impl Deref for TerminalSession {
    type Target = DefaultTerminal;

    fn deref(&self) -> &DefaultTerminal {
        &self.terminal
    }
}

impl DerefMut for TerminalSession {
    fn deref_mut(&mut self) -> &mut DefaultTerminal {
        &mut self.terminal
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        ratatui::restore();
        TERMINAL_TAKEN.store(false, Ordering::Relaxed);
    }
}

fn read_events() -> UnboundedReceiver<Event> {
    let (event_tx, event_rx) = unbounded_channel();

    std::thread::spawn(move || {
        loop {
            if let Ok(event) = crossterm::event::read() {
                if event_tx.send(event).is_err() {
                    break;
                }
            }
        }
    });

    event_rx
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiPage {
    Tree,
    Epochs,
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DetailFocus {
    #[default]
    Tree,
    Detail,
}

/// State for the Tree page. `collapsed` is keyed by arena index in the
/// shipped `ResourcesTree`; `selected` likewise. `filter` dims rows whose
/// label doesn't substring-match (it doesn't remove them so navigation
/// stays predictable). `show_unchanged` toggles whether `Ok` (no-change)
/// leaves remain visible.
#[derive(Debug, Default, Clone)]
struct TreePageState {
    collapsed: HashSet<usize>,
    selected: Option<usize>,
    list_offset: usize,
    detail_focus: DetailFocus,
    detail_scroll: u16,
    show_unchanged: bool,
    filter: String,
    filter_editing: bool,
    /// `gg` chord support: set after the first `g`, reset on any other key.
    awaiting_g: bool,
    /// Transient message shown in the footer until the next keypress.
    /// Used today by `n`/`N` when the jump-to-change search finds nothing.
    toast: Option<String>,
    /// What the preview differs in from the change set that was approved,
    /// once its own change set is in. `None` on every screen but that of a
    /// preview made after an apply stopped.
    differing: Option<Differing>,
}

/// What the Tree page draws of a preview made after an apply stopped: the
/// rows that differ from the change set that apply was held to.
#[derive(Debug, Clone)]
struct Differing {
    /// What the preview's change set differs in from the approved one.
    differs: ChangeSetDiff,

    /// For each row that differs, by arena index, what was approved for
    /// it, in words: an atom the two change sets answer differently for or
    /// that the approved one has no answer for, and a plan item whose
    /// handlers fire otherwise than approved.
    approved: HashMap<usize, String>,

    /// Those rows, and every branch above one.
    rows: HashSet<usize>,

    /// `d` toggles it: the page shows every row, and not those of `rows`
    /// alone.
    whole: bool,
}

impl TreePageState {
    fn new() -> Self {
        // Default to showing every row so operators see the full atom set
        // on first load. `u` toggles. The spec leaves the apply-time default
        // open; defaulting on keeps `Ok` rows visible until the operator
        // chooses to hide them.
        Self {
            show_unchanged: true,
            ..Self::default()
        }
    }

    /// Select `row`, whose detail then opens at its top, wherever the
    /// detail before it was scrolled to.
    fn select(&mut self, row: Option<usize>) {
        self.selected = row;
        self.detail_scroll = 0;
    }

    fn toggle_collapse(&mut self, arena_index: usize) {
        if self.collapsed.contains(&arena_index) {
            self.collapsed.remove(&arena_index);
        } else {
            self.collapsed.insert(arena_index);
        }
    }

    fn is_expanded(&self, arena_index: usize) -> bool {
        !self.collapsed.contains(&arena_index)
    }

    /// Whether the page leaves the row at `arena_index` out: it shows what
    /// differs from the approved change set alone, and the row does not.
    fn hides(&self, arena_index: usize) -> bool {
        let differing = self.differing.as_ref();
        differing
            .is_some_and(|differing| !differing.whole && !differing.rows.contains(&arena_index))
    }

    /// What was approved for the row at `arena_index`, where the preview
    /// differs from it.
    fn approved(&self, arena_index: usize) -> Option<&str> {
        let differing = self.differing.as_ref()?;
        differing.approved.get(&arena_index).map(String::as_str)
    }

    fn ensure_visible_row(&mut self, selected_row: usize, height: usize) {
        if height == 0 {
            return;
        }
        let bottom = self.list_offset + height.saturating_sub(1);
        if selected_row < self.list_offset {
            self.list_offset = selected_row;
        } else if selected_row > bottom {
            self.list_offset = selected_row.saturating_sub(height.saturating_sub(1));
        }
    }
}

/// State for the Epochs page. Selection cycles across every visible row -
/// epoch headers, atoms, phase headers, individual ops - via [`EpochsCursor`],
/// which stays stable across data arrivals (collapse/uncollapse, new ops)
/// even as the underlying row list reshuffles. `collapsed` is keyed by the
/// resource epoch index.
#[derive(Debug, Default, Clone)]
struct EpochsPageState {
    collapsed: HashSet<usize>,
    selected: Option<EpochsCursor>,
    list_offset: usize,
    detail_focus: DetailFocus,
    detail_scroll: u16,
    awaiting_g: bool,
    /// Transient message shown in the footer until the next keypress.
    /// Used today by `n`/`N` when the jump-to-change search finds nothing.
    toast: Option<String>,
}

impl EpochsPageState {
    /// Select `row`, whose detail then opens at its top, wherever the
    /// detail before it was scrolled to.
    fn select(&mut self, row: Option<EpochsCursor>) {
        self.selected = row;
        self.detail_scroll = 0;
    }

    fn toggle_collapse(&mut self, epoch: usize) {
        if self.collapsed.contains(&epoch) {
            self.collapsed.remove(&epoch);
        } else {
            self.collapsed.insert(epoch);
        }
    }

    fn is_expanded(&self, epoch: usize) -> bool {
        !self.collapsed.contains(&epoch)
    }

    fn ensure_visible_row(&mut self, selected_row: usize, height: usize) {
        if height == 0 {
            return;
        }
        let bottom = self.list_offset + height.saturating_sub(1);
        if selected_row < self.list_offset {
            self.list_offset = selected_row;
        } else if selected_row > bottom {
            self.list_offset = selected_row.saturating_sub(height.saturating_sub(1));
        }
    }
}

/// Stable selection key for the Epochs page. Survives row reshuffles when
/// epochs collapse/uncollapse or new ops arrive; the renderer maps it back to
/// the current row index each frame via [`build_epochs_rows`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EpochsCursor {
    EpochHeader {
        epoch: usize,
    },
    Atom {
        arena_index: usize,
    },
    PhaseHeader {
        epoch: usize,
        phase: Phase,
    },
    Op {
        epoch_index: usize,
        op_index: usize,
    },
    /// Non-selectable preview row under the pending epoch's header. Surfaces
    /// the `EpochSummary` counts so the handler-count forecast remains visible
    /// even before on-change-phase ops have arrived (which suppress their
    /// header).
    /// Navigation skips this cursor.
    PendingPreview {
        epoch: usize,
    },
}

/// Where a screen stands with telling its run to stop: the screen of a
/// run `lusid` came back to, on its key, and the screen of a run a
/// person's command started, on Ctrl-C, which asks nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cancel {
    /// Nothing was asked, or the operator said no.
    Idle,

    /// The key was pressed, and the screen asks before it sends anything:
    /// a cancel is not undone.
    Asking,

    /// The operator said yes, or pressed the Ctrl-C that stops a run, and
    /// the main loop sends the cancel next.
    Wanted,

    /// The cancel is on its way to the run. A second one would change
    /// nothing, so the key is offered no more.
    Sending,

    /// The cancel is written: the run was told to stop, and stops once
    /// what it has out has ended.
    Told,

    /// The cancel could not be sent, for the reason held. The key is
    /// offered again.
    NotSent(String),
}

/// A password, or the line that gives one to a run, as a screen holds it:
/// zeroed as it is dropped, and with no `Debug`, which `Zeroizing` has
/// and which prints what it holds. So no type that holds one can derive a
/// `Debug` that prints it.
struct Hidden(Zeroizing<String>);

impl Hidden {
    /// An empty one that holds as much as a line to a run, and is never
    /// made to grow: a string that grows leaves what it held behind.
    fn empty() -> Self {
        Self(Zeroizing::new(String::with_capacity(LINE_MAX)))
    }
}

impl Deref for Hidden {
    type Target = String;

    fn deref(&self) -> &String {
        &self.0
    }
}

impl DerefMut for Hidden {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.0
    }
}

/// The box a screen shows while its run asks for the password `sudo`
/// wants: the ask, as the stream gave it, and what the operator has typed
/// so far.
///
/// SECURITY: what is typed is drawn nowhere, logged nowhere and put into
/// no error: the screen draws a mark for each character and no more. It
/// is held as a [`Hidden`], so no assertion's or panic's message holds it.
struct SudoBox {
    /// The token of the ask on screen, which the answer holds.
    token: AskToken,

    /// What `sudo` asked with, as `[sudo] password for me:`.
    prompt: String,

    /// The password given at the ask before this one was wrong.
    after_wrong_password: bool,

    /// What was typed, which never grows ([`Hidden::empty`]).
    typed: Hidden,

    /// Why the last Enter sent nothing, where it did not.
    not_sent: Option<String>,
}

/// The mark the box draws for each character typed into it.
const TYPED_MARK: &str = "•";

impl SudoBox {
    fn of(token: &AskToken, prompt: &str, after_wrong_password: bool) -> Self {
        Self {
            token: token.clone(),
            prompt: prompt.to_owned(),
            after_wrong_password,
            typed: Hidden::empty(),
            not_sent: None,
        }
    }

    /// Take `typed` as the next character of the password. A control
    /// character is no part of one: the run reads a password that holds a
    /// line end, a carriage return or a NUL as no answer. Neither is a
    /// character past what a line to a run can hold.
    fn type_in(&mut self, typed: char) {
        let fits = self.typed.len() + typed.len_utf8() <= LINE_MAX;
        if !typed.is_control() && fits {
            self.typed.push(typed);
        }
    }

    /// What the pane above the pages holds while the box is up. `kept`
    /// says that `lusid` keeps what is typed for the apply that follows.
    fn text(&self, kept: bool) -> Text<'static> {
        let said = Style::default().fg(Color::Red);
        let mut lines = Vec::new();
        if self.after_wrong_password {
            lines.push(Line::styled(WRONG_PASSWORD, said));
        }
        if let Some(why) = &self.not_sent {
            lines.push(Line::styled(why.clone(), said));
        }
        let marks = TYPED_MARK.repeat(self.typed.chars().count());
        lines.push(Line::from(vec![
            Span::raw(format!("{} ", self.prompt.trim_end())),
            Span::styled(marks, Style::default().fg(Color::Yellow)),
            Span::styled("▏", Style::default().fg(Color::DarkGray)),
        ]));
        let goes = if kept {
            "what you type is not shown. It goes to sudo, for this preview and once more for \
             the apply you approve after it. Each run holds it until it ends"
        } else {
            "what you type is not shown. It goes to sudo, and the run holds it until it ends"
        };
        lines.push(Line::styled(goes, Style::default().fg(Color::DarkGray)));
        Text::from(lines)
    }
}

/// The title of the pane that holds the box.
const SUDO_BOX_TITLE: &str = "sudo asks for a password";

/// What the box says where its ask follows a wrong password.
const WRONG_PASSWORD: &str = "that password was wrong, and sudo asks again";

/// The key that tells a run `lusid` came back to to stop. Not `c`: Ctrl-C
/// leaves such a run, and the two would then differ by one held key.
const CANCEL_KEY: char = 'x';

/// What the screen says of a cancel that could not be sent, before why.
const CANCEL_NOT_SENT: &str = "the cancel was not sent";

/// Top-level TUI state. Holds the folded `AppView` from the wire plus
/// per-page UI state. The header strip's `subcommand` label is the only
/// thing the operator passes from the CLI; everything else is derived from
/// the wire.
struct TuiApp {
    /// The reader every line of the worker's stream goes through, before
    /// its event is folded into `app_view`.
    reader: StreamReader,
    app_view: AppView,
    subcommand: String,
    page: UiPage,

    tree: TreePageState,
    epochs: EpochsPageState,

    child_exited: bool,

    /// The worker ended any way but cleanly. Set with `child_exited`.
    child_failed: bool,

    /// The worker's end was not reported: the session to its machine
    /// closed with no word of it ([`end_not_reported`]). Set with
    /// `child_exited`.
    end_not_reported: bool,

    /// This screen is of the preview `lusid apply` shows before it applies
    /// ([`preview_then_apply`]). Once such a preview has ended with
    /// something to change, the screen asks whether to apply its change
    /// set ([`TuiApp::asked`]).
    asks_to_apply: bool,

    /// The change set of the apply that stopped before this preview was
    /// made, by the same flow. Once the preview's own change set is in,
    /// the screen shows what it differs in from this one ([`Differing`]).
    /// `None` for the flow's first preview, and on every other screen.
    approved: Option<ChangeSet>,

    /// This screen is of the apply `lusid apply` starts on a yes to its
    /// preview. Where such an apply stops short of its change set, the
    /// screen offers a fresh preview ([`TuiApp::offered`]).
    offers_preview: bool,

    /// The operator's answer to what the screen asks, the ask to apply or
    /// the offer of a fresh preview: a yes, or a no.
    answer: Option<bool>,

    /// The worker's stream has ended: no more events will arrive. A view
    /// that holds no ending by then never will.
    stream_ended: bool,

    /// This screen is of a run `lusid` came back to
    /// ([`Screen::of_a_record`]): its worker reads the run's record and
    /// is not the run's own. So the screen can tell the run to stop, and a
    /// stream that ends with no final event is a run that did not end.
    came_back: bool,

    /// The run ends when `lusid` does ([`Screen::of_a_run_that_ends_with_lusid`]),
    /// so leaving the screen while it is in flight ends it.
    ends_with_lusid: bool,

    /// The screen holds a way to tell its run to stop, which the loop
    /// says as it starts.
    can_stop: bool,

    /// Where this screen stands with telling its run to stop.
    cancel: Cancel,

    /// When the run ended: the time its final event was written, to the
    /// second. `None` until that event is read.
    ended_at: Option<String>,

    // Collect *all* stderr output.
    stderr_buffer: String,

    // stderr page UI state.
    stderr_scroll: u16,
    stderr_follow: bool,
    stderr_view_height: u16,

    /// `s` toggles side-by-side diff in the detail pane. Honored only when
    /// the detail pane is at least 140 cols wide; the renderer otherwise
    /// falls back to unified. State persists across width changes so the
    /// operator's preference survives a temporary resize below the
    /// breakpoint.
    side_by_side: bool,

    /// Detail-pane width captured during the last frame, used to gate the
    /// `s` toggle hint and the side-by-side fallback. 0 until the first
    /// frame draws.
    last_detail_width: u16,

    /// Set by `handle_event` when the operator answers an ask: the answer,
    /// which holds the token of the ask that was on screen. The main loop
    /// drains it into the worker's stdin after each event so the keypress
    /// and the wire write stay in lockstep.
    pending_answer: Option<AskAnswer>,

    /// The box, while the run asks for the password `sudo` wants. Set on
    /// each `SudoAsks` this screen does not answer itself, and cleared
    /// when the operator answers, at the next event of the stream, which
    /// says the run has left that ask, and when the stream ends.
    sudo_box: Option<SudoBox>,

    /// The password's line the main loop writes on the worker's stdin
    /// next ([`SudoPassword::line`]).
    pending_password: Option<Hidden>,

    /// The password one typing serves two runs with
    /// ([`preview_then_apply`]).
    /// - On the preview `lusid apply` shows first: what was last typed in
    ///   this screen's box, which the flow takes as the screen is left.
    ///   An ask that says it was wrong drops it.
    /// - On the apply of that preview: what the flow took. The screen
    ///   answers the apply's first ask with it, with no box, and holds it
    ///   no longer. An apply that asks nothing holds it until its screen
    ///   is dropped.
    /// - `None` on every other screen.
    kept_password: Option<Hidden>,

    /// The ask this screen last read from the stream, by its token, and
    /// when its run gives it up ([`Sequenced::gives_up_at`]).
    ask_gives_up: Option<(AskToken, SystemTime)>,

    /// What the screen's clock read as its loop last turned. `None` on a
    /// screen no loop has drawn.
    now: Option<SystemTime>,

    /// `?` toggles a modal help overlay listing every key binding. While on,
    /// the page's per-key handler is bypassed (except for the confirm-prompt
    /// keys, which must always reach the ack channel).
    show_help: bool,

    /// `f` toggles follow-mode. Auto-arms once per apply on the first
    /// Probing transition; never re-arms after the operator turns it off.
    /// Any navigation key disables it so the operator stays in control.
    follow: bool,

    /// The epoch the worker asks to apply, with the ask's token, which the
    /// answer holds, and what the epoch would do. Set on each
    /// `EpochReady`, and cleared when that epoch makes progress (its next
    /// `OperationsApplyEpochAdded`), when the run ends, or when the
    /// operator answers. The confirm prompt shows while it is set.
    pending_epoch: Option<(usize, AskToken, EpochSummary)>,

    /// The leaf arena index of the atom the worker last moved to `Probing`,
    /// `Probed`, `Changed` (its change, then its operations), `Failed` or
    /// `ProbeFailed`, which follow-mode selects. An atom that resolves to `NoChange` has nothing to follow
    /// to, and leaves it where it was.
    last_activity_atom: Option<usize>,

    /// The (epoch_index, op_index) of the operation an `OperationApply*`
    /// event last named. Follow-mode selects it on the Epochs page, so the
    /// running op is always on screen.
    last_activity_op: Option<(usize, usize)>,

    /// The resource epoch of the atom or the operation an event last named,
    /// zero-based. A failed run is labeled with it ([`epoch_label`]).
    last_named_epoch: Option<usize>,

    /// Set on the first probe of the run, which arms `follow` once. Never
    /// cleared, so a later probe does not arm it again after the operator
    /// turned follow off.
    auto_follow_armed: bool,

    /// One terminal emulator per operation, keyed on (epoch_index, op_index).
    /// Both stdout and stderr feed into the same parser so writes interleave
    /// in wire-arrival order (close to true write order). Created lazily on
    /// the first output event; not serialised on the wire because
    /// `vt100::Parser` is neither `Clone` nor `Serialize`.
    ///
    /// Scrollback caps at 200 rows per op (around 600 KiB cell storage); a
    /// long-running apply with hundreds of noisy ops trades fidelity at the
    /// top of the transcript for bounded memory.
    op_terminals: HashMap<(usize, usize), vt100::Parser>,
}

impl TuiApp {
    fn new(subcommand: String) -> Self {
        Self {
            reader: StreamReader::new(),
            app_view: AppView::default(),
            subcommand,
            page: UiPage::Tree,
            tree: TreePageState::new(),
            epochs: EpochsPageState::default(),
            child_exited: false,
            end_not_reported: false,
            child_failed: false,
            asks_to_apply: false,
            approved: None,
            offers_preview: false,
            answer: None,
            stream_ended: false,
            came_back: false,
            ends_with_lusid: false,
            can_stop: false,
            cancel: Cancel::Idle,
            ended_at: None,
            stderr_buffer: String::new(),
            stderr_scroll: 0,
            stderr_follow: true,
            stderr_view_height: 0,
            side_by_side: false,
            last_detail_width: 0,
            pending_answer: None,
            sudo_box: None,
            pending_password: None,
            kept_password: None,
            ask_gives_up: None,
            now: None,
            show_help: false,
            follow: false,
            pending_epoch: None,
            last_activity_atom: None,
            last_activity_op: None,
            last_named_epoch: None,
            auto_follow_armed: false,
            op_terminals: HashMap::new(),
        }
    }

    /// The change set of the preview `lusid apply` shows first, once that
    /// preview has ended as succeeded. `None` on every other screen.
    fn previewed_change_set(&self) -> Option<&ChangeSet> {
        let succeeded = matches!(self.app_view.ending, Some(RunEnding::Succeeded { .. }));
        let change_set = self.app_view.change_set.as_ref();
        change_set.filter(|_| self.asks_to_apply && succeeded)
    }

    /// The change set this screen asks to apply, while it asks: the
    /// preview's, once its worker has ended cleanly, where it holds
    /// something to do and the operator has not answered.
    fn asked(&self) -> Option<&ChangeSet> {
        let exited = self.child_exited && !self.child_failed;
        let asks = exited && self.answer.is_none();
        let change_set = self.previewed_change_set();
        change_set.filter(|change_set| asks && !nothing_to_change(change_set))
    }

    /// Whether this screen offers a fresh preview, while it does: it is of
    /// the apply `lusid apply` started, which stopped short of its change
    /// set ([`Stop`]), its worker has ended and the operator has not
    /// answered.
    fn offered(&self) -> bool {
        let stopped = Stop::of(self.app_view.ending.as_ref()).is_some();
        self.offers_preview && stopped && self.child_exited && self.answer.is_none()
    }

    /// Whether the operator said yes to the offer of a fresh preview. A
    /// yes is given only to the offer, so the run did stop.
    fn previews_again(&self) -> bool {
        self.offers_preview && self.answer == Some(true)
    }

    /// Whether the preview `lusid apply` shows first found nothing to
    /// change, so that the screen asks nothing and no apply follows it.
    fn nothing_to_apply(&self) -> bool {
        self.previewed_change_set().is_some_and(nothing_to_change)
    }

    /// What became of the preview `lusid apply` shows first, once its
    /// screen was left. A yes is given only to the ask, so the change set
    /// it approves is the one the screen showed.
    fn previewed(self) -> Previewed {
        debug_assert!(
            self.answer.is_none() || !self.nothing_to_apply(),
            "an answer was taken to a preview that asked nothing"
        );
        if self.nothing_to_apply() {
            return Previewed::NothingToChange;
        }
        match (self.app_view.change_set, self.answer) {
            (Some(change_set), Some(true)) => Previewed::Approved(change_set),
            _ => Previewed::NotApproved,
        }
    }

    /// Whether the keys go to the filter's prompt, which then takes each
    /// letter, Enter and Esc as its own.
    fn edits_filter(&self) -> bool {
        self.page == UiPage::Tree && self.tree.filter_editing
    }

    /// Whether leaving the screen now leaves a run in flight: the worker
    /// was not seen to end, and its stream has not said how the run ended.
    /// A screen left then is left before the run's end, which goes on or
    /// not as its way in has it.
    fn leaves_a_run_in_flight(&self) -> bool {
        !self.child_exited && self.app_view.ending.is_none()
    }

    /// Whether the run is stopping: its stream says that it was told to
    /// stop, by whoever told it, and it is in flight as far as this
    /// screen has read.
    fn stopping(&self) -> bool {
        let told = self.app_view.told_to_stop.is_some();
        told && self.leaves_a_run_in_flight() && !self.stream_ended
    }

    /// Whether the cancel key is offered: the run is one `lusid` came
    /// back to, it is in flight as far as this screen has read, nothing
    /// has told it to stop, and no cancel of this screen's is asked
    /// about, on its way or written. A second cancel would change
    /// nothing.
    fn offers_cancel(&self) -> bool {
        let in_flight = self.came_back && self.leaves_a_run_in_flight() && !self.stream_ended;
        let untold = self.app_view.told_to_stop.is_none();
        in_flight && untold && matches!(self.cancel, Cancel::Idle | Cancel::NotSent(_))
    }

    /// Whether Ctrl-C tells the run to stop: the run is one `lusid`
    /// started, which goes on without it, it is in flight as far as this
    /// screen has read, and this screen has no cancel on its way or
    /// written. So the first Ctrl-C stops the run and the next leaves it,
    /// and one whose cancel was not sent is tried again. Ctrl-C leaves a
    /// run `lusid` came back to, always.
    fn ctrl_c_stops(&self) -> bool {
        let started = self.can_stop && !self.came_back && !self.ends_with_lusid;
        let in_flight = self.leaves_a_run_in_flight() && !self.stream_ended;
        started && in_flight && matches!(self.cancel, Cancel::Idle | Cancel::NotSent(_))
    }

    /// Whether the screen asks before it sends a cancel. The ask goes
    /// when the run ends under it, and when the run is told to stop by
    /// another.
    fn asks_to_cancel(&self) -> bool {
        let untold = self.app_view.told_to_stop.is_none();
        self.cancel == Cancel::Asking
            && untold
            && self.leaves_a_run_in_flight()
            && !self.stream_ended
    }

    /// Take the cancel the operator said yes to, where one is still to be
    /// sent: it is then on its way, so each yes sends one. Returns whether
    /// there was one to take.
    fn take_cancel(&mut self) -> bool {
        let wanted = self.cancel == Cancel::Wanted;
        if wanted {
            self.cancel = Cancel::Sending;
        }
        wanted
    }

    /// The cancel this screen sent was written, or was refused as `told`
    /// says.
    fn cancel_came_to(&mut self, told: Result<(), AppError>) {
        debug_assert_eq!(
            self.cancel,
            Cancel::Sending,
            "a cancel came back that was not on its way"
        );
        self.cancel = match told {
            Ok(()) => Cancel::Told,
            Err(error) => Cancel::NotSent(error.to_string()),
        };
    }

    /// How long the ask this screen shows has before its run gives it
    /// up, as the screen's clock last read: [`ASK_LIMIT`] from when the
    /// ask was written, whoever is watching. `None` while it shows no ask
    /// of a run. The ask's line holds the time of the run's machine, so
    /// this is right as near as the two machines' clocks agree, on a
    /// screen that came back to the ask as on the one that started it.
    fn ask_left(&self) -> Option<Duration> {
        let (token, gives_up) = self.ask_gives_up.as_ref()?;
        let shown = self.shown_ask()? == token;
        let left = gives_up.duration_since(self.now?).unwrap_or_default();
        shown.then(|| left.min(ASK_LIMIT))
    }

    /// The token of the ask of its run this screen shows: the password's,
    /// in its box, or an epoch's. A run stands at one ask at a time.
    fn shown_ask(&self) -> Option<&AskToken> {
        let password = self.sudo_box.as_ref().map(|sudo_box| &sudo_box.token);
        password.or(self.pending_epoch.as_ref().map(|(_, token, _)| token))
    }

    /// Whether the worker that reads a record for this screen failed, and
    /// its stream ended with no line of the run to show, as that of one
    /// asked for a run the machine keeps no record of. Such a screen is
    /// left at once, and `lusid` prints the refusal.
    fn read_was_refused(&self) -> bool {
        let shows_nothing = self.stream_ended && self.app_view.started.is_none();
        self.came_back && self.child_failed && shows_nothing
    }

    /// Read one line of the worker's stream, and fold the event it holds.
    fn read_line(&mut self, line: &str) -> Result<(), TuiError> {
        if let Some(sequenced) = self.reader.read(line.as_bytes())? {
            if let AppUpdate::RunEnded(_) = sequenced.event {
                self.ended_at = Some(format!("{:.0}", sequenced.at));
            }
            if let AppUpdate::EpochReady { token, .. } | AppUpdate::SudoAsks { token, .. } =
                &sequenced.event
            {
                let gives_up = sequenced.gives_up_at();
                let gives_up = gives_up.and_then(|at| SystemTime::try_from(at).ok());
                self.ask_gives_up = gives_up.map(|at| (token.clone(), at));
            }
            self.apply_update(sequenced.event)?;
        }
        Ok(())
    }

    /// The worker's stream has ended. Returns the reader's refusal of a
    /// stream that ended with no final event, which the header shows as a
    /// failed run once the worker is seen to end, and not where its session
    /// closed with no word of that end.
    ///
    /// An ask still on screen goes: the stream that showed it has ended, so
    /// the screen no longer knows whether the ask still stands.
    fn end_stream(&mut self) -> Result<(), StreamError> {
        self.stream_ended = true;
        self.pending_epoch = None;
        self.sudo_box = None;
        self.reader.end()
    }

    /// Read one event: keep what the screen needs of it beside the fold,
    /// then fold it into `app_view`.
    ///
    /// What is kept is read before the fold takes the event. A fold that
    /// refuses an event ends the TUI, so nothing kept of one it refuses is
    /// drawn.
    fn apply_update(&mut self, update: AppUpdate) -> Result<(), TuiError> {
        if let Some(epoch) = self.epoch_named(&update) {
            self.last_named_epoch = Some(epoch);
        }
        // A run that stands at the password's ask writes no event until it
        // is answered or given up, but the one that says it was told to
        // stop, which ends that ask too. So any event after the ask says
        // the run has left it, in a record read long after as in a live
        // run.
        self.sudo_box = None;
        match &update {
            AppUpdate::OperationApplyStart { index } => {
                // A repeated `Start` for the same `(e, o)` resets the op
                // pane: drop any prior parser so the next byte lands on a
                // blank screen.
                self.op_terminals.remove(index);
                self.last_activity_op = Some(*index);
            }
            AppUpdate::OperationApplyStdout { index, stdout } => {
                self.feed_op_terminal(*index, stdout, OutputStream::Stdout);
                self.last_activity_op = Some(*index);
            }
            AppUpdate::OperationApplyStderr { index, stderr } => {
                self.feed_op_terminal(*index, stderr, OutputStream::Stderr);
                self.last_activity_op = Some(*index);
            }
            AppUpdate::OperationApplyOutputCut { index, stream } => {
                self.say_in_op_terminal(*index, &plain::output_cut_words(*stream));
                self.last_activity_op = Some(*index);
            }
            AppUpdate::OperationApplyOutputLeftOut {
                index,
                stream,
                chunks,
                bytes,
            } => {
                let words = plain::output_left_out_words(*stream, *chunks, *bytes);
                self.say_in_op_terminal(*index, &words);
                self.last_activity_op = Some(*index);
            }
            AppUpdate::OperationApplyComplete { index, .. } => {
                self.last_activity_op = Some(*index);
            }
            AppUpdate::ResourceStatesNodeStart { atom } => {
                self.atom_at_work(atom);
                // Follow arms once, on the first probe: arming it again
                // would turn it back on after the operator turned it off.
                if !self.auto_follow_armed {
                    self.auto_follow_armed = true;
                    self.follow = true;
                }
            }
            AppUpdate::ResourceStatesNodeComplete { atom, .. }
            | AppUpdate::ResourceChangesNode {
                atom,
                change: Some(_),
            }
            | AppUpdate::OperationsNode { atom, .. }
            | AppUpdate::ResourceApplyFailed { atom, .. } => {
                self.atom_at_work(atom);
            }
            AppUpdate::EpochReady {
                resource_epoch,
                token,
                summary,
            } => {
                // The worker asks at most once per resource epoch, and only
                // after the prior epoch was answered. A second ask while one
                // is pending means the stream is out of step.
                debug_assert!(
                    self.pending_epoch.is_none(),
                    "EpochReady for epoch {resource_epoch} arrived while {pending:?} was pending",
                    pending = self.pending_epoch.as_ref().map(|(e, _, _)| e),
                );
                self.pending_epoch = Some((*resource_epoch, token.clone(), summary.clone()));
            }
            AppUpdate::SudoAsks {
                token,
                prompt,
                after_wrong_password,
            } => {
                // What this screen was handed answers the first ask, and
                // no later one: an ask after a wrong password is the
                // operator's, and what was kept was that wrong password.
                let kept = self.kept_password.take();
                let kept = kept.filter(|_| !after_wrong_password);
                // A line that cannot be built leaves the ask to the box.
                // None is known: what was kept made a line for the
                // preview's ask, and every token is as long.
                let line = kept.map(|kept| SudoPassword::line(token, &kept));
                debug_assert!(
                    !matches!(line, Some(Err(_))),
                    "what made a line for the preview's ask makes none for the apply's"
                );
                let line = line.and_then(Result::ok);
                match line {
                    Some(line) => self.pending_password = Some(Hidden(line)),
                    None => {
                        // The keys go to the box, so the help gives way.
                        self.show_help = false;
                        self.sudo_box = Some(SudoBox::of(token, prompt, *after_wrong_password));
                    }
                }
            }
            AppUpdate::OperationsApplyEpochAdded { resource_epoch, .. } => {
                // The epoch asked about is running, so the footer goes back
                // to the status. An op epoch of another resource epoch
                // leaves the ask up.
                if let Some((pending, _, _)) = &self.pending_epoch
                    && pending == resource_epoch
                {
                    self.pending_epoch = None;
                }
            }
            // A removal that was asked about has ended, so its ask was
            // answered: one whose change took no operation sends no
            // epoch of them.
            AppUpdate::Removal(_) => {
                let of_removals =
                    |(_, _, summary): &(_, _, EpochSummary)| summary.ask == EpochAsk::Removals;
                if self.pending_epoch.as_ref().is_some_and(of_removals) {
                    self.pending_epoch = None;
                }
            }
            AppUpdate::RunEnded(ending) => {
                if let RunEnding::Failed {
                    error:
                        RunError {
                            kind: RunErrorKind::Probe { atom },
                            ..
                        },
                } = ending
                {
                    self.atom_at_work(atom);
                }
                self.pending_epoch = None;
            }
            // The whole preview is in, and no atom is left to follow.
            // Where follow still holds the selection, it goes back to the
            // top, so that the screen opens on the plan and not on the atom
            // that was probed last. An operator who took the selection
            // keeps it.
            AppUpdate::ChangeSet(_) if self.follow => {
                self.follow = false;
                self.tree.select(None);
                self.tree.list_offset = 0;
                self.epochs.select(None);
                self.epochs.list_offset = 0;
            }
            _ => {}
        }

        let previewed = matches!(update, AppUpdate::ChangeSet(_));
        let current = std::mem::take(&mut self.app_view);
        self.app_view = current.update(update)?;
        if previewed {
            self.read_against_approved();
        }
        Ok(())
    }

    /// The preview's change set is in. Where the preview was made after an
    /// apply stopped, work out what it differs in from the change set that
    /// apply was held to, once, for the pane above the pages and for the
    /// Tree page, which opens on those rows alone.
    fn read_against_approved(&mut self) {
        let (Some(approved), Some(change_set)) = (&self.approved, &self.app_view.change_set) else {
            return;
        };
        let differs = ChangeSetDiff::between(approved, change_set);
        self.tree.differing = Some(differing_rows(&self.app_view, approved, differs));
        self.clamp_tree_selection_to_visible();
    }

    /// The resource epoch the run is in, where `update` names an atom or an
    /// operation of it. `None` for any other event.
    ///
    /// `RunCovers` and `RunLeaves` name atoms of every epoch, before the
    /// run is in one, and give `None`. So do two events more that name
    /// atoms. Each may name an atom of an earlier epoch, and comes after
    /// an event that named the epoch the run is in:
    /// - `ResourceApplyFailed` names each atom that fired a failed
    ///   `on_change` handler, after the failed operation.
    /// - The final event of an operation that failed names the same atoms.
    ///   Of a probe that failed, it names the atom whose start came before.
    fn epoch_named(&self, update: &AppUpdate) -> Option<usize> {
        let view = &self.app_view;
        match update {
            AppUpdate::ResourceStatesNodeStart { atom }
            | AppUpdate::ResourceStatesNodeComplete { atom, .. }
            | AppUpdate::ResourceChangesNode { atom, .. }
            | AppUpdate::ResourceLeftOffline { atom, .. }
            | AppUpdate::OperationsNode { atom, .. } => {
                view.epoch_of_atom(view.index_of_atom(atom)?)
            }
            AppUpdate::OperationsApplyEpochAdded { resource_epoch, .. }
            | AppUpdate::OperationsLeftOffline { resource_epoch, .. }
            | AppUpdate::UnknownsAppliedOffline { resource_epoch, .. } => Some(*resource_epoch),
            AppUpdate::OperationApplyStart { index }
            | AppUpdate::OperationApplyStdout { index, .. }
            | AppUpdate::OperationApplyStderr { index, .. }
            | AppUpdate::OperationApplyOutputCut { index, .. }
            | AppUpdate::OperationApplyOutputLeftOut { index, .. }
            | AppUpdate::OperationApplyComplete { index, .. } => {
                Some(view.operation_epoch_meta(index.0)?.resource_epoch)
            }
            // Every other event, by name, so that the compiler asks where a
            // new event goes.
            AppUpdate::StreamVersion { .. }
            | AppUpdate::RunStarted(_)
            | AppUpdate::ResourceParams { .. }
            | AppUpdate::PipelineInfo { .. }
            | AppUpdate::ResourcesStart {}
            | AppUpdate::ResourcesNode { .. }
            | AppUpdate::ResourcesComplete {}
            | AppUpdate::RunCovers { .. }
            | AppUpdate::RunLeaves { .. }
            | AppUpdate::HandlersOwed { .. }
            | AppUpdate::HandlersSettled { .. }
            | AppUpdate::HandlersCarriedIn { .. }
            | AppUpdate::HandlersDropped { .. }
            | AppUpdate::SetNamesAnotherPlan(_)
            | AppUpdate::LockWritten(_)
            | AppUpdate::SetHoldsUnnamed(_)
            | AppUpdate::Removal(_)
            | AppUpdate::EpochReady { .. }
            | AppUpdate::SudoAsks { .. }
            | AppUpdate::RunToldToStop { .. }
            | AppUpdate::VersionList(_)
            | AppUpdate::ChangeSet(_)
            | AppUpdate::ResourceApplyFailed { .. }
            | AppUpdate::RunEnded(_) => None,
        }
    }

    /// Follow-mode goes to the atom `atom` names, by its leaf's arena index.
    /// A key the tree does not hold is one the fold refuses next.
    fn atom_at_work(&mut self, atom: &AtomKey) {
        if let Some(index) = self.app_view.index_of_atom(atom) {
            self.last_activity_atom = Some(index);
        }
    }

    /// The terminal of the operation at `index`, made at the first thing
    /// written to it.
    fn op_terminal(&mut self, index: (usize, usize)) -> &mut vt100::Parser {
        self.op_terminals.entry(index).or_insert_with(|| {
            vt100::Parser::new(
                OP_TERM_INITIAL_ROWS,
                OP_TERM_INITIAL_COLS,
                OP_TERM_SCROLLBACK,
            )
        })
    }

    /// Write a line of lusid's own into an operation's terminal, where
    /// the stream says something of the output that is no part of it. The
    /// line stands by itself, dim and in brackets: it starts a new line
    /// where the output left the cursor in the middle of one, and takes
    /// the place of a line the output was redrawing.
    fn say_in_op_terminal(&mut self, index: (usize, usize), words: &str) {
        let parser = self.op_terminal(index);
        if parser.screen().cursor_position().1 != 0 {
            parser.process(b"\r\n");
        }
        parser.process(format!("\x1b[2K\x1b[2m[lusid: {words}]\x1b[0m\r\n").as_bytes());
    }

    /// Append one chunk of operation output into the per-op terminal
    /// emulator.
    ///
    /// Chunks ship from the producer with their original terminator
    /// retained: `\r\n`, `\r` alone (a progress-bar redraw), `\n` alone,
    /// or none (the output's last chunk, or one cut by length). The match
    /// splits the body from the trailing terminator so we can decide what
    /// to feed vt100:
    ///
    /// - `\r\n` or `\r` alone: pass through as-is. Bare `\r` resets the
    ///   cursor column without advancing the row, so the next chunk
    ///   overwrites the current row in place.
    /// - `\n` alone: feed `\r\n` instead. Operation pipes aren't backed
    ///   by a PTY, so programs emit `\n` without the kernel's tty-layer
    ///   CR translation; feeding bare `\n` to vt100 yields the
    ///   LF-without-CR staircase effect.
    /// - no terminator: feed body only.
    ///
    /// `stream` distinguishes stdout from stderr so stderr lines render
    /// in red - matching the prior plain-text section's colour treatment
    /// without losing the terminal-emulator semantics for either stream.
    /// The SGR reset (`\x1b[0m`) follows the body so any leftover styling
    /// does not bleed past the terminator.
    fn feed_op_terminal(&mut self, index: (usize, usize), chunk: &[u8], stream: OutputStream) {
        let parser = self.op_terminal(index);
        let (body, terminator): (&[u8], &[u8]) = match chunk {
            [body @ .., b'\r', b'\n'] => (body, b"\r\n"),
            [body @ .., b'\r'] => (body, b"\r"),
            [body @ .., b'\n'] => (body, b"\r\n"),
            _ => (chunk, b""),
        };
        if let OutputStream::Stderr = stream {
            parser.process(b"\x1b[31m");
        }
        parser.process(body);
        parser.process(b"\x1b[0m");
        parser.process(terminator);
    }

    fn handle_event(&mut self, event: Event) -> Result<bool, TuiError> {
        let Event::Key(KeyEvent {
            code,
            modifiers,
            kind,
            ..
        }) = event
        else {
            return Ok(false);
        };
        // A key acts as it goes down, and where it is held. Its release
        // is an event of its own on Windows (crossterm 0.29.0,
        // `parse_key_event_record` in `src/event/sys/windows/parse.rs`),
        // and does nothing here: a key would else act twice there.
        // Note(cc): a character typed by an Alt code comes there as a
        // release alone, with no press, so the filter takes none. Trigger:
        // someone needs one in a filter on Windows. A release is then told
        // from an Alt code by the press it follows.
        if kind == KeyEventKind::Release {
            return Ok(false);
        }
        // Ctrl-C is taken wherever the UI stands, the filter's prompt,
        // the help and the password's box included. The terminal is in
        // raw mode, so the key raises no signal and is read here. It
        // stops a run a person's command started, with no ask: a person
        // who presses it takes the run for stopped. Else it ends the UI.
        if code == KeyCode::Char('c') && modifiers == KeyModifiers::CONTROL {
            if self.ctrl_c_stops() {
                self.cancel = Cancel::Wanted;
                return Ok(false);
            }
            return Ok(true);
        }
        if modifiers != KeyModifiers::NONE && modifiers != KeyModifiers::SHIFT {
            return Ok(false);
        }

        // The box takes every key while it is up: a letter that is a key
        // elsewhere, as `q`, is a letter of the password there.
        if self.sudo_box.is_some() {
            self.handle_event_sudo_box(code);
            return Ok(false);
        }

        // The ask before a cancel: a yes has the main loop send it, and a
        // no puts the key back. Any other key is taken as below, so the
        // run can be looked at before the answer, and `q` still leaves.
        if self.asks_to_cancel() && !self.edits_filter() {
            match code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    self.cancel = Cancel::Wanted;
                    return Ok(false);
                }
                KeyCode::Esc => {
                    self.cancel = Cancel::Idle;
                    return Ok(false);
                }
                _ => {}
            }
        }

        // The ask of the preview `lusid apply` shows first, and the offer
        // of a fresh preview after its apply stopped: a yes or a no is
        // kept, and either leaves this screen. The keys are those of the
        // per-epoch confirm below, and are taken as its are.
        if (self.asked().is_some() || self.offered()) && !self.edits_filter() {
            match code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    self.answer = Some(true);
                    return Ok(true);
                }
                KeyCode::Esc => {
                    self.answer = Some(false);
                    return Ok(true);
                }
                _ => {}
            }
        }

        // While a per-epoch confirm is on screen, intercept y/Enter (apply)
        // and Esc (abort) before they reach the page handler. Everything
        // else passes through, including `n`/`N` change-walk, so the
        // operator can inspect the pending epoch in the tree/detail pane
        // before answering. The help overlay does not block these keys:
        // the operator must never lose the ack channel while help is open.
        // The filter's prompt does: a `y` typed there is a letter of the
        // filter, and its Enter and Esc end the prompt.
        // Follow-mode is preserved across the ack so the cursor can track
        // the apply phase's ops as they stream in.
        if self.pending_epoch.is_some() && !self.edits_filter() {
            let action = match code {
                KeyCode::Char('y') | KeyCode::Enter => Some(AckAction::Apply),
                KeyCode::Esc => Some(AckAction::Abort),
                _ => None,
            };
            if let Some(action) = action
                && let Some((_, token, _)) = self.pending_epoch.take()
            {
                // The answer holds the token of the ask on screen, which
                // this screen read from the stream: the worker takes no
                // other for it.
                self.pending_answer = Some(AskAnswer { token, action });
                return Ok(false);
            }
        }

        // Help overlay is modal: while open, only `?`/`Esc` close it and
        // `q` still quits. Everything else is swallowed so accidental page
        // navigation doesn't happen behind the overlay.
        if self.show_help {
            match code {
                KeyCode::Char('?') | KeyCode::Esc => {
                    self.show_help = false;
                }
                KeyCode::Char('q') => return Ok(true),
                _ => {}
            }
            return Ok(false);
        }

        // The keys of every page, which the page handlers never see. In
        // the filter's prompt each is a letter of the filter.
        if !self.edits_filter() {
            match code {
                KeyCode::Char('?') => {
                    self.show_help = true;
                    return Ok(false);
                }
                // The page handlers see follow-mode as it is after the key.
                KeyCode::Char('f') => {
                    self.follow = !self.follow;
                    return Ok(false);
                }
                // The key that cancels asks first, and sends nothing.
                KeyCode::Char(CANCEL_KEY) if self.offers_cancel() => {
                    self.cancel = Cancel::Asking;
                    return Ok(false);
                }
                _ => {}
            }
        }

        match self.page {
            UiPage::Tree => Ok(self.handle_event_tree(code)),
            UiPage::Epochs => Ok(self.handle_event_epochs(code)),
            UiPage::Stderr => Ok(self.handle_event_stderr(code)),
        }
    }

    /// A key pressed while the box is up. Enter gives what was typed to
    /// the run, as the line the main loop writes next, and Esc refuses
    /// the ask, which ends the run as aborted. Either takes the box down.
    fn handle_event_sudo_box(&mut self, code: KeyCode) {
        let Some(mut sudo_box) = self.sudo_box.take() else {
            return;
        };
        match code {
            KeyCode::Enter => match SudoPassword::line(&sudo_box.token, &sudo_box.typed) {
                Ok(line) => {
                    self.pending_password = Some(Hidden(line));
                    // The preview `lusid apply` shows first keeps it for
                    // the apply that follows.
                    self.kept_password = self.asks_to_apply.then_some(sudo_box.typed);
                    return;
                }
                // The error holds the line's length, and nothing of it.
                Err(too_long) => {
                    sudo_box.typed.zeroize();
                    sudo_box.not_sent = Some(too_long.to_string());
                }
            },
            KeyCode::Esc => {
                self.pending_answer = Some(AskAnswer {
                    token: sudo_box.token,
                    action: AckAction::Abort,
                });
                return;
            }
            KeyCode::Backspace => {
                sudo_box.typed.pop();
            }
            KeyCode::Char(typed) => sudo_box.type_in(typed),
            _ => {}
        }
        self.sudo_box = Some(sudo_box);
    }

    fn handle_event_tree(&mut self, code: KeyCode) -> bool {
        // Any keypress clears the prior `n`/`N` toast. Set again below if
        // the next jump is still a no-op, so repeated `n` presses keep
        // the message visible without sticking around after the operator
        // moves on.
        self.tree.toast = None;

        // Nav keys take manual control of the cursor; disable follow so it
        // doesn't yank selection back to the latest activity next frame.
        // Page switches, `Tab`, view toggles (u/s) and help don't count.
        if is_disabling_nav_key(code) {
            self.follow = false;
        }

        // Filter input mode captures most keys; Enter/Esc end it.
        if self.tree.filter_editing {
            match code {
                KeyCode::Esc => {
                    self.tree.filter_editing = false;
                    self.tree.filter.clear();
                }
                KeyCode::Enter => {
                    self.tree.filter_editing = false;
                }
                KeyCode::Backspace => {
                    self.tree.filter.pop();
                }
                KeyCode::Char(c) => {
                    self.tree.filter.push(c);
                }
                _ => {}
            }
            return false;
        }

        let was_awaiting_g = self.tree.awaiting_g;
        self.tree.awaiting_g = false;

        match code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc => {
                if !self.tree.filter.is_empty() {
                    self.tree.filter.clear();
                } else {
                    return true;
                }
            }

            KeyCode::Char('1') => self.page = UiPage::Tree,
            KeyCode::Char('2') => self.page = UiPage::Epochs,
            KeyCode::Char('e') => {
                self.page = UiPage::Stderr;
                self.stderr_follow = true;
                self.stderr_scroll = u16::MAX;
            }

            KeyCode::Tab => {
                self.tree.detail_focus = match self.tree.detail_focus {
                    DetailFocus::Tree => DetailFocus::Detail,
                    DetailFocus::Detail => DetailFocus::Tree,
                };
            }

            KeyCode::Char('/') => {
                self.tree.filter_editing = true;
                self.tree.filter.clear();
            }

            KeyCode::Char('u') => {
                self.tree.show_unchanged = !self.tree.show_unchanged;
                self.clamp_tree_selection_to_visible();
            }

            KeyCode::Char('s') => self.side_by_side = !self.side_by_side,

            KeyCode::Char('d') => {
                if let Some(differing) = &mut self.tree.differing {
                    differing.whole = !differing.whole;
                    self.clamp_tree_selection_to_visible();
                }
            }

            KeyCode::Char('g') => {
                if was_awaiting_g {
                    self.tree_jump_first();
                } else {
                    self.tree.awaiting_g = true;
                }
            }
            KeyCode::Char('G') => self.tree_jump_last(),

            KeyCode::Char('n') => self.tree_jump_to_change(true),
            KeyCode::Char('N') => self.tree_jump_to_change(false),

            KeyCode::Down | KeyCode::Char('j') => self.tree_move_or_scroll(1),
            KeyCode::Up | KeyCode::Char('k') => self.tree_move_or_scroll(-1),

            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(sel) = self.tree.selected
                    && is_branch(&self.app_view, sel)
                {
                    self.tree.collapsed.remove(&sel);
                }
            }

            KeyCode::Left | KeyCode::Char('h') => {
                if let Some(sel) = self.tree.selected
                    && is_branch(&self.app_view, sel)
                {
                    self.tree.collapsed.insert(sel);
                }
                // Collapsing a branch never hides its own row, but if the
                // selection points at a descendant of a newly-collapsed
                // branch the next clamp call cleans it up.
                self.clamp_tree_selection_to_visible();
            }

            KeyCode::Char(' ') => {
                if let Some(sel) = self.tree.selected
                    && is_branch(&self.app_view, sel)
                {
                    self.tree.toggle_collapse(sel);
                }
                self.clamp_tree_selection_to_visible();
            }

            _ => {}
        }

        false
    }

    fn handle_event_epochs(&mut self, code: KeyCode) -> bool {
        // Any keypress clears the prior `n`/`N` toast. Set again below if
        // the next jump is still a no-op. Mirrors the Tree page.
        self.epochs.toast = None;

        if is_disabling_nav_key(code) {
            self.follow = false;
        }

        let was_awaiting_g = self.epochs.awaiting_g;
        self.epochs.awaiting_g = false;

        match code {
            KeyCode::Char('q') => return true,
            // Esc closes the page (returns to Tree) to match standard TUI
            // conventions; `q` is the only way to quit, so the operator can't
            // accidentally exit by tapping Esc.
            KeyCode::Esc => self.page = UiPage::Tree,

            KeyCode::Char('1') => self.page = UiPage::Tree,
            KeyCode::Char('2') => self.page = UiPage::Epochs,
            KeyCode::Char('e') => {
                self.page = UiPage::Stderr;
                self.stderr_follow = true;
                self.stderr_scroll = u16::MAX;
            }

            KeyCode::Tab => {
                self.epochs.detail_focus = match self.epochs.detail_focus {
                    DetailFocus::Tree => DetailFocus::Detail,
                    DetailFocus::Detail => DetailFocus::Tree,
                };
            }

            KeyCode::Char('s') => self.side_by_side = !self.side_by_side,

            KeyCode::Char('g') => {
                if was_awaiting_g {
                    self.epochs_jump_first();
                } else {
                    self.epochs.awaiting_g = true;
                }
            }
            KeyCode::Char('G') => self.epochs_jump_last(),

            KeyCode::Char('n') => self.epochs_jump_to_change(true),
            KeyCode::Char('N') => self.epochs_jump_to_change(false),

            KeyCode::Down | KeyCode::Char('j') => self.epochs_move_or_scroll(1),
            KeyCode::Up | KeyCode::Char('k') => self.epochs_move_or_scroll(-1),

            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(EpochsCursor::EpochHeader { epoch }) = self.epochs.selected {
                    self.epochs.collapsed.remove(&epoch);
                }
            }

            KeyCode::Left | KeyCode::Char('h') => {
                if let Some(EpochsCursor::EpochHeader { epoch }) = self.epochs.selected {
                    self.epochs.collapsed.insert(epoch);
                    self.clamp_epochs_selection_to_visible();
                }
            }

            KeyCode::Char(' ') => {
                if let Some(EpochsCursor::EpochHeader { epoch }) = self.epochs.selected {
                    self.epochs.toggle_collapse(epoch);
                    self.clamp_epochs_selection_to_visible();
                }
            }

            _ => {}
        }
        false
    }

    fn handle_event_stderr(&mut self, code: KeyCode) -> bool {
        if is_disabling_nav_key(code) {
            self.follow = false;
        }

        match code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc => self.page = UiPage::Tree,

            KeyCode::Char('1') => self.page = UiPage::Tree,
            KeyCode::Char('2') => self.page = UiPage::Epochs,
            KeyCode::Char('e') => self.page = UiPage::Tree,

            KeyCode::Up | KeyCode::Char('k') => self.stderr_scroll_up(1),
            KeyCode::Down | KeyCode::Char('j') => self.stderr_scroll_down(1),

            KeyCode::PageUp => {
                let step = self.stderr_view_height.max(1);
                self.stderr_scroll_up(step);
            }
            KeyCode::PageDown => {
                let step = self.stderr_view_height.max(1);
                self.stderr_scroll_down(step);
            }

            KeyCode::Home | KeyCode::Char('g') => {
                self.stderr_follow = false;
                self.stderr_scroll = 0;
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.stderr_follow = true;
                self.stderr_scroll = u16::MAX;
            }

            _ => {}
        }
        false
    }

    fn tree_move_or_scroll(&mut self, delta: i32) {
        if self.tree.detail_focus == DetailFocus::Detail {
            if delta > 0 {
                self.tree.detail_scroll = self.tree.detail_scroll.saturating_add(delta as u16);
            } else {
                self.tree.detail_scroll = self.tree.detail_scroll.saturating_sub((-delta) as u16);
            }
        } else {
            self.tree_move(delta);
        }
    }

    fn tree_move(&mut self, delta: i32) {
        let rows = build_visible_rows(&self.app_view, &self.tree);
        if rows.is_empty() {
            self.tree.select(None);
            self.tree.list_offset = 0;
            return;
        }
        let current = rows
            .iter()
            .position(|r| Some(r.arena_index) == self.tree.selected)
            .unwrap_or(0);
        let next = if delta >= 0 {
            (current + delta as usize).min(rows.len() - 1)
        } else {
            current.saturating_sub((-delta) as usize)
        };
        self.tree.select(Some(rows[next].arena_index));
    }

    fn tree_jump_first(&mut self) {
        let rows = build_visible_rows(&self.app_view, &self.tree);
        if let Some(first) = rows.first() {
            self.tree.select(Some(first.arena_index));
        }
    }

    fn tree_jump_last(&mut self) {
        let rows = build_visible_rows(&self.app_view, &self.tree);
        if let Some(last) = rows.last() {
            self.tree.select(Some(last.arena_index));
        }
    }

    /// Move the selection to the next (or, for `forward = false`, previous)
    /// row whose badge represents a change worth investigating - `Changed`
    /// or `Failed`. Branch rollups are included so the operator can land on
    /// a collapsed plan-item branch and drill in. `Ok`, `Planned`, and
    /// `Running` are skipped: the operator is hunting for resolved-with-
    /// difference rows. No wrap-around; if no target exists in the chosen
    /// direction, the selection stays put and a one-shot footer toast
    /// surfaces "no more changes".
    fn tree_jump_to_change(&mut self, forward: bool) {
        let rows = build_visible_rows(&self.app_view, &self.tree);
        if rows.is_empty() {
            self.tree.toast = Some("no more changes".into());
            return;
        }
        let current = rows
            .iter()
            .position(|r| Some(r.arena_index) == self.tree.selected);
        let target = if forward {
            let start = current.map(|i| i + 1).unwrap_or(0);
            rows[start..]
                .iter()
                .position(is_change_target)
                .map(|i| start + i)
        } else {
            let end = current.unwrap_or(rows.len());
            rows[..end].iter().rposition(is_change_target)
        };
        match target {
            Some(idx) => {
                self.tree.select(Some(rows[idx].arena_index));
            }
            None => {
                self.tree.toast = Some("no more changes".into());
            }
        }
    }

    /// After collapsing or hiding-Ok-leaves, the previously-selected arena
    /// index may no longer appear in `build_visible_rows`. Move the
    /// selection to the nearest still-visible row so the detail pane and
    /// future j/k presses operate on something the operator can see.
    ///
    /// "Nearest" is defined as "largest visible arena index that is
    /// `<= prev`". The resources tree ships in pre-order, so this lands on
    /// the parent branch when a descendant is hidden, and on the previous
    /// sibling otherwise — close to where the operator's eyes were.
    fn clamp_tree_selection_to_visible(&mut self) {
        let rows = build_visible_rows(&self.app_view, &self.tree);
        if rows.is_empty() {
            self.tree.select(None);
            return;
        }
        let Some(prev) = self.tree.selected else {
            self.tree.select(rows.first().map(|r| r.arena_index));
            return;
        };
        if rows.iter().any(|r| r.arena_index == prev) {
            return;
        }
        let fallback = rows
            .iter()
            .filter(|r| r.arena_index <= prev)
            .max_by_key(|r| r.arena_index)
            .or_else(|| rows.first());
        self.tree.select(fallback.map(|r| r.arena_index));
    }

    fn epochs_move_or_scroll(&mut self, delta: i32) {
        if self.epochs.detail_focus == DetailFocus::Detail {
            if delta > 0 {
                self.epochs.detail_scroll = self.epochs.detail_scroll.saturating_add(delta as u16);
            } else {
                self.epochs.detail_scroll =
                    self.epochs.detail_scroll.saturating_sub((-delta) as u16);
            }
        } else {
            self.epochs_move(delta);
        }
    }

    fn epochs_rows(&self) -> Vec<EpochsRow> {
        build_epochs_rows(&self.app_view, self.pending_epoch.as_ref(), &self.epochs)
    }

    fn epochs_move(&mut self, delta: i32) {
        let rows = self.epochs_rows();
        if rows.is_empty() {
            self.epochs.select(None);
            self.epochs.list_offset = 0;
            return;
        }
        let current = rows
            .iter()
            .position(|r| Some(r.cursor) == self.epochs.selected)
            .unwrap_or(0);
        let next = step_skipping_non_selectable(&rows, current, delta);
        self.epochs.select(Some(rows[next].cursor));
    }

    fn epochs_jump_first(&mut self) {
        let rows = self.epochs_rows();
        if let Some(first) = rows
            .iter()
            .find(|r| !matches!(r.cursor, EpochsCursor::PendingPreview { .. }))
        {
            self.epochs.select(Some(first.cursor));
        }
    }

    fn epochs_jump_last(&mut self) {
        let rows = self.epochs_rows();
        if let Some(last) = rows
            .iter()
            .rfind(|r| !matches!(r.cursor, EpochsCursor::PendingPreview { .. }))
        {
            self.epochs.select(Some(last.cursor));
        }
    }

    /// Walk selection to the next (or previous) row whose badge marks a
    /// change-bearing target on the Epochs page. Mirrors the Tree page's
    /// `tree_jump_to_change`: epoch-header rollups count as change targets
    /// alongside the atoms beneath them, so `n` from a Planned section first
    /// lands on the section header, then on each Changed/Failed row inside.
    /// Op rows whose badge resolves to Changed/Failed are included too.
    /// Surfaces a one-shot footer toast when no such row exists.
    fn epochs_jump_to_change(&mut self, forward: bool) {
        let rows = self.epochs_rows();
        if rows.is_empty() {
            self.epochs.toast = Some("no more changes".into());
            return;
        }
        let current = rows
            .iter()
            .position(|r| Some(r.cursor) == self.epochs.selected);
        let target = if forward {
            let start = current.map(|i| i + 1).unwrap_or(0);
            rows[start..]
                .iter()
                .position(is_change_target_epochs)
                .map(|i| start + i)
        } else {
            let end = current.unwrap_or(rows.len());
            rows[..end].iter().rposition(is_change_target_epochs)
        };
        match target {
            Some(idx) => {
                self.epochs.select(Some(rows[idx].cursor));
            }
            None => {
                self.epochs.toast = Some("no more changes".into());
            }
        }
    }

    /// After collapsing, the previously-selected cursor may no longer appear
    /// in the visible rows. Move the selection to the still-visible header of
    /// the same epoch (every row carries one), falling back to the first row.
    /// Mirrors [`TuiApp::clamp_tree_selection_to_visible`].
    fn clamp_epochs_selection_to_visible(&mut self) {
        let rows = self.epochs_rows();
        if rows.is_empty() {
            self.epochs.select(None);
            return;
        }
        let Some(prev) = self.epochs.selected else {
            self.epochs.select(rows.first().map(|r| r.cursor));
            return;
        };
        if rows.iter().any(|r| r.cursor == prev) {
            return;
        }
        let prev_epoch = epochs_cursor_epoch(&self.app_view, prev);
        let fallback = rows
            .iter()
            .rfind(|r| matches!(r.cursor, EpochsCursor::EpochHeader { epoch } if Some(epoch) == prev_epoch))
            .or_else(|| rows.first());
        self.epochs.select(fallback.map(|r| r.cursor));
    }

    fn push_stderr(&mut self, line: String) {
        if !self.stderr_buffer.is_empty() {
            self.stderr_buffer.push('\n');
        }
        self.stderr_buffer.push_str(&line);

        if self.page == UiPage::Stderr && self.stderr_follow {
            self.stderr_scroll = u16::MAX;
        }
    }

    fn stderr_scroll_up(&mut self, lines: u16) {
        self.stderr_follow = false;
        self.stderr_scroll = self.stderr_scroll.saturating_sub(lines);
    }

    fn stderr_scroll_down(&mut self, lines: u16) {
        self.stderr_follow = false;
        self.stderr_scroll = self.stderr_scroll.saturating_add(lines);
    }
}

/// Keys that signal the operator is taking manual control. Pressing any of
/// these disarms follow-mode so the cursor stops snapping back to the latest
/// activity. Page switches (1/2/e), focus toggle (Tab), view toggles (u/s),
/// help (?), and the follow toggle (f) itself are deliberately not in this set.
fn is_disabling_nav_key(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::Char('j')
            | KeyCode::Char('k')
            | KeyCode::Char('h')
            | KeyCode::Char('l')
            | KeyCode::Char(' ')
            | KeyCode::Char('g')
            | KeyCode::Char('G')
            | KeyCode::Char('n')
            | KeyCode::Char('N')
            | KeyCode::Char('/')
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End,
    )
}

// --------------------------------------------------------------------------
// Drawing
// --------------------------------------------------------------------------

fn draw_ui(frame: &mut ratatui::Frame, app: &mut TuiApp, outcome: Option<&Result<(), TuiError>>) {
    // The pane above every page: the box, while the run asks for the
    // password `sudo` wants, since the keys go to it. Else what a cancel
    // does, while the screen asks before it sends one. Else why an apply held to a change set
    // stopped, what the run asks about, why a cancel was not sent, or what
    // a preview found, once its change set is in. All but the last may
    // take half of the screen, since the run ended or waits on them, and
    // the last a third. A cancel that was not sent stands below the run's
    // ask, whose pane says what a yes approves.
    let view = &app.app_view;
    let inner_width = frame.area().width.saturating_sub(2);
    let half = usize::from(frame.area().height / 2);
    let total = view.resource_epochs_total();
    let not_sent = match &app.cancel {
        Cancel::NotSent(why) if app.offers_cancel() || app.ctrl_c_stops() => Some(why),
        _ => None,
    };
    let stop = Stop::of(view.ending.as_ref());
    // An ask's pane opens with the time the ask has left, so that line
    // is never the one a long ask is cut of.
    let left = app.ask_left().map(gives_up_line);
    let under_the_time_left = |mut text: Text<'static>| {
        text.lines.splice(0..0, left.clone());
        text
    };
    let sudo_box = app.sudo_box.as_ref();
    let sudo_box = sudo_box.map(|sudo_box| sudo_box.text(app.asks_to_apply));
    let pane = match (stop, app.pending_epoch.as_ref(), not_sent) {
        _ if sudo_box.is_some() => {
            sudo_box.map(|text| (SUDO_BOX_TITLE, under_the_time_left(text), half))
        }
        _ if app.asks_to_cancel() => Some(("tell this run to stop?", cancel_text(), half)),
        (Some(stop), _, _) => {
            let text = stop.text(total, inner_width, half.saturating_sub(2));
            Some((stop.title(), text, half))
        }
        (None, Some((epoch, _, summary)), _) => {
            let most = half.saturating_sub(2 + usize::from(left.is_some()));
            let text = ask_text(*epoch, summary, total, inner_width, most);
            Some((ask_title(summary), under_the_time_left(text), half))
        }
        (None, None, Some(why)) => Some((CANCEL_NOT_SENT, Text::from(why.clone()), half)),
        (None, None, None) => None,
    };
    let of_a_preview = view.change_set.as_ref().filter(|_| pane.is_none());
    let of_a_preview = of_a_preview.map(|change_set| {
        let differing = app.tree.differing.as_ref();
        let since = differing.map(|differing| (&differing.differs, differing.whole));
        NamesRemovals {
            count: change_set.removals().len(),
            naming: Box::new(move |most| change_set_text(change_set, view, most)),
            under: since
                .into_iter()
                .flat_map(|(differs, whole)| since_approved(differs, whole))
                .map(|(name, value)| field_line(name, &value))
                .collect(),
        }
    });
    // Below it, once the run is over, what it leaves owed: a stop's pane
    // may stand above it, as for a run that stopped in a later epoch than
    // the change that owes a handler. It may take a quarter of the screen.
    let quarter = usize::from(frame.area().height / 4);
    let owed = left_owed(app).map(|owed| {
        let text = owed_text(owed, inner_width, quarter.saturating_sub(2));
        (LEFT_OWED, text, quarter)
    });
    // Above both, from the run's word of it to its end and after: the
    // plan file its set names, where that is another than its own.
    // The same pane holds what the set holds that the plan stopped
    // naming, a line for each lot, under that, and then a line for what
    // came of each removal.
    let another = view.set_names_another_plan.as_ref();
    let unnamed = view.set_holds_unnamed.as_ref();
    let of_the_set = NamesRemovals {
        count: unnamed.map_or(0, |unnamed| unnamed.removing.len()),
        naming: Box::new(move |most| {
            let another = another.map(lusid_apply_stdio::AnotherPlan::words);
            let unnamed = unnamed.map(|unnamed| unnamed.words_naming(most));
            let lines = another.into_iter().chain(unnamed.into_iter().flatten());
            lines.map(Line::from).collect()
        }),
        // What came of each removal, under what the run was to remove.
        under: view.removals.iter().map(|r| r.words().into()).collect(),
    };
    // Below what is owed, from a package manager's list after on: the
    // packages whose versions the run moved.
    let versions = versions_text(&view.version_lists, inner_width, quarter.saturating_sub(2))
        .map(|text| (VERSIONS_PANE, text, quarter));
    let sized = |(title, text, most): (&'static str, Text<'static>, usize)| {
        let height = wrapped_rows(&text, inner_width) + 2;
        (title, text, height.min(most) as u16)
    };
    let set_text = of_the_set.whole();
    let set_pane = (!set_text.lines.is_empty()).then(|| sized((SET_PANE, set_text, quarter)));
    let third = usize::from(frame.area().height / 3);
    let of_a_change_set = of_a_preview
        .as_ref()
        .map(|names| ("change set", names.whole(), third));
    let pane = pane.or(of_a_change_set).map(sized);
    let owed = owed.map(sized);
    let versions = versions.map(sized);
    let height_of = |pane: &Option<(_, _, u16)>| pane.as_ref().map_or(0, |(_, _, height)| *height);
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints(
            [
                Constraint::Length(1),                    // header strip
                Constraint::Length(1),                    // tab strip
                Constraint::Length(height_of(&set_pane)), // what the run read of its set
                Constraint::Length(height_of(&pane)), // a stop, an ask, or a preview's change set
                Constraint::Length(height_of(&owed)), // what the run leaves owed
                Constraint::Length(height_of(&versions)), // the versions the run moved
                Constraint::Min(3),                   // body
                Constraint::Length(1),                // footer hints / filter prompt
            ]
            .as_ref(),
        )
        .split(frame.area());

    draw_header(frame, layout[0], app, outcome);
    draw_tab_strip(frame, layout[1], app);
    for (pane, names, area) in [
        (set_pane, Some(of_the_set), layout[2]),
        (pane, of_a_preview, layout[3]),
        (owed, None, layout[4]),
        (versions, None, layout[5]),
    ] {
        let Some((title, whole, _)) = pane else {
            continue;
        };
        let block = Block::default().borders(Borders::ALL).title(title);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        // Fitted to the rows the pane got, which may be fewer than it asked
        // for: the screen may not hold every pane.
        let cut = names.and_then(|names| names.cut_to(inner.width, inner.height));
        let (text, count) = cut.map_or((whole, None), |(text, count)| (text, Some(count)));
        let [text_area, count_area] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(count.iter().len() as u16),
        ])
        .areas(inner);
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), text_area);
        if let Some(count) = count {
            frame.render_widget(count, count_area);
        }
    }
    let body = layout[6];
    match app.page {
        UiPage::Tree => draw_tree_page(frame, body, app),
        UiPage::Epochs => draw_epochs_page(frame, body, app),
        UiPage::Stderr => draw_stderr_page(frame, body, app),
    }
    draw_footer(frame, layout[7], app);
    if app.show_help {
        draw_help_overlay(frame, body, app);
    }
}

/// What a pane above the pages holds, where it names the things an apply
/// removes. A yes approves each, and no row of the Tree page names one, so
/// the pane says how many it has no rows for.
///
/// It is fitted as it is drawn, to the rows the layout gave its pane, and
/// one line of it may hold every name. [`fit_items`] fits whole lines, to
/// the rows a pane may take at most.
struct NamesRemovals<'a> {
    /// How many things there are to name.
    count: usize,

    /// The pane's lines down to the last name, where it names the first
    /// so many of the things.
    naming: Box<dyn Fn(usize) -> Vec<Line<'static>> + 'a>,

    /// The lines under those, for which a pane that is short of rows for
    /// the names has none.
    under: Vec<Line<'static>>,
}

impl NamesRemovals<'_> {
    /// The pane's text, with every removal named.
    fn whole(&self) -> Text<'static> {
        let mut lines = (self.naming)(self.count);
        lines.extend(self.under.iter().cloned());
        Text::from(lines)
    }

    /// The pane's text and the count of the removals it does not name,
    /// which takes the last of its rows, where the pane is `width` columns
    /// by `height` rows inside and they do not all fit. `None` where they
    /// do. The count is apart from the text, so that a text too long for
    /// the pane is what is cut, and never the count.
    ///
    /// The count says nothing of whether the things are removed yet: the
    /// `set` pane stands in an apply that has removed them too.
    fn cut_to(&self, width: u16, height: u16) -> Option<(Text<'static>, Line<'static>)> {
        let naming = |named: usize| Text::from((self.naming)(named));
        let fits =
            |named: usize, rows: u16| wrapped_rows(&naming(named), width) <= usize::from(rows);
        if self.count == 0 || fits(self.count, height) {
            return None;
        }
        let above = height.saturating_sub(1);
        let named = (1..self.count).take_while(|named| fits(*named, above));
        let named = named.last().unwrap_or(0);
        let rest = self.count - named;
        let count = Line::from(format!("  and {rest} more removal(s) not named here"));
        Some((naming(named), count))
    }
}

/// What a preview found, as the pane above the pages holds it: the digest
/// of its change set, then the counts and that nothing was changed, then
/// what the selection covers where the preview was given one, then the
/// first `most` of the things an apply would remove. The plain log's
/// `[change set]` and `[selection]` lines say the same.
fn change_set_text(change_set: &ChangeSet, view: &AppView, most: usize) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(change_set.digest().to_string()),
        Line::from(format!(
            "{}, and nothing was changed",
            plain::counts(change_set)
        )),
    ];
    if let Some(covers) = plain::change_set_covers(change_set, view) {
        lines.push(field_line("selection", &covers));
    }
    lines.extend(change_set.removals().iter().take(most).map(|removed| {
        let thing = format!("{} ({})", removed.key, plain::paths_of(&removed.paths));
        field_line(&thing, &Found::Removed(removed).words())
    }));
    lines
}

/// What a preview made after an apply stopped differs in from the change
/// set that apply was held to, `differs`, as the lines of the change set's
/// pane, each a name and its value.
///
/// - How many atoms and how many items' handlers differ, and what `d`
///   shows: the Tree page marks each of those rows with what was approved
///   for it, and shows them alone unless `whole`.
/// - The atoms the approved change set alone answers for, and the items
///   whose handlers fire in it alone. The fresh preview's tree may not
///   hold them, so they are named here: the first eight, then a count.
/// - The things whose removal differs, which no tree holds: those the
///   approved change set alone removes, and those this one removes that
///   were not approved so.
fn since_approved(differs: &ChangeSetDiff, whole: bool) -> Vec<(&'static str, String)> {
    let found = if differs.is_empty() {
        "no answer, no handler and no removal differs".to_string()
    } else {
        let removals = match differs.removals.len() {
            0 => String::new(),
            n => format!(", and so do {n} removal(s)"),
        };
        format!(
            "{} atom(s) and the handlers of {} item(s) differ{removals}",
            differs.atoms.len(),
            differs.handlers.len()
        )
    };
    let shows = if whole {
        "what differs alone"
    } else {
        "the whole preview"
    };
    let mut lines = vec![(
        "since the approved one",
        format!("{found} · d shows {shows}"),
    )];

    let only_approved = |differs: Differs| differs == Differs::OnlyFirst;
    let atoms = differs.atoms.iter();
    let atoms = atoms.filter(|atom| only_approved(atom.differs));
    if let Some(named) = named(atoms.map(|atom| atom.atom.to_string())) {
        lines.push(("approved, and not covered now", named));
    }
    let handlers = differs.handlers.iter();
    let handlers = handlers.filter(|handler| only_approved(handler.differs));
    if let Some(named) = named(handlers.map(|handler| handler.item.to_string())) {
        lines.push(("approved to fire, and would not now", named));
    }
    let removals = |only_approved: bool| {
        let removals = differs.removals.iter();
        let removals = removals.filter(move |r| (r.differs == Differs::OnlyFirst) == only_approved);
        named(removals.map(|removal| removal.key.to_string()))
    };
    if let Some(named) = removals(true) {
        lines.push(("approved to be removed, and would not be now", named));
    }
    if let Some(named) = removals(false) {
        lines.push(("would be removed, and not approved so", named));
    }
    lines
}

/// `names` as one line: the first eight, then a count of the rest. `None`
/// for no name.
fn named(names: impl Iterator<Item = String>) -> Option<String> {
    const MAX_NAMED: usize = 8;
    let mut names: Vec<String> = names.collect();
    let more = names.len().saturating_sub(MAX_NAMED);
    names.truncate(MAX_NAMED);
    if more > 0 {
        names.push(format!("and {more} more"));
    }
    (!names.is_empty()).then(|| names.join(", "))
}

/// The rows of the Tree page that differ from `approved`, the change set
/// of the apply that stopped, by `differs`, which is the diff of
/// `approved` and the change set `view` holds.
///
/// An atom or an item that the approved change set alone holds has no row
/// here: the pane above the pages names it ([`since_approved`]).
fn differing_rows(view: &AppView, approved: &ChangeSet, differs: ChangeSetDiff) -> Differing {
    let mut was = HashMap::new();
    let mut rows = HashSet::new();
    let resources = view.resources.as_ref();
    let nodes = resources.map_or(&[][..], |resources| &resources.nodes);
    let atoms: HashMap<&AtomKey, Differs> = differs
        .atoms
        .iter()
        .map(|atom| (&atom.atom, atom.differs))
        .collect();
    let handlers: HashMap<&PlanPath, Differs> = differs
        .handlers
        .iter()
        .map(|handler| (&handler.item, handler.differs))
        .collect();
    let parent_of = resources.map(build_parent_of_resources).unwrap_or_default();

    for (index, slot) in nodes.iter().enumerate() {
        let approved = match slot {
            Some(ResourcesNode::Leaf { key, .. }) => match atoms.get(key) {
                Some(Differs::Changed) => approved
                    .answer(key)
                    .map(|answer| format!("approved: {}", Found::Answered(answer).words())),
                Some(Differs::OnlySecond) => Some("not in the approved change set".to_string()),
                Some(Differs::OnlyFirst) | None => None,
            },
            Some(ResourcesNode::Branch { meta, .. }) => {
                match meta.item_path().and_then(|item| handlers.get(item)) {
                    Some(Differs::Changed) => Some("other than approved".to_string()),
                    Some(Differs::OnlySecond) => Some("not approved".to_string()),
                    Some(Differs::OnlyFirst) | None => None,
                }
            }
            None => None,
        };
        let Some(approved) = approved else {
            continue;
        };
        was.insert(index, approved);
        let mut row = Some(index);
        while let Some(index) = row {
            // A branch that is in is in with every branch above it.
            if !rows.insert(index) {
                break;
            }
            row = parent_of.get(&index).copied();
        }
    }
    Differing {
        differs,
        approved: was,
        rows,
        whole: false,
    }
}

/// Why an apply held to a change set stopped short of it, as its final
/// event says: the three endings a fresh preview mends.
#[derive(Debug, Clone, Copy)]
enum Stop<'a> {
    /// The worker refused the change set before any probe, for the reason
    /// its message gives: the plan is no longer the one that was
    /// previewed, or the change set does not read.
    Refused { reason: &'a str },

    /// The epoch is not as approved, in each of `differences`. Where
    /// each is of a removal, it is the run's removals that are not, ahead
    /// of the first epoch.
    NotAsApproved {
        resource_epoch: usize,
        differences: &'a [Unapproved],
    },

    /// The epoch holds a change the preview could not know, and nobody
    /// was there to answer the ask about it.
    NeedsApproval {
        resource_epoch: usize,
        differences: &'a [Unapproved],
    },
}

impl<'a> Stop<'a> {
    /// The stop `ending` tells of. `None` for a run that goes on, and for
    /// one that ended any other way.
    fn of(ending: Option<&'a RunEnding>) -> Option<Self> {
        match ending? {
            RunEnding::Failed { error } => match &error.kind {
                RunErrorKind::ChangeSet => Some(Stop::Refused {
                    reason: &error.message,
                }),
                RunErrorKind::NotAsApproved {
                    resource_epoch,
                    differences,
                } => Some(Stop::NotAsApproved {
                    resource_epoch: *resource_epoch,
                    differences,
                }),
                _ => None,
            },
            RunEnding::NeedsApproval {
                resource_epoch,
                ask: EpochAsk::Unknown,
                differences,
            } => Some(Stop::NeedsApproval {
                resource_epoch: *resource_epoch,
                differences,
            }),
            // An epoch's own ask that nobody answered is of an apply held
            // to no change set, which no fresh preview mends, and so is
            // the removals'. Neither does one mend a password nobody
            // gave.
            RunEnding::NeedsApproval {
                ask: EpochAsk::Epoch | EpochAsk::Sudo | EpochAsk::Removals,
                ..
            }
            | RunEnding::Succeeded { .. }
            | RunEnding::Aborted { .. } => None,
        }
    }

    /// The title of the pane that says why.
    fn title(&self) -> &'static str {
        match self {
            Stop::Refused { .. } => "change set refused",
            Stop::NotAsApproved { .. } => "not as approved",
            Stop::NeedsApproval { .. } => "needs approval",
        }
    }

    /// Why the run stopped, as the pane above the pages holds it. `total`
    /// is how many resource epochs the plan has. The pane is `width`
    /// columns wide inside, and at most `most` rows tall.
    ///
    /// A refusal is the worker's reason, whole. The other two name the
    /// epoch, then each difference, with its mark where it has one, and
    /// under an upgrade's each package that is not as approved, with the
    /// versions found and the versions approved. An upgrade's
    /// difference stands after every other. Where they do not all fit
    /// the pane, it names as many as fit and counts the rest,
    /// differences and packages alike, so that it never drops one
    /// unsaid. A stop at the run's removals names no epoch: they are
    /// ahead of the first.
    ///
    /// A difference of no prediction says what that means: nothing the
    /// run did before it probed the atom can have caused it, so the
    /// machine or the plan has changed since the preview. The pane says no
    /// more of a cause. What else the worker's message says of one, as
    /// that an item gained an `on_change`, is on the header's line, and
    /// whole in the worker's log, on the Stderr page.
    fn text(&self, total: Option<usize>, width: u16, most: usize) -> Text<'static> {
        let (resource_epoch, what, differences) = match self {
            Stop::Refused { reason } => return Text::from((*reason).to_owned()),
            Stop::NotAsApproved {
                resource_epoch,
                differences,
            } => (resource_epoch, "is not as approved", differences),
            Stop::NeedsApproval {
                resource_epoch,
                differences,
            } => (resource_epoch, "needs approval", differences),
        };
        let of_removals =
            !differences.is_empty() && differences.iter().all(|d| d.difference.of_a_removal());
        let head = Line::from(match of_removals {
            true => format!("what the run would remove {what}, and nothing was removed:"),
            false => format!(
                "epoch {} of {} {what}, and no operation of it was run:",
                resource_epoch + 1,
                of_total(total),
            ),
        });
        let ordered = Unapproved::upgrades_last(differences);
        let named = ordered.into_iter().flat_map(|unapproved| {
            let mut named = vec![bullet_line(&unapproved.head())];
            if unapproved.difference.predicted() == Some(false) {
                named.push(status_line(
                    "      no prediction: the machine or the plan has changed since the preview",
                ));
            }
            // An upgrade's packages are each an item under it, so that
            // as many as fit are named and the rest counted.
            let packages = unapproved.packages().iter();
            let packages = packages.map(|package| vec![Line::from(format!("      {package}"))]);
            std::iter::once(named).chain(packages)
        });
        fit_items(head, named.collect(), 0, width, most)
    }
}

/// How many resource epochs the plan has, or `?` before the stream says.
fn of_total(total: Option<usize>) -> String {
    total.map_or_else(|| "?".to_string(), |total| total.to_string())
}

/// `head`, then as many of `items` as fit a pane `width` columns wide
/// inside and at most `most` rows tall, each item one or more lines, then
/// a count of the rest and of `more`, which were never items. So the pane
/// never drops one unsaid.
fn fit_items(
    head: Line<'static>,
    items: Vec<Vec<Line<'static>>>,
    more: usize,
    width: u16,
    most: usize,
) -> Text<'static> {
    let mut lines = vec![head];
    let mut rows = wrapped_rows(&Text::from(lines.clone()), width);
    let mut unnamed = items.len() + more;
    for item in items {
        // A row is kept for the count of the rest, under every item but
        // the last.
        let count = usize::from(unnamed > 1);
        rows += wrapped_rows(&Text::from(item.clone()), width);
        if rows + count > most {
            break;
        }
        lines.extend(item);
        unnamed -= 1;
    }
    if unnamed > 0 {
        lines.push(Line::from(format!("  and {unnamed} more")));
    }
    Text::from(lines)
}

/// The items whose handlers the run leaves owed, read from the fold alone
/// ([`AppView::owed`]), once the run is over: it ended, or its stream
/// ended with no final event and its worker was seen to end. `None` while
/// the run goes on, for one whose session closed with no word of its
/// worker's end, and for one that leaves nothing owed.
fn left_owed(app: &TuiApp) -> Option<&[PlanPath]> {
    let view = &app.app_view;
    let cut_short = app.stream_ended && app.child_exited && !app.end_not_reported;
    let over = view.ending.is_some() || cut_short;
    (over && !view.owed.is_empty()).then_some(view.owed.as_slice())
}

/// What a run leaves owed, as the pane below the one of a stop holds it:
/// each item by its path, as many as fit a pane `width` columns wide
/// inside and at most `most` rows tall, then a count of the rest. The
/// plain log's `[left owed]` line names the same.
fn owed_text(owed: &[PlanPath], width: u16, most: usize) -> Text<'static> {
    let head = Line::from("the run leaves the on_change of these items owed:");
    let items = owed.iter().map(|item| vec![bullet_line(&item.to_string())]);
    fit_items(head, items.collect(), 0, width, most)
}

/// What the run's version lists say, as the pane below what is owed
/// holds it: for each package manager whose list after is folded, how
/// many packages it holds, then each package whose version the run
/// moved, as many as fit a pane `width` columns wide inside and at most
/// `most` rows tall, then a count of the rest. Never a whole list. The
/// plain log's `[versions]` lines name every one. `None` until a
/// manager's list after is folded.
fn versions_text(
    lists: &BTreeMap<PackageManager, VersionLists>,
    width: u16,
    most: usize,
) -> Option<Text<'static>> {
    let ended: Vec<_> = lists
        .iter()
        .filter(|(_, lists)| !matches!(lists, VersionLists::Before(_)))
        .collect();
    // Each manager takes its share of the pane's rows.
    let most = most / ended.len().max(1);
    let lines: Vec<Line<'static>> = ended
        .into_iter()
        .flat_map(|(manager, lists)| {
            let head = lists.head(*manager);
            let moved = lists.moved().iter();
            let items = moved.map(|moved| vec![bullet_line(&moved.words())]);
            fit_items(Line::from(head), items.collect(), 0, width, most).lines
        })
        .collect();
    (!lines.is_empty()).then(|| Text::from(lines))
}

/// What a yes to the ask before a cancel does, as the pane above the pages
/// holds it: a cancel is not undone, so the screen says first what it
/// leaves behind. Every apply on a machine that is booted fires what the
/// apply before it left owed, but one held to a change set that does not
/// hold it, so the last line names no flag. `lusid runs` reads no build's record, so no screen that
/// cancels is one of a build, which no later run mends.
fn cancel_text() -> Text<'static> {
    Text::from(vec![
        Line::from(
            "a yes tells the run to stop: what it has out runs to its end, it starts nothing \
             more, and it ends as aborted",
        ),
        bullet_line("what it changed stays changed: epochs applied stay applied"),
        bullet_line(
            "a handler that a change already made would have fired may be left owed: the next \
             apply fires it",
        ),
    ])
}

/// The title of the pane that shows what the run asks about.
fn ask_title(summary: &EpochSummary) -> &'static str {
    match summary.ask {
        // No summary holds the password's ask: it is no epoch's.
        EpochAsk::Epoch | EpochAsk::Sudo => "apply this epoch?",
        EpochAsk::Unknown => "a change the preview could not know",
        EpochAsk::Removals => "remove what the description stopped naming?",
    }
}

/// What the run asks about, as the pane above the pages holds it, at
/// most `most` rows `width` columns wide: what a yes approves, then each
/// change by its atom's key, then each handler by its item's path, with
/// its operations and the atoms that fire it.
///
/// An unknown's ask says first that the run is held to an approved change
/// set, and that the rest of `epoch` is as approved.
fn ask_text(
    epoch: usize,
    summary: &EpochSummary,
    total: Option<usize>,
    width: u16,
    most: usize,
) -> Text<'static> {
    let total = of_total(total);
    let head = match summary.ask {
        EpochAsk::Epoch | EpochAsk::Sudo => {
            format!("epoch {} of {total}: a yes applies", epoch + 1)
        }
        // Of no epoch: the removals are made before the first.
        EpochAsk::Removals => "before the first epoch: lusid made each of these, and the \
                               description stopped naming it. A yes removes"
            .to_owned(),
        EpochAsk::Unknown => format!(
            "held to an approved change set: the rest of epoch {} of {total} is as approved, \
             and a yes applies what the preview could not know",
            epoch + 1
        ),
    };
    let changes = summary.change_labels.iter().map(|label| {
        let kind = plain::kind_of_change(label.kind);
        vec![bullet_line(&format!(
            "{}: {kind}: {}",
            label.atom, label.summary
        ))]
    });
    let handlers = summary.handlers.iter().map(|handler| {
        let atoms: Vec<String> = handler.atoms.iter().map(ToString::to_string).collect();
        // A handler the run carried in fires whether or not an atom of
        // its item changes now, so its line names the run that left it
        // owed, and no change.
        let on = match (&handler.owed, atoms.is_empty()) {
            (Some(run), _) => format!(", left owed by the run {run}"),
            (None, true) => String::new(),
            (None, false) => format!(", on a change of {}", atoms.join(", ")),
        };
        vec![bullet_line(&format!(
            "{} fires: {}{on}{}",
            handler.item,
            plain::operations_of(handler),
            plain::left_offline_of(handler)
        ))]
    });
    let items = changes.chain(handlers).collect();
    fit_items(
        Line::from(head),
        items,
        summary.truncated_count,
        width,
        most,
    )
}

/// Whether `change_set` holds nothing to change: no atom would change,
/// none is unknown, which may turn out to be a change, none has a probe
/// that failed, which says nothing of its atom, no handler would fire and
/// nothing would be removed. With no change, a handler that
/// would fire is one the apply before left owed, and an apply of the
/// change set fires it.
fn nothing_to_change(change_set: &ChangeSet) -> bool {
    change_set.count_changes() == 0
        && change_set.count_unknown() == 0
        && change_set.count_failed() == 0
        && change_set.handlers().is_empty()
        && change_set.removals().is_empty()
}

/// What became of the preview `lusid apply` shows before it applies.
#[derive(Debug)]
enum Previewed {
    /// The operator said yes to this change set, which the screen showed.
    Approved(ChangeSet),

    /// The preview found nothing to change, so the screen asked nothing.
    NothingToChange,

    /// The operator said no, or left the screen before a yes: while the
    /// preview ran, at the ask, or after a preview that did not succeed.
    NotApproved,
}

/// What a run says of one atom beside how far it has taken it: what a
/// preview found for it, or that the run leaves it out. Or what a preview
/// found for a thing the plan stopped naming, which is of no atom.
#[derive(Debug, Clone, Copy)]
enum Found<'a> {
    /// A preview's change set holds an answer for the atom.
    Answered(&'a AtomAnswer),

    /// A preview's change set holds the removal of the thing: lusid made
    /// it, the plan stopped naming it, and it is there. It has no row of
    /// the Tree page, and stands in the change set's pane.
    Removed(&'a RemovedChange),

    /// The run covers a part of the plan that does not hold the atom, so
    /// the atom is not probed. A preview and an apply both say so as they
    /// open, and the fold marks the atom. It holds the side the atom is
    /// left to, where the run was told a side and the atom is of the
    /// other, and `None` where the run's selection left it out.
    LeftOut(Option<Side>),
}

impl<'a> Found<'a> {
    /// What the run says of the atom `key` names, whose leaf the fold
    /// holds as `state`: that it is left out, where the fold marks it so,
    /// and else what `change_set` answers for it. `None` for an atom the
    /// run covers with no change set: in every run but a preview, and in
    /// a preview until its change set comes.
    fn of(state: &LeafState, change_set: Option<&'a ChangeSet>, key: &AtomKey) -> Option<Self> {
        if let LeafState::LeftOut { to, .. } = state {
            return Some(Found::LeftOut(*to));
        }
        change_set?.answer(key).map(Found::Answered)
    }

    /// The finding in words, for the atom's row and its detail. A change
    /// is marked as its `[would change]` line of the plain log marks it:
    /// with its kind, and with `follows a change` where it is a
    /// prediction. An atom of which an apply would leave something says
    /// so, whatever its answer.
    fn words(self) -> String {
        let answer = match self {
            Found::Answered(answer) => answer,
            Found::Removed(removed) => {
                let kind = plain::kind_of_change(removed.kind);
                return format!("would be removed, as lusid made it: {kind}");
            }
            Found::LeftOut(None) => return "left out".to_string(),
            Found::LeftOut(Some(side)) => return format!("left to {}", side.words()),
        };
        let mut words = match &answer.answer {
            Answer::NoChange {} => "would not change".to_string(),
            Answer::Change { kind, .. } => {
                let follows = if answer.follows_a_change {
                    ", follows a change"
                } else {
                    ""
                };
                format!("would change: {}{follows}", plain::kind_of_change(*kind))
            }
            Answer::Unknown { waits_on } => {
                format!("unknown{}", plain::waits_on_words(waits_on))
            }
            Answer::Failed { error } => {
                // A row is one line: the detail holds the whole message.
                let first = error.lines().next().unwrap_or_default();
                format!("probe failed: {first}")
            }
        };
        if answer.pulled_in {
            words.push_str(", pulled in");
        }
        // What an apply would leave of the atom, as its `[would leave]`
        // line of the plain log says it.
        if let Some(left) = &answer.left_offline {
            words.push_str(&format!(", left {left}"));
        }
        words
    }
}

/// The handlers of the plan item `meta` is of, as `change_set` says they
/// would fire. `None` where they would not, and with no change set.
fn fired_of<'a>(change_set: Option<&'a ChangeSet>, meta: &PlanMeta) -> Option<&'a FiredHandler> {
    let item = meta.item_path()?;
    let handlers = change_set?.handlers();
    handlers.iter().find(|fired| &fired.item == item)
}

/// One-line tab strip showing the three pages with their selector key. The
/// active tab is bold + cyan + underlined; inactives are dimmed. Compact form
/// (drops the labels) kicks in below 60 cols so the strip stays on one row on
/// narrow terminals.
fn draw_tab_strip(frame: &mut Frame, area: Rect, app: &TuiApp) {
    let compact = area.width < 60;
    let tabs: [(UiPage, &str, &str); 3] = [
        (UiPage::Tree, "[1 Tree]", "[1]"),
        (UiPage::Epochs, "[2 Epochs]", "[2]"),
        (UiPage::Stderr, "[e Stderr]", "[e]"),
    ];
    let mut spans: Vec<Span> = Vec::new();
    for (i, (page, full, short)) in tabs.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        let label = if compact { *short } else { *full };
        let style = if *page == app.page {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::UNDERLINED)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        spans.push(Span::styled(label.to_string(), style));
    }
    let widget = Paragraph::new(Line::from(spans)).alignment(Alignment::Left);
    frame.render_widget(widget, area);
}

fn draw_header(
    frame: &mut ratatui::Frame,
    area: Rect,
    app: &TuiApp,
    outcome: Option<&Result<(), TuiError>>,
) {
    let (status, status_style) = status_summary(app, outcome);
    let mut spans: Vec<Span> = vec![
        Span::styled(
            "lusid",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" · "),
        Span::raw(app.subcommand.clone()),
        Span::raw(" · "),
        Span::raw(epoch_label(
            &app.app_view,
            app.pending_epoch.as_ref(),
            app.last_named_epoch,
        )),
        Span::raw(" · "),
        Span::styled(status, status_style),
    ];
    if let Some(at) = &app.ended_at {
        spans.push(Span::raw(format!(" · ended {at}")));
    }
    // Change-count indicator surfaces both the count and the n/N walk
    // binding. Suppressed below 80 cols so the strip stays single-line on
    // narrow terminals, and suppressed at zero so a no-change apply doesn't
    // leak the suffix.
    let changed = app.app_view.changed_count();
    if changed > 0 && area.width >= 80 {
        spans.push(Span::raw(" · "));
        spans.push(Span::styled(
            format!("~{changed} changes (n/N walk)"),
            Style::default().fg(Color::Yellow),
        ));
    }
    if app.follow {
        spans.push(Span::raw(" · "));
        spans.push(Span::styled(
            "[follow]",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let widget = Paragraph::new(Line::from(spans)).alignment(Alignment::Left);
    frame.render_widget(widget, area);
}

/// 1-based "epoch K/N" indicator. `?/?` until `PipelineInfo` arrives so the
/// strip doesn't bake a `0/?` placeholder into the operator's first frame.
/// While `pending_epoch` is set, `K` is the epoch the operator is being
/// asked to confirm (the one about to run); during apply, `K` is the resource
/// epoch the most recently emitted op epoch belongs to (both phases report
/// the same K). After the final event, `K = N` for a run that succeeded, and
/// the epoch it stopped at for one that was aborted or needs approval. A
/// failed run is labeled with `last_named_epoch`, the epoch it failed in
/// ([`TuiApp::epoch_named`]), and one that failed before the stream named
/// an epoch stays where it was.
fn epoch_label(
    view: &AppView,
    pending_epoch: Option<&(usize, AskToken, EpochSummary)>,
    last_named_epoch: Option<usize>,
) -> String {
    let Some(total) = view.resource_epochs_total() else {
        return "epoch ?/?".to_string();
    };
    let current = if let Some(RunEnding::Succeeded { .. }) = view.ending {
        total
    } else if let (Some(RunEnding::Failed { .. }), Some(epoch)) = (&view.ending, last_named_epoch) {
        epoch + 1
    } else if let Some(
        RunEnding::Aborted { resource_epoch, .. } | RunEnding::NeedsApproval { resource_epoch, .. },
    ) = &view.ending
    {
        resource_epoch + 1
    } else if let Some((pending_epoch, _, _)) = pending_epoch {
        pending_epoch + 1
    } else if let Some(last) = view.operation_epoch_meta.last() {
        last.resource_epoch + 1
    } else {
        0
    };
    format!("epoch {current}/{total}")
}

/// The header's status: how the run ended, or how far it has come. `outcome`
/// is the worker process's own, `None` until it has exited.
///
/// The final event comes first. A run that failed, was aborted or needs
/// approval has a worker that exits non-zero, which adds nothing to the
/// ending it sent.
/// With no such ending, a session that closed with no word of the worker's
/// end says that how the run goes is not known here, and a process that
/// ended badly is the status. A stream that ended with no final event is a
/// failed run once its worker was seen to end, and is said to have ended
/// until then.
fn status_summary(app: &TuiApp, outcome: Option<&Result<(), TuiError>>) -> (String, Style) {
    let failed = Style::default().fg(Color::Red).add_modifier(Modifier::BOLD);
    let view = &app.app_view;
    match &view.ending {
        Some(RunEnding::Failed { error }) => {
            // The header is one line, and the whole message is on the
            // Stderr page, in the worker's own log.
            let message = error.message.lines().next().unwrap_or_default();
            let kind = kind_word(&error.kind);
            return (
                format!("failed ({kind}): {}", placed(&error.kind, message)),
                failed,
            );
        }
        // The password's ask is no epoch's: it comes before the first.
        Some(RunEnding::Aborted {
            at: AbortedAt::SudoAsk,
            ..
        }) => {
            return (
                "aborted at the ask for the sudo password".to_owned(),
                Style::default().fg(Color::Yellow),
            );
        }
        Some(RunEnding::NeedsApproval {
            ask: EpochAsk::Sudo,
            ..
        }) => {
            return (
                "needs the sudo password, and nobody gave it".to_owned(),
                Style::default().fg(Color::Yellow),
            );
        }
        // Neither are the removals: they come before the first too.
        Some(RunEnding::Aborted {
            at: AbortedAt::Removals,
            ..
        }) => {
            return (
                "aborted in its removals, before the first epoch".to_owned(),
                Style::default().fg(Color::Yellow),
            );
        }
        Some(RunEnding::NeedsApproval {
            ask: EpochAsk::Removals,
            ..
        }) => {
            return (
                "needs approval of its removals, and nothing was removed".to_owned(),
                Style::default().fg(Color::Yellow),
            );
        }
        Some(RunEnding::Aborted { resource_epoch, .. }) => {
            return (
                format!("aborted at epoch {}", resource_epoch + 1),
                Style::default().fg(Color::Yellow),
            );
        }
        // This UI answers the asks of a run it started, so such a run
        // ends this way only once its screen was left. The ending is shown
        // all the same, for a stream that holds it.
        Some(RunEnding::NeedsApproval { resource_epoch, .. }) => {
            return (
                format!("needs approval at epoch {}", resource_epoch + 1),
                Style::default().fg(Color::Yellow),
            );
        }
        Some(RunEnding::Succeeded { .. }) | None => {}
    }
    if view.ending.is_none() && outcome.is_some_and(end_not_reported) {
        return (
            SESSION_CLOSED.to_string(),
            Style::default().fg(Color::Yellow),
        );
    }
    if let Some(Err(err)) = outcome {
        return (format!("process error: {err}"), failed);
    }
    if view.ending.is_some() {
        if let Some(change_set) = &view.change_set {
            // A preview that found a change holds a changed leaf, as an
            // apply that made one does, and it made none: the header says
            // what it found.
            let changes = change_set.count_changes();
            let unknown = match change_set.count_unknown() {
                0 => String::new(),
                n => format!(", {n} unknown"),
            };
            // A handler left owed fires whether or not an atom changes,
            // so an apply of a preview that holds one has something to do.
            let owed = match plain::owed_handlers(change_set) {
                0 => String::new(),
                n => format!(", {n} handler(s) owed"),
            };
            let removed = match change_set.removals().len() {
                0 => String::new(),
                n => format!(", {n} to remove"),
            };
            let color = if nothing_to_change(change_set) {
                Color::Green
            } else {
                Color::Yellow
            };
            (
                format!(
                    "preview ended: {changes} of {} atom(s) would change{unknown}{owed}{removed}",
                    change_set.answers().len()
                ),
                Style::default().fg(color),
            )
        } else if is_preview(view) {
            // A preview that succeeds sends its change set, so a stream
            // that ends so with none says nothing of what was found. The
            // header names the fault, and never reads as a success.
            (
                "preview ended, and its stream lacks the change set".to_string(),
                failed,
            )
        } else if !view.had_changes && view.is_parse() {
            // A parse probes nothing, so it cannot say that nothing
            // would change.
            ("plan read".to_string(), Style::default().fg(Color::Green))
        } else if !view.had_changes {
            ("no changes".to_string(), Style::default().fg(Color::Green))
        } else if app.child_exited {
            ("complete".to_string(), Style::default().fg(Color::Green))
        } else {
            (
                "complete (waiting for process)".to_string(),
                Style::default().fg(Color::Yellow),
            )
        }
    } else if app.stream_ended && !app.child_exited {
        // How the stream ended says nothing yet: a worker that ends with
        // no word of its end is a session that closed, and says nothing
        // of the run.
        (STREAM_ENDED.to_string(), Style::default().fg(Color::Yellow))
    } else if app.stream_ended && app.came_back {
        (
            plain::NOT_ENDED_LINE.to_string(),
            Style::default().fg(Color::Yellow),
        )
    } else if app.stream_ended {
        (format!("failed: {}", StreamError::NoFinalEvent), failed)
    } else if let Some(by) = view.told_to_stop {
        // The run has not ended, or an arm above would say how. It may
        // yet end another way than aborted, where it had nothing more to
        // start.
        (
            format!("stopping: told to stop by {}", by.words()),
            Style::default().fg(Color::Yellow),
        )
    } else if app.sudo_box.is_some() {
        (
            "awaiting the sudo password".to_string(),
            Style::default().fg(Color::Yellow),
        )
    } else if let Some((_, _, summary)) = &app.pending_epoch {
        let status = match summary.ask {
            EpochAsk::Epoch | EpochAsk::Sudo => "awaiting confirm",
            EpochAsk::Unknown => "awaiting confirm of a change the preview could not know",
            EpochAsk::Removals => "awaiting confirm of the removals",
        };
        (status.to_string(), Style::default().fg(Color::Yellow))
    } else if !view.operations_epochs.is_empty() {
        ("applying".to_string(), Style::default().fg(Color::Blue))
    } else if view.resources.is_some() && is_preview(view) {
        ("previewing".to_string(), Style::default().fg(Color::Blue))
    } else if view.resources.is_some() {
        ("planning".to_string(), Style::default().fg(Color::Yellow))
    } else if view.resource_params.is_some() {
        (
            "expanding resources".to_string(),
            Style::default().fg(Color::Yellow),
        )
    } else {
        (
            "waiting for plan".to_string(),
            Style::default().fg(Color::DarkGray),
        )
    }
}

/// What the header says of a run whose stream was cut by its session's
/// close, with no final event. The run is its worker's, and the close says
/// nothing of it: it may have ended, well or not, while nothing of it came
/// through.
const SESSION_CLOSED: &str = "session closed: how the run goes is not known here";

/// What a page whose content has not come says of a run whose stream its
/// session's close cut, with where to read how the run goes.
const SESSION_CLOSED_PAGE: &str = "The session to the run's machine closed with no word of how \
     its worker ended, so how the run goes is not known here. Leave this screen, and lusid \
     names the command that says.";

/// What the header says once the worker's stream has ended, until the
/// worker is seen to end or its session to close.
const STREAM_ENDED: &str = "stream ended: waiting for the worker's end";

/// The title of the pane that says what a run read of its managed set,
/// as the plain log's `[set]` lines do: that the set names another plan
/// file than the run's own, and what it holds that the plan stopped
/// naming.
const SET_PANE: &str = "set";

/// The title of the pane that names what a run leaves owed, as the plain
/// log's `[left owed]` line does.
const LEFT_OWED: &str = "left owed";

/// The title of the pane that names the packages whose versions a run
/// moved, as the plain log's `[versions]` lines do.
const VERSIONS_PANE: &str = "versions";

/// Whether `outcome` is a worker whose end was not reported: the session to
/// its machine closed with no exit status, as a lost connection does. That
/// says nothing of a run that carries on, so its screen shows no failure.
fn end_not_reported(outcome: &Result<(), TuiError>) -> bool {
    matches!(outcome, Err(TuiError::Worker(WorkerFailure::NoStatus)))
}

/// Whether the run said that it is a preview, which probes every atom and
/// changes nothing.
fn is_preview(view: &AppView) -> bool {
    let started = view.started.as_ref();
    started.is_some_and(|start| start.kind == RunKind::Preview)
}

fn draw_footer(frame: &mut ratatui::Frame, area: Rect, app: &TuiApp) {
    let line = if app.edits_filter() {
        Line::from(vec![
            Span::styled("/", Style::default().fg(Color::Yellow)),
            Span::raw(app.tree.filter.clone()),
            Span::styled(
                "  (Enter to apply, Esc to clear)",
                Style::default().fg(Color::DarkGray),
            ),
        ])
    } else if app.sudo_box.is_some() {
        // The pane above the page holds the box.
        Line::from(vec![
            Span::styled("The sudo password · ", Style::default().fg(Color::Yellow)),
            Span::styled(
                "↵ give it",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ", Style::default()),
            Span::styled(
                "Esc abort the run",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if app.ctrl_c_stops() {
                    "  Ctrl-C stop the run · a letter is typed"
                } else {
                    "  Ctrl-C leave · a letter is typed"
                },
                Style::default().fg(Color::DarkGray),
            ),
        ])
    } else if app.asks_to_cancel() {
        // The pane above the page says what a cancel leaves behind.
        ask_line("Tell this run to stop?", "stop it", "let it run")
    } else if app.asked().is_some() {
        // The change set's pane, above the page, holds what the yes
        // approves: the digest, the counts and each removal.
        ask_line("Apply this change set?", "apply", "abort")
    } else if app.offered() {
        // The pane above the page says why the run stopped.
        ask_line("Preview again?", "preview", "leave")
    } else if let Some((epoch, _, summary)) = app.pending_epoch.as_ref() {
        let total = app
            .app_view
            .resource_epochs_total()
            .map(|n| n.to_string())
            .unwrap_or_else(|| "?".into());
        let head = format!(
            "Epoch {}/{total} · {} atoms, {} handlers",
            epoch + 1,
            summary.atoms_changed,
            summary.handlers.len(),
        );
        ask_line(&head, "apply", "abort")
    } else if let Some(toast) = match app.page {
        UiPage::Tree => app.tree.toast.as_ref(),
        UiPage::Epochs => app.epochs.toast.as_ref(),
        UiPage::Stderr => None,
    } {
        Line::from(Span::styled(
            toast.clone(),
            Style::default().fg(Color::Yellow),
        ))
    } else {
        let hint = footer_hint(app);
        Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray)))
    };
    let widget = Paragraph::new(line).alignment(Alignment::Left);
    frame.render_widget(widget, area);
}

/// The footer while the screen asks: `question`, then what Enter or `y`
/// does, `yes`, and what Esc does, `no`.
fn ask_line(question: &str, yes: &str, no: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{question} · "), Style::default().fg(Color::Yellow)),
        Span::styled(
            format!("↵/y {yes}"),
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ", Style::default()),
        Span::styled(
            format!("Esc {no}"),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ? help", Style::default().fg(Color::DarkGray)),
    ])
}

/// The footer's hint, while the screen asks nothing. For a run in flight
/// it opens with what leaving does and, where the screen can tell the run
/// to stop, with the key that does or that the run was told: what a narrow
/// terminal cuts is then the keys the help lists too.
fn footer_hint(app: &TuiApp) -> String {
    let pages = "1/2/e pages · Tab focus · f follow";
    if app.nothing_to_apply() {
        return format!("Nothing to apply · {pages} · ? help · q quit");
    }
    if !app.leaves_a_run_in_flight() {
        return format!("{pages} · ? help · q quit");
    }
    // The stream's word that the run was told is every screen's, and the
    // screen that sent the cancel says so from when it is written, which
    // is before the run has read it.
    let told = " · told to stop, and stops once what it has out has ended";
    let cancel = match app.cancel {
        _ if app.offers_cancel() => format!(" · {CANCEL_KEY} cancel"),
        _ if app.stopping() => told.to_string(),
        Cancel::Sending => " · sending the cancel".to_string(),
        Cancel::Told => told.to_string(),
        _ => String::new(),
    };
    if app.ends_with_lusid {
        return format!("q quit, which ends the run · ? help · {pages}");
    }
    let stop = if app.ctrl_c_stops() {
        "Ctrl-C stop the run · "
    } else {
        ""
    };
    format!("{stop}q leave, the run goes on{cancel} · ? help · {pages}")
}

/// Render the modal help overlay centred inside the body rect. Anchored to
/// `body` (not the frame) so other top-level layout changes don't move the
/// overlay around the operator's view.
fn draw_help_overlay(frame: &mut Frame, body: Rect, app: &TuiApp) {
    // What `q` does to the run, and the key that cancels only while it
    // would: the help lists no key that does nothing.
    let cancel = format!("{CANCEL_KEY}            cancel the run (asks first)");
    let mut quit = if app.leaves_a_run_in_flight() && app.ends_with_lusid {
        vec!["q / Ctrl-C   quit lusid, which ends the run"]
    } else if app.ctrl_c_stops() {
        vec![
            "Ctrl-C       stop the run: nothing more is started",
            "q            leave: the run goes on",
        ]
    } else if app.leaves_a_run_in_flight() {
        vec!["q / Ctrl-C   leave: the run goes on"]
    } else {
        vec!["q / Ctrl-C   quit lusid"]
    };
    if app.offers_cancel() {
        quit.push(&cancel);
    }
    let groups: &[(&str, &[&str])] = &[
        (
            "Navigation",
            &[
                "j/k or ↓/↑   move",
                "h/l or ←/→   collapse/expand",
                "Space        toggle collapse",
                "gg / G       first / last",
                "n / N        next / prev change",
                "PgUp/PgDn    page up/down",
            ],
        ),
        (
            "View",
            &[
                "Tab          focus tree / detail",
                "/ filter     (Enter apply, Esc clear)",
                "u            show/hide unchanged",
                "s            side-by-side diff (≥140 cols)",
                "f            follow latest activity",
                "d            what differs / whole (after a stop)",
            ],
        ),
        (
            "Pages",
            &[
                "1            Tree",
                "2            Epochs",
                "e            Stderr",
            ],
        ),
        (
            "Confirm",
            &[
                "Enter / y    yes to what the footer asks",
                "Esc          no to it",
            ],
        ),
        ("Quit", &quit),
    ];

    let mut lines: Vec<Line<'static>> = Vec::new();
    for (i, (title, entries)) in groups.iter().enumerate() {
        if i > 0 {
            lines.push(blank_line());
        }
        lines.push(Line::from(Span::styled(
            title.to_string(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )));
        for entry in *entries {
            lines.push(Line::from(Span::raw(format!("  {entry}"))));
        }
    }
    lines.push(blank_line());
    lines.push(Line::from(Span::styled(
        "? or Esc to close",
        Style::default().fg(Color::DarkGray),
    )));

    let content_height = lines.len() as u16;
    let width = 60u16.min(body.width.saturating_sub(4));
    let height = (content_height + 2).min(body.height.saturating_sub(2));
    let x = body.x + body.width.saturating_sub(width) / 2;
    let y = body.y + body.height.saturating_sub(height) / 2;
    let area = Rect {
        x,
        y,
        width,
        height,
    };

    let widget = Paragraph::new(Text::from(lines))
        .block(Block::default().borders(Borders::ALL).title("Help"))
        .wrap(Wrap { trim: false });
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.render_widget(widget, area);
}

// --------------------------------------------------------------------------
// Tree page
// --------------------------------------------------------------------------

fn draw_tree_page(frame: &mut ratatui::Frame, area: Rect, app: &mut TuiApp) {
    if app.app_view.resources.is_none() {
        draw_waiting(frame, area, app, "Waiting for resources tree...");
        return;
    }

    // Lazy-default the selection to the first visible row.
    if app.tree.selected.is_none() {
        let rows = build_visible_rows(&app.app_view, &app.tree);
        app.tree.select(rows.first().map(|r| r.arena_index));
    }

    // Follow-mode: snap selection to the latest probed/changed atom. The
    // detail pane pins to the bottom inside `draw_detail_pane`, which knows
    // the pane height and can clamp the scroll to actual content.
    if app.follow
        && let Some(candidate) = app.last_activity_atom
    {
        let rows = build_visible_rows(&app.app_view, &app.tree);
        if rows.iter().any(|r| r.arena_index == candidate) {
            app.tree.select(Some(candidate));
        } else if let Some(fallback) = rows
            .iter()
            .filter(|r| r.arena_index <= candidate)
            .max_by_key(|r| r.arena_index)
        {
            // Candidate is hidden (collapsed branch, filtered out, etc).
            // Mirror the clamp routine: land on the nearest visible ancestor
            // / preceding row in arena order.
            app.tree.select(Some(fallback.arena_index));
        }
    }

    // Body area spans the full terminal width, so this is the threshold the
    // spec calls out for `(epoch K)` tags. Hidden below 80 cols so labels
    // keep their column budget on narrow terminals.
    let show_epoch_tag = area.width >= 80;

    let layout = if area.width >= 100 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)].as_ref())
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)].as_ref())
            .split(area)
    };

    draw_tree_list(frame, layout[0], app, show_epoch_tag);
    draw_detail_pane(frame, layout[1], app);
}

#[derive(Debug, Clone)]
struct TreeRow {
    arena_index: usize,
    depth: usize,
    is_branch: bool,
    badge: Badge,
    label: String,
    dim: bool,
    /// Latest 0-based resource epoch of any atom the branch, or an item
    /// under it, declares, whether the atom stands under it or under an
    /// earlier item that shares it, when the wire's epoch mapping is known.
    /// Branches only - leaves leave it `None` because the spec reserves the
    /// tag for plan-item rows. Rendered as
    /// `(epoch K)` (1-based) at terminal widths >= 80 cols.
    epoch: Option<usize>,
    /// What the run says of the row beside its badge. For an atom, what a
    /// preview's change set answers for it, or that the run leaves it out,
    /// drawn before the label. For a plan item, the handlers that would
    /// fire, drawn after it. `None` with no change set, but for an atom
    /// the run leaves out, and for an item whose handlers would not fire.
    found: Option<String>,
}

/// Atoms tree root is at arena index 0 by convention (see
/// `lusid_apply_stdio::ResourcesNode`).
const ROOT_ARENA_INDEX: usize = 0;

/// Initial terminal-emulator dimensions for a freshly-created op pane. Both
/// dimensions are resized to fit the actual pane on the first frame; these
/// only matter for bytes that arrive before the first render.
const OP_TERM_INITIAL_ROWS: u16 = 24;
const OP_TERM_INITIAL_COLS: u16 = 100;
/// Scrollback rows retained beyond the visible window. ~200 lines is enough
/// for the tail of a chatty apt-get without unbounded memory growth. The
/// `op_terminals` map grows with the number of distinct ops in an apply and
/// does not evict; budget around 600 KiB per op for sizing decisions.
const OP_TERM_SCROLLBACK: usize = 200;

fn build_visible_rows(view: &AppView, state: &TreePageState) -> Vec<TreeRow> {
    let mut out = Vec::new();
    let Some(resources) = view.resources.as_ref() else {
        return out;
    };
    let filter = if state.filter.is_empty() {
        None
    } else {
        Some(state.filter.as_str())
    };
    // Branch -> latest epoch of an atom it declares. Empty when `PipelineInfo`
    // hasn't arrived yet (no atom_epoch entries); branches then render
    // without an epoch tag.
    let parent_of = build_parent_of_resources(resources);
    let item_branch = build_item_branch_index(resources);
    let latest_epoch_by_branch =
        build_latest_epoch_by_branch(resources, view, &parent_of, &item_branch);
    let badge_by_branch = build_badge_by_branch(resources, &parent_of, &item_branch);
    let ctx = RowWalkCtx {
        resources,
        change_set: view.change_set.as_ref(),
        state,
        filter,
        latest_epoch_by_branch: &latest_epoch_by_branch,
        badge_by_branch: &badge_by_branch,
    };
    walk_for_rows(&ctx, ROOT_ARENA_INDEX, 0, &mut out, &mut HashSet::new());
    out
}

/// Shared inputs threaded through the recursive [`walk_for_rows`]. Kept as
/// a borrowed bundle so each recursive call only mutates `out` / `visited`.
struct RowWalkCtx<'a> {
    resources: &'a lusid_apply_stdio::ResourcesTree,
    change_set: Option<&'a ChangeSet>,
    state: &'a TreePageState,
    filter: Option<&'a str>,
    latest_epoch_by_branch: &'a HashMap<usize, usize>,
    badge_by_branch: &'a HashMap<usize, Badge>,
}

fn walk_for_rows(
    ctx: &RowWalkCtx<'_>,
    arena_index: usize,
    depth: usize,
    out: &mut Vec<TreeRow>,
    visited: &mut HashSet<usize>,
) {
    if !visited.insert(arena_index) || ctx.state.hides(arena_index) {
        return;
    }
    let Some(slot) = ctx
        .resources
        .nodes
        .get(arena_index)
        .and_then(Option::as_ref)
    else {
        return;
    };
    // What was approved for a row that differs from it stands after what
    // the preview found.
    let approved = ctx.state.approved(arena_index);
    let beside_approved = |found: String| match approved {
        Some(approved) => format!("{found} ({approved})"),
        None => found,
    };
    match slot {
        ResourcesNode::Branch { meta, children } => {
            let label = plan_meta_short_label(meta);
            let badge = ctx
                .badge_by_branch
                .get(&arena_index)
                .copied()
                .unwrap_or(Badge::Ok);
            let dim = match ctx.filter {
                Some(f) => !label.to_lowercase().contains(&f.to_lowercase()),
                None => false,
            };
            // Reserve the epoch tag for named plan items so the anonymous
            // root - whose latest epoch always equals the global total -
            // doesn't duplicate the header strip's `epoch K/N`.
            let epoch = meta
                .id
                .as_ref()
                .and_then(|_| ctx.latest_epoch_by_branch.get(&arena_index).copied());
            let found = fired_of(ctx.change_set, meta)
                .map(|fired| {
                    let owed = fired
                        .owed
                        .as_ref()
                        .map(|run| format!(", left owed by the run {run}"))
                        .unwrap_or_default();
                    format!(
                        "would fire: {}{owed}{}",
                        plain::operations_of(fired),
                        plain::left_offline_of(fired)
                    )
                })
                .map(beside_approved);
            out.push(TreeRow {
                arena_index,
                depth,
                is_branch: true,
                badge,
                label,
                dim,
                epoch,
                found,
            });
            if ctx.state.is_expanded(arena_index) {
                for &child in children {
                    walk_for_rows(ctx, child, depth + 1, out, visited);
                }
            }
        }
        ResourcesNode::Leaf {
            key,
            state: leaf_state,
            left_offline,
            ..
        } => {
            let found = Found::of(leaf_state, ctx.change_set, key);
            let badge = badge_for_leaf(leaf_state, left_offline.as_ref());
            if !ctx.state.show_unchanged && badge == Badge::Ok {
                return;
            }
            let label = leaf_state.resource().render().to_plain_string();
            let dim = match ctx.filter {
                Some(f) => !label.to_lowercase().contains(&f.to_lowercase()),
                None => false,
            };
            out.push(TreeRow {
                arena_index,
                depth,
                is_branch: false,
                badge,
                label,
                dim,
                epoch: None,
                found: found.map(Found::words).map(beside_approved),
            });
        }
    }
}

fn draw_tree_list(frame: &mut ratatui::Frame, area: Rect, app: &mut TuiApp, show_epoch_tag: bool) {
    let rows = build_visible_rows(&app.app_view, &app.tree);

    let selected_row = rows
        .iter()
        .position(|r| Some(r.arena_index) == app.tree.selected);

    let items: Vec<ListItem> = rows
        .iter()
        .map(|row| {
            let mut spans: Vec<Span> = Vec::new();
            spans.push(Span::raw("  ".repeat(row.depth)));
            let badge_style = if row.dim {
                row.badge.style().add_modifier(Modifier::DIM)
            } else {
                row.badge.style()
            };
            spans.push(Span::styled(format!("{} ", row.badge.glyph()), badge_style));
            if row.is_branch {
                spans.push(Span::styled(
                    if app.tree.is_expanded(row.arena_index) {
                        "▼ "
                    } else {
                        "▶ "
                    },
                    Style::default().fg(Color::DarkGray),
                ));
            }
            // An atom's answer stands before its label, which may be
            // longer than the row: the answer is what a preview is read
            // for.
            if !row.is_branch
                && let Some(found) = &row.found
            {
                spans.push(Span::styled(format!("{found}  "), badge_style));
            }
            let label_style = if row.dim {
                Style::default().add_modifier(Modifier::DIM)
            } else {
                Style::default()
            };
            spans.push(Span::styled(row.label.clone(), label_style));
            if show_epoch_tag && let Some(epoch) = row.epoch {
                spans.push(Span::styled(
                    format!("  (epoch {})", epoch + 1),
                    Style::default().fg(Color::DarkGray),
                ));
            }
            if row.is_branch
                && let Some(found) = &row.found
            {
                spans.push(Span::styled(
                    format!("  {found}"),
                    Style::default().fg(Color::DarkGray),
                ));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();

    let mut list_state = ListState::default();
    list_state.select(selected_row);
    *list_state.offset_mut() = app.tree.list_offset;

    let inner_height = area.height.saturating_sub(2) as usize;
    if let Some(row) = selected_row {
        app.tree.ensure_visible_row(row, inner_height);
        *list_state.offset_mut() = app.tree.list_offset;
    }

    let title = if app.tree.detail_focus == DetailFocus::Tree {
        "tree (focused)"
    } else {
        "tree"
    };
    let widget = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );

    frame.render_stateful_widget(widget, area, &mut list_state);
}

fn draw_detail_pane(frame: &mut ratatui::Frame, area: Rect, app: &mut TuiApp) {
    let render_palette = RenderPalette::default();
    app.last_detail_width = area.width;
    let diff_opts = diff_opts_for_pane(area.width, app.side_by_side);
    let text = match app.tree.selected {
        Some(arena_index) => {
            detail_for_node(&app.app_view, arena_index, &render_palette, diff_opts)
        }
        None => Text::from("(no selection)"),
    };

    let title = if app.tree.detail_focus == DetailFocus::Detail {
        "detail (focused)"
    } else {
        "detail"
    };
    let scroll = &mut app.tree.detail_scroll;
    frame.render_widget(scrolled_pane(text, title, area, app.follow, scroll), area);
}

/// `text` in a bordered pane titled `title` that is drawn into `area`,
/// scrolled by `scroll` rows. Follow-mode sets `scroll` to the pane's last
/// screenful, so that its newest line shows, and else a `scroll` past that
/// is brought back to it.
///
/// The rows are counted by ratatui's own wrapping, which is the one that
/// draws them: a count by the lines' widths comes out short where a line
/// wraps at its words, and the last rows are then out of reach.
///
/// Note(cc): the count wraps the whole text on every frame, about 3 ms for
/// each thousand lines of 100 columns in a release build. The screen is drawn
/// for each line it reads. Trigger to keep a count between frames: a pane
/// that is slow to scroll, or a run the screen is slow to read.
fn scrolled_pane<'a>(
    text: impl Into<Text<'a>>,
    title: &'a str,
    area: Rect,
    follow: bool,
    scroll: &mut u16,
) -> Paragraph<'a> {
    let inner_width = area.width.saturating_sub(2);
    let inner_height = area.height.saturating_sub(2) as usize;
    let pane = Paragraph::new(text).wrap(Wrap { trim: false });
    let past_the_pane = pane.line_count(inner_width).saturating_sub(inner_height);
    // Ratatui scrolls by a `u16`, so no pane reaches further than that.
    let last = u16::try_from(past_the_pane).unwrap_or(u16::MAX);
    *scroll = if follow { last } else { last.min(*scroll) };
    pane.block(Block::default().borders(Borders::ALL).title(title))
        .scroll((*scroll, 0))
}

/// How many rows `text` takes in a pane that is `width` columns wide
/// inside and wraps at the words, by ratatui's own wrapping, which is the
/// one that draws the pane. So a pane sized by it holds its whole text.
fn wrapped_rows(text: &Text<'_>, width: u16) -> usize {
    let pane = Paragraph::new(text.clone()).wrap(Wrap { trim: false });
    pane.line_count(width).max(1)
}

/// Translate detail-pane width + the operator's `s` toggle into renderer
/// options. Side-by-side is gated at 140 cols: above the threshold the
/// toggle takes effect; below, the renderer silently falls back to
/// unified. Width fed to the renderer is the pane width minus 2 for the
/// surrounding border so columns don't run past the frame.
fn diff_opts_for_pane(pane_width: u16, side_by_side: bool) -> DiffOptions {
    let inner_width = pane_width.saturating_sub(2) as usize;
    DiffOptions {
        side_by_side: side_by_side && pane_width >= 140,
        width: inner_width.max(40),
        context_lines: 3,
    }
}

/// Build the detail content for a given arena index. Branches get
/// plan-item metadata; leaves get the per-lifecycle content table.
fn detail_for_node(
    view: &AppView,
    arena_index: usize,
    palette: &RenderPalette,
    diff_opts: DiffOptions,
) -> Text<'static> {
    let Some(resources) = view.resources.as_ref() else {
        return Text::from("(no resources)");
    };
    let Some(slot) = resources.nodes.get(arena_index).and_then(Option::as_ref) else {
        return Text::from("(missing slot)");
    };
    let change_set = view.change_set.as_ref();
    match slot {
        ResourcesNode::Branch { meta, .. } => {
            let fired = fired_of(change_set, meta);
            detail_for_branch(resources, arena_index, meta, fired, palette)
        }
        ResourcesNode::Leaf {
            key,
            paths,
            state,
            left_offline,
        } => {
            let found = Found::of(state, change_set, key);
            detail_for_leaf(
                key,
                paths,
                state,
                left_offline.as_ref(),
                found,
                palette,
                diff_opts,
            )
        }
    }
}

/// The detail of one plan item: its id, the atoms under it, what it
/// requires and its `on_change` handlers. `fired` is what a preview's
/// change set says of those handlers, where they would fire.
fn detail_for_branch(
    resources: &lusid_apply_stdio::ResourcesTree,
    arena_index: usize,
    meta: &PlanMeta,
    fired: Option<&FiredHandler>,
    palette: &RenderPalette,
) -> Text<'static> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(section_header("Plan item"));
    let id_text = meta
        .id
        .as_ref()
        .map(|id| id.render().to_plain_string())
        .unwrap_or_else(|| "(anonymous)".to_string());
    lines.push(field_line("id", &id_text));

    let mut leaf_nodes: Vec<RenderedNode> = Vec::new();
    let mut leaf_node = |key: &AtomKey, state: &LeafState| {
        let display = state.resource().render().to_plain_string();
        leaf_nodes.push(RenderedNode::plain(format!(
            "{}  {display}",
            key.resource_type(),
        )));
    };
    let mut under = HashSet::new();
    walk_branch_leaves(resources, arena_index, &mut under, &mut leaf_node);
    // An atom that several items declare stands under the first of them
    // alone, and is listed under each.
    if let Some(item) = meta.item_path() {
        for (index, slot) in resources.nodes.iter().enumerate() {
            if let Some(ResourcesNode::Leaf {
                key, paths, state, ..
            }) = slot
                && !under.contains(&index)
                && paths.iter().any(|path| path.ids().starts_with(item.ids()))
            {
                leaf_node(key, state);
            }
        }
    }
    if !leaf_nodes.is_empty() {
        lines.push(blank_line());
        let tree = RenderedNode::tree(RenderedNode::plain("Resources"), leaf_nodes);
        extend_lines(&mut lines, &tree, palette);
    }

    if !meta.requires.is_empty() {
        lines.push(blank_line());
        lines.push(section_header("Requires"));
        for r in &meta.requires {
            lines.push(bullet_line(&requirement_label(r)));
        }
    }
    if !meta.required_by.is_empty() {
        lines.push(blank_line());
        lines.push(section_header("Required by"));
        for r in &meta.required_by {
            lines.push(bullet_line(&r.render().to_plain_string()));
        }
    }
    if !meta.handlers.is_empty() {
        lines.push(blank_line());
        lines.push(section_header("on_change handlers"));
        for h in &meta.handlers {
            extend_lines(&mut lines, &h.render(), palette);
        }
        if let Some(fired) = fired {
            let atoms: Vec<String> = fired.atoms.iter().map(AtomKey::to_string).collect();
            // A handler left owed fires for its item's atoms, whether or
            // not one changes.
            let fired_by = match &fired.owed {
                Some(run) => format!("left owed by the run {run}, for"),
                None => "on a change of".to_owned(),
            };
            lines.push(blank_line());
            lines.push(status_line(&format!(
                "Would fire, {fired_by} {}",
                atoms.join(", ")
            )));
        }
    }
    Text::from(lines)
}

/// The detail of one atom: its two names, the key and the path of each
/// plan item that declares it, then what the plan asks of it and how far
/// the run has taken it. The names are the ones the stream and the plain
/// log give the atom, and hold from run to run. `found` is what a preview's
/// change set says of the atom, once it is in, or that the run leaves the
/// atom out. `left_offline` is what the run leaves of the atom.
fn detail_for_leaf(
    key: &AtomKey,
    paths: &[PlanPath],
    state: &LeafState,
    left_offline: Option<&Left>,
    found: Option<Found<'_>>,
    palette: &RenderPalette,
    diff_opts: DiffOptions,
) -> Text<'static> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(section_header("Atom"));
    lines.push(field_line("key", &key.to_string()));
    let paths: Vec<String> = paths.iter().map(PlanPath::to_string).collect();
    lines.push(field_line("paths", &paths.join(", ")));
    // That the run leaves the atom out is no finding of a preview: an
    // apply says it too, and the atom's status below does for both.
    if let Some(found @ Found::Answered(_)) = found {
        lines.push(field_line("preview", &found.words()));
    }
    lines.push(blank_line());
    lines.push(section_header("Resource"));
    extend_lines(&mut lines, &state.resource().render(), palette);

    match state {
        LeafState::Planned { .. } => {
            lines.push(blank_line());
            lines.push(status_line("Planned (not started)"));
        }
        LeafState::LeftOut { to: None, .. } => {
            lines.push(blank_line());
            lines.push(status_line("Left out (the selection does not cover it)"));
        }
        LeafState::LeftOut { to: Some(side), .. } => {
            lines.push(blank_line());
            let applies = side.other().words();
            let status = format!("Left to {} (this run applies {applies})", side.words());
            lines.push(status_line(&status));
        }
        LeafState::Probing { .. } => {
            lines.push(blank_line());
            lines.push(status_line("Probing current state..."));
        }
        LeafState::Probed {
            state: probed_state,
            ..
        } => {
            lines.push(blank_line());
            lines.push(section_header("Current state"));
            extend_lines(&mut lines, &probed_state.render(), palette);
        }
        LeafState::NoChange {
            state: probed_state,
            ..
        } => {
            lines.push(blank_line());
            lines.push(section_header("Current state"));
            extend_lines(&mut lines, &probed_state.render(), palette);
            lines.push(blank_line());
            lines.push(status_line("No change"));
        }
        LeafState::Changed {
            state: probed_state,
            change,
            ops,
            ..
        } => {
            lines.push(blank_line());
            lines.push(section_header("Current state"));
            extend_lines(&mut lines, &probed_state.render(), palette);
            lines.push(blank_line());
            lines.push(section_header("Change"));
            extend_lines(&mut lines, &render_change(change, diff_opts), palette);
            if let Some((ops_tree, _)) = ops {
                lines.push(blank_line());
                lines.push(section_header("Operations"));
                for_each_plan_leaf(ops_tree, &mut |op| {
                    extend_lines(&mut lines, &op.render(), palette);
                });
            }
        }
        LeafState::Failed {
            state: probed_state,
            change,
            ops: (ops_tree, _),
            error,
            ..
        } => {
            // The error may originate from the listed ops (change phase) or
            // from an on_change handler the change triggered (on-change
            // phase); in the latter case the listed ops all succeeded.
            // "Error" is a neutral label that fits both.
            lines.push(blank_line());
            lines.push(section_header("Current state"));
            extend_lines(&mut lines, &probed_state.render(), palette);
            lines.push(blank_line());
            lines.push(section_header("Change"));
            extend_lines(&mut lines, &render_change(change, diff_opts), palette);
            lines.push(blank_line());
            lines.push(section_header("Operations"));
            for_each_plan_leaf(ops_tree, &mut |op| {
                extend_lines(&mut lines, &op.render(), palette);
            });
            lines.push(blank_line());
            lines.push(section_header("Error"));
            for line in error.lines() {
                lines.push(Line::from(line.to_string()));
            }
        }
        LeafState::ProbeFailed { error, .. } => {
            lines.push(blank_line());
            lines.push(status_line("Probe failed"));
            lines.push(blank_line());
            lines.push(section_header("Error"));
            for line in error.lines() {
                lines.push(Line::from(line.to_string()));
            }
        }
        LeafState::ProbeCut { .. } => {
            lines.push(blank_line());
            lines.push(status_line(
                "No answer (the run ended with none sent for its probe)",
            ));
        }
        LeafState::Unknown { .. } => {
            lines.push(blank_line());
            lines.push(status_line(
                "Unknown (cannot be answered for until what it requires is applied or probed)",
            ));
        }
    }
    if let Some(left) = left_offline {
        lines.push(blank_line());
        lines.push(status_line(&format!("Left ({left})")));
    }

    Text::from(lines)
}

/// Walk a `PlanTree<T>` and call `visit` on every leaf, in arena order.
/// Generic because `lusid-operation` is only a dev-dep here, so the
/// caller passes the inferred type rather than naming it.
fn for_each_plan_leaf<T, F: FnMut(&T)>(tree: &lusid_plan::PlanTree<T>, visit: &mut F) {
    match tree {
        lusid_plan::PlanTree::Leaf { node, .. } => visit(node),
        lusid_plan::PlanTree::Branch { children, .. } => {
            for child in children {
                for_each_plan_leaf(child, visit);
            }
        }
    }
}

fn section_header(text: &str) -> Line<'static> {
    Line::from(Span::styled(
        text.to_string(),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ))
}

fn field_line(name: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{name}: "), Style::default().fg(Color::DarkGray)),
        Span::raw(value.to_string()),
    ])
}

fn bullet_line(text: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled("  • ", Style::default().fg(Color::DarkGray)),
        Span::raw(text.to_string()),
    ])
}

fn status_line(text: &str) -> Line<'static> {
    Line::from(Span::styled(
        text.to_string(),
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::ITALIC),
    ))
}

fn blank_line() -> Line<'static> {
    Line::from(Span::raw(""))
}

/// Lower a `RenderedNode` into the existing `lines` buffer with the
/// supplied render palette. Multi-line content from `to_ratatui_text` is
/// flattened in order.
fn extend_lines(lines: &mut Vec<Line<'static>>, node: &RenderedNode, palette: &RenderPalette) {
    for line in node.to_ratatui_text(palette).lines {
        lines.push(line);
    }
}

// --------------------------------------------------------------------------
// Epochs page
// --------------------------------------------------------------------------

fn draw_epochs_page(frame: &mut ratatui::Frame, area: Rect, app: &mut TuiApp) {
    if app.app_view.resource_epochs_total().is_none() {
        draw_waiting(frame, area, app, "Waiting for pipeline info...");
        return;
    }

    let rows = app.epochs_rows();

    // Lazy-default the selection to the first visible row (an epoch header).
    if app.epochs.selected.is_none() {
        app.epochs.select(rows.first().map(|r| r.cursor));
    }

    // Follow-mode: prefer the latest op (we're in apply phase) and fall back
    // to the latest atom (probe/change phase). An atom's detail pins to the
    // bottom inside `draw_epochs_detail`, which knows the pane height and
    // can clamp the scroll to actual content, and an operation's summary
    // stays at its top.
    if app.follow {
        let candidate = app
            .last_activity_op
            .map(|(epoch_index, op_index)| EpochsCursor::Op {
                epoch_index,
                op_index,
            });
        let candidate = candidate.or_else(|| {
            app.last_activity_atom
                .map(|arena_index| EpochsCursor::Atom { arena_index })
        });
        if let Some(cursor) = candidate
            && rows.iter().any(|r| r.cursor == cursor)
        {
            app.epochs.select(Some(cursor));
        }
    }

    let layout = if area.width >= 100 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)].as_ref())
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)].as_ref())
            .split(area)
    };

    draw_epochs_list(frame, layout[0], app, &rows);
    draw_epochs_detail(frame, layout[1], app);
}

/// One renderable row on the Epochs page. The flat list mirrors `EpochsCursor`
/// (the stable selection key) plus the small set of derived facts the row
/// needs at draw time so the renderer doesn't re-walk the tree for each row.
#[derive(Debug, Clone)]
struct EpochsRow {
    cursor: EpochsCursor,
    depth: usize,
    badge: Option<Badge>,
    label: String,
    /// `~ requires: <id>` / `(epoch K)` annotation. Per-atom only; the
    /// detail pane shows full per-branch dependency info.
    annotation: Option<String>,
}

/// Visible-row list for the Epochs page. Sections appear in resource-epoch
/// order; within each section: epoch header → atoms → change-phase header →
/// change-phase ops → on-change-phase header → on-change-phase ops. Collapsed
/// sections render only their header. Atoms are sorted by arena index so
/// navigation is deterministic. The section of `pending_epoch`, the epoch
/// the operator is asked to confirm, shows what it would do under its header.
fn build_epochs_rows(
    view: &AppView,
    pending_epoch: Option<&(usize, AskToken, EpochSummary)>,
    state: &EpochsPageState,
) -> Vec<EpochsRow> {
    let mut rows = Vec::new();
    let Some(total) = view.resource_epochs_total() else {
        return rows;
    };

    // atoms grouped by resource epoch.
    let mut atoms_by_epoch: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (atom_idx, epoch) in &view.atom_epoch {
        atoms_by_epoch.entry(*epoch).or_default().push(*atom_idx);
    }
    for v in atoms_by_epoch.values_mut() {
        v.sort_unstable();
    }

    // op-epochs grouped by (resource_epoch, phase). The inner Vec is in
    // arrival order, which mirrors apply order, which is what operators
    // expect to read top-down.
    let mut ops_by_epoch_phase: HashMap<(usize, Phase), Vec<usize>> = HashMap::new();
    for (op_epoch_index, meta) in view.operation_epoch_meta.iter().enumerate() {
        debug_assert!(
            meta.resource_epoch < total,
            "op epoch {op_epoch_index} carries resource_epoch={} \
             but PipelineInfo says total={total}; ops would be invisible",
            meta.resource_epoch,
        );
        ops_by_epoch_phase
            .entry((meta.resource_epoch, meta.phase))
            .or_default()
            .push(op_epoch_index);
    }

    let resources = view.resources.as_ref();
    let parent_of = resources.map(build_parent_of_resources).unwrap_or_default();
    let plan_item_index = resources.map(build_plan_item_index).unwrap_or_default();
    let item_branch = resources.map(build_item_branch_index).unwrap_or_default();
    let latest_epoch_by_branch = resources
        .map(|r| build_latest_epoch_by_branch(r, view, &parent_of, &item_branch))
        .unwrap_or_default();

    for epoch in 0..total {
        let atoms = atoms_by_epoch.get(&epoch).cloned().unwrap_or_default();
        let change_op_epochs = ops_by_epoch_phase
            .get(&(epoch, Phase::Change))
            .cloned()
            .unwrap_or_default();
        let on_change_op_epochs = ops_by_epoch_phase
            .get(&(epoch, Phase::OnChange))
            .cloned()
            .unwrap_or_default();
        // The run's removals, which are made before the first epoch and
        // stand under it, above its atoms.
        let removal_op_epochs = ops_by_epoch_phase
            .get(&(epoch, Phase::Removal))
            .cloned()
            .unwrap_or_default();

        // Header.
        rows.push(EpochsRow {
            cursor: EpochsCursor::EpochHeader { epoch },
            depth: 0,
            badge: Some(rollup_for_atoms(resources, &atoms)),
            label: format_epoch_header(view, epoch, &atoms, &on_change_op_epochs),
            annotation: None,
        });

        if !state.is_expanded(epoch) {
            continue;
        }

        // Pending preview - surfaces EpochSummary counts under the awaiting
        // epoch so the handler-count forecast doesn't vanish along with the
        // suppressed on-change-phase header.
        if let Some((pending_epoch, _, summary)) = pending_epoch
            && *pending_epoch == epoch
        {
            let label = match summary.ask {
                EpochAsk::Removals => format!("Pending: {} removal(s)", summary.atoms_changed),
                EpochAsk::Epoch | EpochAsk::Unknown | EpochAsk::Sudo => format!(
                    "Pending: {} atom changes, {} handlers",
                    summary.atoms_changed,
                    summary.handlers.len(),
                ),
            };
            rows.push(EpochsRow {
                cursor: EpochsCursor::PendingPreview { epoch },
                depth: 1,
                badge: None,
                label,
                annotation: None,
            });
        }

        if !removal_op_epochs.is_empty() {
            rows.push(EpochsRow {
                cursor: EpochsCursor::PhaseHeader {
                    epoch,
                    phase: Phase::Removal,
                },
                depth: 1,
                badge: None,
                label: format!("Removals · {} op event(s)", removal_op_epochs.len()),
                annotation: None,
            });
            for &epoch_index in &removal_op_epochs {
                push_op_rows(&mut rows, view, epoch_index);
            }
        }

        // Atoms. The view holds an epoch for an atom of its tree alone, so
        // every index here is a leaf's.
        for arena_index in &atoms {
            let Some((badge, label)) = atom_badge_and_label(resources, *arena_index) else {
                debug_assert!(false, "the view holds an epoch for no node but a leaf");
                continue;
            };
            let annotation = requires_annotation_for_atom(
                view,
                *arena_index,
                &parent_of,
                &item_branch,
                &plan_item_index,
                &latest_epoch_by_branch,
            );
            rows.push(EpochsRow {
                cursor: EpochsCursor::Atom {
                    arena_index: *arena_index,
                },
                depth: 1,
                badge: Some(badge),
                label,
                annotation,
            });
        }

        // Plan Operations (change phase) - only emitted once at least one op
        // event has arrived. Suppressing the empty header keeps unrun epochs
        // free of implementation jargon.
        if !change_op_epochs.is_empty() {
            rows.push(EpochsRow {
                cursor: EpochsCursor::PhaseHeader {
                    epoch,
                    phase: Phase::Change,
                },
                depth: 1,
                badge: None,
                label: format!("Plan Operations · {} op event(s)", change_op_epochs.len()),
                annotation: None,
            });
            for &epoch_index in &change_op_epochs {
                push_op_rows(&mut rows, view, epoch_index);
            }
        }

        // Change Event Operations (on-change phase) - same suppression. We
        // never synthesise an empty "(no handlers fired)" row.
        if !on_change_op_epochs.is_empty() {
            rows.push(EpochsRow {
                cursor: EpochsCursor::PhaseHeader {
                    epoch,
                    phase: Phase::OnChange,
                },
                depth: 1,
                badge: None,
                label: format!(
                    "Change Event Operations · {} op event(s)",
                    on_change_op_epochs.len()
                ),
                annotation: None,
            });
            for &epoch_index in &on_change_op_epochs {
                push_op_rows(&mut rows, view, epoch_index);
            }
        }
    }

    rows
}

/// Walk a `delta` of steps through `rows` starting at `current`, hopping over
/// any rows whose cursor isn't navigable (e.g. `PendingPreview`). Clamps at
/// either end. If every row is non-selectable, returns `current` unchanged.
fn step_skipping_non_selectable(rows: &[EpochsRow], current: usize, delta: i32) -> usize {
    if rows.is_empty() {
        return current;
    }
    let step: i32 = if delta >= 0 { 1 } else { -1 };
    let count = delta.unsigned_abs() as usize;
    let mut idx = current;
    for _ in 0..count {
        let mut next = idx as i32;
        loop {
            next += step;
            if next < 0 || next >= rows.len() as i32 {
                // Hit the end; stop walking and return the last selectable
                // position we reached.
                return idx;
            }
            if !matches!(
                rows[next as usize].cursor,
                EpochsCursor::PendingPreview { .. }
            ) {
                break;
            }
        }
        idx = next as usize;
    }
    idx
}

/// Append one OpRow per operation in the given op-epoch's apply pane.
/// Lifts the badge from `OperationView` so callers don't need to.
fn push_op_rows(rows: &mut Vec<EpochsRow>, view: &AppView, epoch_index: usize) {
    let Some(ops) = view.operations_epochs.get(epoch_index) else {
        return;
    };
    for (op_index, op) in ops.iter().enumerate() {
        rows.push(EpochsRow {
            cursor: EpochsCursor::Op {
                epoch_index,
                op_index,
            },
            depth: 2,
            badge: Some(badge_for_op(op)),
            label: op.label.render().to_plain_string(),
            annotation: None,
        });
    }
}

fn draw_epochs_list(frame: &mut ratatui::Frame, area: Rect, app: &mut TuiApp, rows: &[EpochsRow]) {
    let selected_row = rows
        .iter()
        .position(|r| Some(r.cursor) == app.epochs.selected);

    let items: Vec<ListItem> = rows
        .iter()
        .map(|row| {
            let mut spans: Vec<Span> = Vec::new();
            spans.push(Span::raw("  ".repeat(row.depth)));
            if let Some(badge) = row.badge {
                spans.push(Span::styled(format!("{} ", badge.glyph()), badge.style()));
            }
            // Header rows render the collapse glyph so operators see the toggle
            // affordance; ops/atoms don't have descendants of their own here.
            if let EpochsCursor::EpochHeader { epoch } = row.cursor {
                spans.push(Span::styled(
                    if app.epochs.is_expanded(epoch) {
                        "▼ "
                    } else {
                        "▶ "
                    },
                    Style::default().fg(Color::DarkGray),
                ));
            }
            let label_style = match row.cursor {
                EpochsCursor::EpochHeader { .. } => Style::default().add_modifier(Modifier::BOLD),
                EpochsCursor::PhaseHeader { .. } => Style::default().fg(Color::DarkGray),
                EpochsCursor::PendingPreview { .. } => Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::DIM),
                _ => Style::default(),
            };
            spans.push(Span::styled(row.label.clone(), label_style));
            if let Some(ann) = &row.annotation {
                spans.push(Span::styled(
                    format!("  {ann}"),
                    Style::default().fg(Color::DarkGray),
                ));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();

    let mut list_state = ListState::default();
    list_state.select(selected_row);

    let inner_height = area.height.saturating_sub(2) as usize;
    if let Some(row) = selected_row {
        app.epochs.ensure_visible_row(row, inner_height);
    }
    *list_state.offset_mut() = app.epochs.list_offset;

    let title = if app.epochs.detail_focus == DetailFocus::Tree {
        "epochs (focused)"
    } else {
        "epochs"
    };
    let widget = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );

    frame.render_stateful_widget(widget, area, &mut list_state);
}

fn draw_epochs_detail(frame: &mut ratatui::Frame, area: Rect, app: &mut TuiApp) {
    let render_palette = RenderPalette::default();
    app.last_detail_width = area.width;
    let diff_opts = diff_opts_for_pane(area.width, app.side_by_side);

    let title = if app.epochs.detail_focus == DetailFocus::Detail {
        "detail (focused)"
    } else {
        "detail"
    };

    // When the cursor sits on an Op for which we have a live terminal,
    // split the detail pane: top = the structured operation summary, bottom
    // = a `tui-term` `PseudoTerminal` driven by the per-op `vt100::Parser`.
    // Otherwise fall back to the legacy single-Paragraph layout.
    if let Some(EpochsCursor::Op {
        epoch_index,
        op_index,
    }) = app.epochs.selected
        && app.op_terminals.contains_key(&(epoch_index, op_index))
    {
        draw_epochs_detail_with_terminal(
            frame,
            area,
            app,
            title,
            (epoch_index, op_index),
            &render_palette,
        );
        return;
    }

    let text = match app.epochs.selected {
        Some(cursor) => detail_for_epochs_cursor(&app.app_view, cursor, &render_palette, diff_opts),
        None => Text::from("(no selection)"),
    };

    let scroll = &mut app.epochs.detail_scroll;
    frame.render_widget(scrolled_pane(text, title, area, app.follow, scroll), area);
}

/// Split the detail pane vertically for a selected op: structured summary on
/// top, `PseudoTerminal` for live stdout/stderr on the bottom. The summary
/// height adapts to the rows it takes up to a soft cap, so short summaries
/// don't crowd out the terminal pane, and one past the cap scrolls. Follow-mode
/// keeps the summary at its top: what it follows here is the output.
fn draw_epochs_detail_with_terminal(
    frame: &mut ratatui::Frame,
    area: Rect,
    app: &mut TuiApp,
    title: &str,
    index: (usize, usize),
    palette: &RenderPalette,
) {
    let summary = detail_for_op(&app.app_view, index.0, index.1, palette);
    // 2 lines per border + content. Cap at half the area to keep the terminal
    // pane large enough to be useful even on tall outputs.
    let summary_rows = wrapped_rows(&summary, area.width.saturating_sub(2));
    let max_summary = (area.height / 2).max(3);
    let summary_height = u16::try_from(summary_rows + 2)
        .unwrap_or(u16::MAX)
        .min(max_summary);

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(summary_height), Constraint::Min(3)].as_ref())
        .split(area);

    if app.follow {
        app.epochs.detail_scroll = 0;
    }
    let scroll = &mut app.epochs.detail_scroll;
    let summary_widget = scrolled_pane(summary, title, layout[0], false, scroll);
    frame.render_widget(summary_widget, layout[0]);

    let term_area = layout[1];
    let parser = app
        .op_terminals
        .get_mut(&index)
        .expect("caller verified the parser exists");
    let inner_rows = term_area.height.saturating_sub(2);
    let inner_cols = term_area.width.saturating_sub(2);
    if inner_rows > 0 && inner_cols > 0 {
        parser.screen_mut().set_size(inner_rows, inner_cols);
    }
    let block = Block::default().borders(Borders::ALL).title("output");
    let term_widget = tui_term::widget::PseudoTerminal::new(parser.screen()).block(block);
    frame.render_widget(term_widget, term_area);
}

fn detail_for_epochs_cursor(
    view: &AppView,
    cursor: EpochsCursor,
    palette: &RenderPalette,
    diff_opts: DiffOptions,
) -> Text<'static> {
    match cursor {
        EpochsCursor::EpochHeader { epoch } => detail_for_epoch_header(view, epoch),
        EpochsCursor::Atom { arena_index } => {
            let Some(resources) = view.resources.as_ref() else {
                return Text::from("(no resources)");
            };
            match resources.nodes.get(arena_index).and_then(Option::as_ref) {
                Some(ResourcesNode::Leaf {
                    key,
                    paths,
                    state,
                    left_offline,
                }) => {
                    let found = Found::of(state, view.change_set.as_ref(), key);
                    detail_for_leaf(
                        key,
                        paths,
                        state,
                        left_offline.as_ref(),
                        found,
                        palette,
                        diff_opts,
                    )
                }
                _ => Text::from("(no atom)"),
            }
        }
        EpochsCursor::PhaseHeader { epoch, phase } => detail_for_phase_header(view, epoch, phase),
        EpochsCursor::Op {
            epoch_index,
            op_index,
        } => detail_for_op(view, epoch_index, op_index, palette),
        // PendingPreview is non-selectable - navigation skips it - so this
        // arm exists only for type completeness.
        EpochsCursor::PendingPreview { epoch } => detail_for_epoch_header(view, epoch),
    }
}

fn detail_for_epoch_header(view: &AppView, epoch: usize) -> Text<'static> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let total = view
        .resource_epochs_total()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "?".into());
    lines.push(section_header(&format!(
        "Resource epoch {}/{total}",
        epoch + 1
    )));

    let atoms: Vec<usize> = view
        .atom_epoch
        .iter()
        .filter_map(|(idx, e)| if *e == epoch { Some(*idx) } else { None })
        .collect();
    let mut atoms = atoms;
    atoms.sort_unstable();

    lines.push(field_line("atoms", &atoms.len().to_string()));
    let changed = atoms
        .iter()
        .filter(|&&idx| {
            matches!(
                leaf_at(view, idx),
                Some(LeafState::Changed { .. } | LeafState::Failed { .. })
            )
        })
        .count();
    lines.push(field_line("changed", &changed.to_string()));
    let change_phase_ops = view
        .operation_epoch_meta
        .iter()
        .filter(|m| m.resource_epoch == epoch && m.phase == Phase::Change)
        .count();
    let on_change_phase_ops = view
        .operation_epoch_meta
        .iter()
        .filter(|m| m.resource_epoch == epoch && m.phase == Phase::OnChange)
        .count();
    lines.push(field_line(
        "change phase op events",
        &change_phase_ops.to_string(),
    ));
    lines.push(field_line(
        "on-change phase op events",
        &on_change_phase_ops.to_string(),
    ));
    // What the epoch's handlers held that the run started none of.
    for (_, operations) in view
        .operations_left_offline
        .iter()
        .filter(|(of_epoch, _)| *of_epoch == epoch)
    {
        lines.push(field_line("left", &plain::left_offline_words(operations)));
    }
    // What the epoch applied that no approval covers.
    for (_, summary) in view
        .unknowns_applied_offline
        .iter()
        .filter(|(of_epoch, _)| *of_epoch == epoch)
    {
        lines.push(field_line(
            "unapproved",
            &plain::applied_offline_words(summary),
        ));
    }

    Text::from(lines)
}

fn detail_for_phase_header(view: &AppView, epoch: usize, phase: Phase) -> Text<'static> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let label = match phase {
        Phase::Change => "Plan Operations: change ops produced by this epoch's atoms",
        Phase::OnChange => {
            "Change Event Operations: on_change handlers fired by this epoch's branches"
        }
        Phase::Removal => {
            "Removals: what lusid made and the description stopped naming, removed before \
             this epoch"
        }
    };
    lines.push(section_header(label));

    let matching: Vec<(usize, usize)> = view
        .operation_epoch_meta
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            if m.resource_epoch == epoch && m.phase == phase {
                Some((i, view.operations_epochs.get(i).map(Vec::len).unwrap_or(0)))
            } else {
                None
            }
        })
        .collect();

    if matching.is_empty() {
        lines.push(blank_line());
        let note = match phase {
            Phase::Change => "no op events yet (epoch may not have run, or had no changes)",
            Phase::OnChange => "no on_change handlers fired",
            Phase::Removal => "nothing was removed",
        };
        lines.push(status_line(note));
    } else {
        let total_ops: usize = matching.iter().map(|(_, n)| *n).sum();
        lines.push(field_line("op epochs", &matching.len().to_string()));
        lines.push(field_line("total ops", &total_ops.to_string()));
    }

    Text::from(lines)
}

fn detail_for_op(
    view: &AppView,
    epoch_index: usize,
    op_index: usize,
    palette: &RenderPalette,
) -> Text<'static> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let Some(op) = view
        .operations_epochs
        .get(epoch_index)
        .and_then(|ops| ops.get(op_index))
    else {
        return Text::from(format!("(no op at {epoch_index}.{op_index})"));
    };

    lines.push(section_header("Operation"));
    extend_lines(&mut lines, &op.label.render(), palette);
    lines.push(blank_line());

    let status = if !op.is_complete {
        "running"
    } else if op.error.is_some() {
        "failed"
    } else {
        "complete"
    };
    lines.push(field_line("status", status));
    if let Some(meta) = view.operation_epoch_meta(epoch_index) {
        let total = view
            .resource_epochs_total()
            .map(|n| n.to_string())
            .unwrap_or_else(|| "?".into());
        lines.push(field_line(
            "resource epoch",
            &format!("{}/{total}", meta.resource_epoch + 1),
        ));
        lines.push(field_line(
            "phase",
            match meta.phase {
                Phase::Change => "change",
                Phase::OnChange => "on-change",
                Phase::Removal => "removal",
            },
        ));
    }
    if let Some(err) = &op.error {
        lines.push(blank_line());
        lines.push(section_header("Error"));
        lines.push(Line::from(Span::styled(
            err.clone(),
            Style::default().fg(Color::Red),
        )));
    }

    // stdout / stderr are rendered separately as a terminal-emulator pane
    // in `draw_epochs_detail`; keeping a duplicate text dump here would
    // double the output and lose ANSI formatting.

    Text::from(lines)
}

/// Header row text. `handlers` is the count of on-change-phase *operations*
/// (sum over the relevant op-epochs), matching project terminology where
/// handlers are the `on_change` ops fired in that phase. Epoch number is
/// 1-based to match the header strip (`epoch K/N`).
fn format_epoch_header(
    view: &AppView,
    epoch: usize,
    atoms: &[usize],
    on_change_op_epochs: &[usize],
) -> String {
    let total = view
        .resource_epochs_total()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "?".into());
    let changed = atoms
        .iter()
        .filter(|&&idx| {
            matches!(
                leaf_at(view, idx),
                Some(LeafState::Changed { .. } | LeafState::Failed { .. })
            )
        })
        .count();
    let handlers: usize = on_change_op_epochs
        .iter()
        .filter_map(|&i| view.operations_epochs.get(i).map(Vec::len))
        .sum();
    format!(
        "Epoch {one_based}/{total} · {} atoms · {changed} changed · {handlers} handlers",
        atoms.len(),
        one_based = epoch + 1,
    )
}

fn leaf_at(view: &AppView, arena_index: usize) -> Option<&LeafState> {
    match view.resources.as_ref()?.nodes.get(arena_index)?.as_ref()? {
        ResourcesNode::Leaf { state, .. } => Some(state),
        _ => None,
    }
}

/// The badge and the label of an atom's row, or `None` where the tree
/// holds no atom at `arena_index`. An arena index is this renderer's
/// address for a node and never a label: an atom is named to a person by
/// its key and its paths, in its detail.
fn atom_badge_and_label(
    resources: Option<&lusid_apply_stdio::ResourcesTree>,
    arena_index: usize,
) -> Option<(Badge, String)> {
    match resources?.nodes.get(arena_index)?.as_ref()? {
        ResourcesNode::Leaf {
            state,
            left_offline,
            ..
        } => Some((
            badge_for_leaf(state, left_offline.as_ref()),
            state.resource().render().to_plain_string(),
        )),
        ResourcesNode::Branch { .. } => None,
    }
}

fn rollup_for_atoms(
    resources: Option<&lusid_apply_stdio::ResourcesTree>,
    atoms: &[usize],
) -> Badge {
    let Some(resources) = resources else {
        return Badge::Planned;
    };
    let mut acc = Badge::Ok;
    let mut saw_any = false;
    for &idx in atoms {
        if let Some(ResourcesNode::Leaf {
            state,
            left_offline,
            ..
        }) = resources.nodes.get(idx).and_then(Option::as_ref)
        {
            let b = badge_for_leaf(state, left_offline.as_ref());
            acc = if saw_any { rollup(acc, b) } else { b };
            saw_any = true;
        }
    }
    if saw_any { acc } else { Badge::Planned }
}

fn badge_for_op(op: &OperationView) -> Badge {
    if !op.is_complete {
        Badge::Running
    } else if op.error.is_some() {
        Badge::Failed
    } else {
        Badge::Ok
    }
}

/// `arena_index -> parent_arena_index` for the consumer's view of the atoms
/// tree. Produced once per render frame.
fn build_parent_of_resources(
    resources: &lusid_apply_stdio::ResourcesTree,
) -> HashMap<usize, usize> {
    let mut parent_of: HashMap<usize, usize> = HashMap::new();
    for (idx, slot) in resources.nodes.iter().enumerate() {
        if let Some(ResourcesNode::Branch { children, .. }) = slot {
            for &child in children {
                parent_of.insert(child, idx);
            }
        }
    }
    parent_of
}

/// `PlanNodeId -> branch_arena_index` for every branch whose `meta.id` is set.
/// Lets `requires` ids be resolved back to the branch (and its descendant
/// atoms) without re-walking the tree.
fn build_plan_item_index(
    resources: &lusid_apply_stdio::ResourcesTree,
) -> HashMap<PlanNodeId, usize> {
    let mut out: HashMap<PlanNodeId, usize> = HashMap::new();
    for (idx, slot) in resources.nodes.iter().enumerate() {
        if let Some(ResourcesNode::Branch {
            meta: PlanMeta { id: Some(id), .. },
            ..
        }) = slot
        {
            out.insert(id.clone(), idx);
        }
    }
    out
}

/// `PlanPath -> branch_arena_index` for every branch a plan item declared.
/// Lets an atom's `paths` be resolved to the branches of its items.
fn build_item_branch_index(
    resources: &lusid_apply_stdio::ResourcesTree,
) -> HashMap<&PlanPath, usize> {
    resources
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(idx, slot)| match slot {
            Some(ResourcesNode::Branch { meta, .. }) => Some((meta.item_path()?, idx)),
            _ => None,
        })
        .collect()
}

/// The branches an atom's walks up the tree start from, one for each of
/// its items: its leaf's parent, under the first item, then the branch of
/// each other item. An atom that several items declare stands under the
/// first of them alone, so each other item is found by its path, as the
/// core finds them.
///
/// Note(cc): a path that names no branch is skipped where the core's
/// `build_handler_branches_of` expects one. The leaf's parent stands for
/// the first item, so a tree built by hand, as a test's whose atoms all
/// have the path `item`, still has one place.
fn places_of_atom(
    resources: &lusid_apply_stdio::ResourcesTree,
    arena_index: usize,
    parent_of: &HashMap<usize, usize>,
    item_branch: &HashMap<&PlanPath, usize>,
) -> Vec<usize> {
    let mut places: Vec<usize> = parent_of.get(&arena_index).copied().into_iter().collect();
    if let Some(Some(ResourcesNode::Leaf { paths, .. })) = resources.nodes.get(arena_index) {
        for path in paths {
            if let Some(&branch) = item_branch.get(path)
                && !places.contains(&branch)
            {
                places.push(branch);
            }
        }
    }
    places
}

/// `← requires: <id> (epoch K)` annotation for an atom row. From each of
/// the atom's places, walks up the ancestor chain until it finds a branch
/// with at least one cross-epoch requires (resolves to a known branch whose
/// latest atom epoch is strictly earlier than this atom's epoch, or, for an
/// entry that is a key, to that key's atom in an earlier epoch). Same-epoch
/// and later edges add noise without explaining where the row landed, so
/// the walk continues past ancestors whose entire requires set is
/// non-crossing. An entry two walks find is named once.
///
/// `None` when no ancestor declares any cross-epoch requires.
fn requires_annotation_for_atom(
    view: &AppView,
    arena_index: usize,
    parent_of: &HashMap<usize, usize>,
    item_branch: &HashMap<&PlanPath, usize>,
    plan_item_index: &HashMap<PlanNodeId, usize>,
    latest_epoch_by_branch: &HashMap<usize, usize>,
) -> Option<String> {
    let resources = view.resources.as_ref()?;
    let atom_epoch = view.epoch_of_atom(arena_index)?;
    let cross_epoch_requires = |idx: usize| -> Vec<String> {
        let Some(ResourcesNode::Branch {
            meta: PlanMeta { requires, .. },
            ..
        }) = resources.nodes.get(idx).and_then(Option::as_ref)
        else {
            return Vec::new();
        };
        requires
            .iter()
            .filter_map(|r| {
                let dep_epoch = match r {
                    // A key names its atom, wherever in the tree it stands.
                    PlanNodeId::Key(key) => view.epoch_of_atom(view.index_of_atom(key)?)?,
                    item => {
                        let branch_idx = plan_item_index.get(item)?;
                        latest_epoch_by_branch.get(branch_idx).copied()?
                    }
                };
                if dep_epoch >= atom_epoch {
                    return None;
                }
                Some(format!(
                    "{} (epoch {})",
                    plan_node_short_label(r),
                    dep_epoch + 1,
                ))
            })
            .collect()
    };
    let mut parts: Vec<String> = Vec::new();
    for place in places_of_atom(resources, arena_index, parent_of, item_branch) {
        let mut cur = Some(place);
        while let Some(idx) = cur {
            let found = cross_epoch_requires(idx);
            if !found.is_empty() {
                for part in found {
                    if !parts.contains(&part) {
                        parts.push(part);
                    }
                }
                break;
            }
            cur = parent_of.get(&idx).copied();
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("← requires: {}", parts.join(", ")))
    }
}

/// `branch_arena_index -> max epoch of any atom the branch, or an item
/// under it, declares`: an atom under it, or one an item under it shares
/// with an earlier item.
/// Bottom-up: every leaf contributes its own epoch to each of its places
/// and the ancestors of each. One pass over the arena instead of per-row
/// walks; consumed by the requires annotation to resolve `requires: [<id>]`
/// to the epoch the depended-on plan item's atoms ran in.
fn build_latest_epoch_by_branch(
    resources: &lusid_apply_stdio::ResourcesTree,
    view: &AppView,
    parent_of: &HashMap<usize, usize>,
    item_branch: &HashMap<&PlanPath, usize>,
) -> HashMap<usize, usize> {
    let mut out: HashMap<usize, usize> = HashMap::new();
    for (idx, slot) in resources.nodes.iter().enumerate() {
        if !matches!(slot, Some(ResourcesNode::Leaf { .. })) {
            continue;
        }
        let Some(epoch) = view.epoch_of_atom(idx) else {
            continue;
        };
        for_each_branch_counting(resources, idx, parent_of, item_branch, |branch_idx| {
            out.entry(branch_idx)
                .and_modify(|e| *e = (*e).max(epoch))
                .or_insert(epoch);
        });
    }
    out
}

/// Visit every branch that counts the atom at `arena_index` as its own:
/// each of the atom's places and every branch above each. A branch above
/// two places is visited twice, so `visit` folds by something that does
/// not mind, as a maximum does.
fn for_each_branch_counting(
    resources: &lusid_apply_stdio::ResourcesTree,
    arena_index: usize,
    parent_of: &HashMap<usize, usize>,
    item_branch: &HashMap<&PlanPath, usize>,
    mut visit: impl FnMut(usize),
) {
    for place in places_of_atom(resources, arena_index, parent_of, item_branch) {
        let mut cur = Some(place);
        while let Some(branch_idx) = cur {
            visit(branch_idx);
            cur = parent_of.get(&branch_idx).copied();
        }
    }
}

/// Resource epoch a cursor sits inside, resolving Atom/Op cursors through
/// the AppView's per-atom / per-op-epoch mappings. Used by the clamp routine
/// to find a still-visible header in the same section after a collapse.
fn epochs_cursor_epoch(view: &AppView, cursor: EpochsCursor) -> Option<usize> {
    match cursor {
        EpochsCursor::EpochHeader { epoch }
        | EpochsCursor::PhaseHeader { epoch, .. }
        | EpochsCursor::PendingPreview { epoch } => Some(epoch),
        EpochsCursor::Atom { arena_index } => view.epoch_of_atom(arena_index),
        EpochsCursor::Op { epoch_index, .. } => view
            .operation_epoch_meta(epoch_index)
            .map(|m| m.resource_epoch),
    }
}

// --------------------------------------------------------------------------
// Stderr page
// --------------------------------------------------------------------------

fn draw_stderr_page(frame: &mut ratatui::Frame, area: Rect, app: &mut TuiApp) {
    app.stderr_view_height = area.height.saturating_sub(2);

    // Follow-mode pins stderr to the bottom by setting the page's own follow
    // flag. The flag stays true as long as global follow is on; stderr's
    // built-in `g`/`G` toggles still flip it independently when global follow
    // is off.
    if app.follow {
        app.stderr_follow = true;
    }

    let title = if app.stderr_follow {
        "stderr (following)"
    } else {
        "stderr"
    };

    let widget = if app.stderr_buffer.is_empty() {
        Paragraph::new("<no stderr output>")
            .block(Block::default().borders(Borders::ALL).title(title))
            .alignment(Alignment::Left)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(Color::DarkGray))
    } else {
        let stderr = app.stderr_buffer.as_str();
        let scroll = &mut app.stderr_scroll;
        scrolled_pane(stderr, title, area, app.stderr_follow, scroll)
            .style(Style::default().fg(Color::Red))
    };

    frame.render_widget(widget, area);
}

/// The body of a page whose content has not come: `waiting` while the run
/// goes on, and once the run has failed, the error it failed on, since the
/// content never will come.
fn draw_waiting(frame: &mut ratatui::Frame, area: Rect, app: &TuiApp, waiting: &str) {
    let Some((title, text)) = run_failure(app) else {
        draw_placeholder(frame, area, waiting);
        return;
    };
    let widget = Paragraph::new(Text::from(text))
        .block(Block::default().borders(Borders::ALL).title(title))
        .style(Style::default().fg(Color::Red))
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, area);
}

/// How the run failed, as a title and the whole error: a final event's
/// error with its place before it, or that the stream ended with no final
/// event. `None` while the run goes on, until the worker of a stream that
/// ended short is seen to end, and for a run that did not fail.
fn run_failure(app: &TuiApp) -> Option<(String, String)> {
    match &app.app_view.ending {
        Some(RunEnding::Failed { error }) => Some((
            format!("failed ({})", kind_word(&error.kind)),
            placed(&error.kind, &error.message),
        )),
        Some(
            RunEnding::Succeeded { .. }
            | RunEnding::Aborted { .. }
            | RunEnding::NeedsApproval { .. },
        ) => None,
        // No failure of the run's, and still the reason the page's
        // content will not come.
        // What a stream that ended short says is known once its worker
        // is seen to end, or its session to close.
        None if app.stream_ended && !app.child_exited => None,
        None if app.stream_ended && app.end_not_reported => Some((
            "session closed".to_string(),
            SESSION_CLOSED_PAGE.to_string(),
        )),
        None if app.stream_ended && app.came_back => {
            Some(("did not end".to_string(), plain::NOT_ENDED_LINE.to_string()))
        }
        None if app.stream_ended => {
            Some(("failed".to_string(), StreamError::NoFinalEvent.to_string()))
        }
        None => None,
    }
}

fn draw_placeholder(frame: &mut ratatui::Frame, area: Rect, text: &str) {
    let widget = Paragraph::new(Text::from(text))
        .block(Block::default().borders(Borders::ALL))
        .alignment(Alignment::Center);
    frame.render_widget(widget, area);
}

// --------------------------------------------------------------------------
// Helpers
// --------------------------------------------------------------------------

/// Short user-friendly label for a `PlanNodeId`, suitable for tree rows.
/// Unlike `PlanNodeId::Display` (which spells out the full plan path) this
/// returns just the user-authored item id, falling back to `.` for the
/// anonymous root.
fn plan_node_short_label(id: &PlanNodeId) -> String {
    match id {
        PlanNodeId::PlanItem { path, .. } => path.item().to_string(),
        PlanNodeId::SubItem { item_id, .. } => item_id.clone(),
        PlanNodeId::Plan(plan_id) => plan_id.to_string(),
        PlanNodeId::Key(key) => key.to_string(),
    }
}

/// An entry of `requires`, as the details pane lists it.
/// A key reads as the key, as the plan spells it.
fn requirement_label(id: &PlanNodeId) -> String {
    match id {
        PlanNodeId::Key(key) => key.to_string(),
        other => other.render().to_plain_string(),
    }
}

fn plan_meta_short_label(meta: &PlanMeta) -> String {
    meta.id
        .as_ref()
        .map(plan_node_short_label)
        .unwrap_or_else(|| ".".to_string())
}

fn is_branch(view: &AppView, arena_index: usize) -> bool {
    matches!(
        view.resources
            .as_ref()
            .and_then(|t| t.nodes.get(arena_index).and_then(Option::as_ref)),
        Some(ResourcesNode::Branch { .. })
    )
}

/// The badge of an atom, from how far the run has taken it. An atom with
/// no change of which the run leaves something, `left_offline`, is not as
/// wanted, and is not badged as one that is.
fn badge_for_leaf(state: &LeafState, left_offline: Option<&Left>) -> Badge {
    match state {
        LeafState::NoChange { .. } if left_offline.is_some() => Badge::LeftOffline,
        // A probe the run's end left unanswered gave no state: the atom is
        // where one not yet started is.
        LeafState::Planned { .. } | LeafState::ProbeCut { .. } => Badge::Planned,
        // An atom the run leaves out is never probed, and waits for
        // nothing.
        LeafState::LeftOut { .. } => Badge::LeftOut,
        LeafState::Unknown { .. } => Badge::Unknown,
        LeafState::Probing { .. } | LeafState::Probed { .. } => Badge::Running,
        LeafState::NoChange { .. } => Badge::Ok,
        LeafState::Changed { .. } => Badge::Changed,
        LeafState::Failed { .. } | LeafState::ProbeFailed { .. } => Badge::Failed,
    }
}

/// True when a tree row's badge signals a difference worth jumping to.
/// `n`/`N` use this to skip past `Ok`/`Planned`/`Running` while still
/// stopping on collapsed branches whose rollup contains a change.
fn is_change_target(row: &TreeRow) -> bool {
    matches!(row.badge, Badge::Changed | Badge::Failed)
}

/// Epochs-page analogue of [`is_change_target`]. `EpochsRow::badge` is
/// optional (phase headers and `PendingPreview` carry no badge); rows
/// without a badge can never be change targets.
fn is_change_target_epochs(row: &EpochsRow) -> bool {
    matches!(row.badge, Some(Badge::Changed | Badge::Failed))
}

/// `branch_arena_index -> rollup of the badges of every atom the branch, or
/// an item under it, declares`: an atom under it, or one an item under it
/// shares with an earlier item, as [`build_latest_epoch_by_branch`] counts
/// them. A branch with no such atom is absent, and its row reads `Ok`. The
/// rollup precedence in [`palette::rollup`] composes the badges. One pass
/// over the arena per frame instead of a walk per row.
fn build_badge_by_branch(
    resources: &lusid_apply_stdio::ResourcesTree,
    parent_of: &HashMap<usize, usize>,
    item_branch: &HashMap<&PlanPath, usize>,
) -> HashMap<usize, Badge> {
    let mut out: HashMap<usize, Badge> = HashMap::new();
    for (idx, slot) in resources.nodes.iter().enumerate() {
        let Some(ResourcesNode::Leaf {
            state,
            left_offline,
            ..
        }) = slot
        else {
            continue;
        };
        let badge = badge_for_leaf(state, left_offline.as_ref());
        for_each_branch_counting(resources, idx, parent_of, item_branch, |branch_idx| {
            out.entry(branch_idx)
                .and_modify(|b| *b = rollup(*b, badge))
                .or_insert(badge);
        });
    }
    out
}

/// Visit every descendant leaf under the branch at `arena_index` in arena
/// order, with its atom's key.
fn walk_branch_leaves<F: FnMut(&AtomKey, &LeafState)>(
    resources: &lusid_apply_stdio::ResourcesTree,
    arena_index: usize,
    visited: &mut HashSet<usize>,
    visit: &mut F,
) {
    if !visited.insert(arena_index) {
        return;
    }
    let Some(slot) = resources.nodes.get(arena_index).and_then(Option::as_ref) else {
        return;
    };
    match slot {
        ResourcesNode::Branch { children, .. } => {
            for &child in children {
                walk_branch_leaves(resources, child, visited, visit);
            }
        }
        ResourcesNode::Leaf { key, state, .. } => visit(key, state),
    }
}

// --------------------------------------------------------------------------
// Tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Duration;

    use lusid_apply_stdio::{
        AbortedAt, AbortedBy, AppUpdate, AtomAnswer, ChangeSet, ConflictPlace, Difference,
        FiredHandler, PackageDifference, RunError, RunKind, RunName, RunStart, STREAM_VERSION,
        Sequenced, SourcePosition, SourceSpan, ToldBy, Unapproved,
    };
    use lusid_operation::operations::file::FilePath;
    use lusid_plan::{Atom, PlanId, PlanMeta, PlanNodeId, PlanTree, SubItemScope};
    use lusid_resource::{
        Resource, ResourceState, VersionStep,
        file::{FileResource, FileState},
    };
    use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
    use ratatui::buffer::Cell;
    use ratatui::layout::{Position, Size};
    use tokio::io::DuplexStream;
    use tokio::sync::mpsc::UnboundedSender;
    use tokio::sync::{oneshot, watch};

    use super::*;
    use crate::test_stream::{SUCCEEDED_LINE, version_line};

    fn pi_id(item: &str) -> PlanNodeId {
        PlanNodeId::PlanItem {
            path: item.parse().expect("the test's id is one"),
            plan_id: PlanId::Path(PathBuf::from("plan.lusid")),
        }
    }

    /// The key of the atom [`resource_leaf`] makes for `path`.
    fn key(path: &str) -> AtomKey {
        AtomKey::new("file", path)
    }

    /// The epochs a `PipelineInfo` holds: each atom [`resource_leaf`] makes,
    /// by its path, with its epoch.
    fn epochs_of<const N: usize>(atoms: [(&str, usize); N]) -> BTreeMap<AtomKey, usize> {
        atoms
            .into_iter()
            .map(|(path, epoch)| (key(path), epoch))
            .collect()
    }

    fn resource_leaf(path: &str) -> PlanTree<Atom> {
        let resource = Resource::File(FileResource::Present {
            mode: None,
            owner: Default::default(),
            path: FilePath::new(path),
            sudo: false,
        });
        PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: Atom::of(resource, "item".parse().expect("the test's path is one")),
        }
    }

    /// The badge of the branch at `arena_index`, as its row reads it.
    fn rollup_for_branch(
        resources: &lusid_apply_stdio::ResourcesTree,
        arena_index: usize,
    ) -> Badge {
        let parent_of = build_parent_of_resources(resources);
        let item_branch = build_item_branch_index(resources);
        build_badge_by_branch(resources, &parent_of, &item_branch)
            .get(&arena_index)
            .copied()
            .unwrap_or(Badge::Ok)
    }

    fn view_with_two_branches() -> AppView {
        AppView::default()
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode {
                tree: two_branches(),
            })
            .unwrap()
    }

    /// The tree of the items `alpha`, with the files `/a/1` and `/a/2`,
    /// and `beta`, with the file `/b/1`. Its arena: 0=root, 1=alpha,
    /// 2=/a/1, 3=/a/2, 4=beta, 5=/b/1.
    fn two_branches() -> PlanTree<Atom> {
        let alpha = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("alpha")),
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/a/1"), resource_leaf("/a/2")],
        };
        let beta = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("beta")),
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/b/1")],
        };
        PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![alpha, beta],
        }
    }

    #[test]
    fn short_label_drops_path_noise() {
        let id = pi_id("nginx-config");
        assert_eq!(plan_node_short_label(&id), "nginx-config");
        let sub = PlanNodeId::SubItem {
            scope: SubItemScope::Atoms("nginx-config".parse().expect("the test's id is one")),
            item_id: "file".into(),
        };
        assert_eq!(plan_node_short_label(&sub), "file");
    }

    #[test]
    fn anonymous_branch_short_label_is_dot() {
        let meta = PlanMeta::default();
        assert_eq!(plan_meta_short_label(&meta), ".");
    }

    #[test]
    fn rollup_combines_child_badges() {
        // Two planned leaves -> branch is Planned.
        let view = view_with_two_branches();
        let resources = view.resources.as_ref().unwrap();
        // Arena: 0=root, 1=alpha, 2=/a/1, 3=/a/2, 4=beta, 5=/b/1
        assert_eq!(rollup_for_branch(resources, 1), Badge::Planned);
        assert_eq!(rollup_for_branch(resources, 0), Badge::Planned);
    }

    #[test]
    fn rollup_escalates_on_running_child() {
        let view = view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap();
        let resources = view.resources.as_ref().unwrap();
        assert_eq!(rollup_for_branch(resources, 1), Badge::Running);
        // Sibling branch beta untouched.
        assert_eq!(rollup_for_branch(resources, 4), Badge::Planned);
        // Root inherits Running from alpha.
        assert_eq!(rollup_for_branch(resources, 0), Badge::Running);
    }

    #[test]
    fn rollup_changed_beats_ok() {
        let view = view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/1"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/1"),
                change: None,
            })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/2") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/2"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/2"),
                change: Some(lusid_resource::ResourceChange::Apt(
                    lusid_resource::apt::AptChange::Install {
                        package: "nginx".into(),
                    },
                )),
            })
            .unwrap();
        let resources = view.resources.as_ref().unwrap();
        assert_eq!(rollup_for_branch(resources, 1), Badge::Changed);
    }

    /// `Failed` on one atom dominates `Ok` on its sibling: rollup precedence
    /// is `Failed > Running > Changed > Ok > Planned`, so a branch with one
    /// failed apply renders as Failed regardless of how well its siblings
    /// did.
    #[test]
    fn rollup_failed_beats_ok() {
        let view = view_with_two_branches()
            // Atom 2 -> NoChange (Ok).
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/1"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/1"),
                change: None,
            })
            .unwrap()
            // Atom 3 -> Changed -> Failed.
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/2") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/2"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/2"),
                change: Some(lusid_resource::ResourceChange::Apt(
                    lusid_resource::apt::AptChange::Install {
                        package: "nginx".into(),
                    },
                )),
            })
            .unwrap()
            .update(AppUpdate::OperationsNode {
                atom: key("/a/2"),
                operations: PlanTree::Leaf {
                    meta: PlanMeta::default(),
                    node: lusid_operation::Operation::Command(
                        lusid_operation::operations::command::CommandOperation {
                            command: "true".into(),
                            executor: lusid_operation::operations::command::CommandExecutor::Shell,
                            sudo: false,
                        },
                    ),
                },
            })
            .unwrap()
            .update(AppUpdate::ResourceApplyFailed {
                atom: key("/a/2"),
                error: "boom".into(),
            })
            .unwrap();
        let resources = view.resources.as_ref().unwrap();
        assert_eq!(rollup_for_branch(resources, 1), Badge::Failed);
    }

    /// A run that ended on the probe of atom 2, with atom 3 of the same
    /// epoch sent its start and no answer.
    fn view_ended_on_a_failed_probe() -> AppView {
        view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/2") })
            .unwrap()
            .update(AppUpdate::RunEnded(RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::Probe { atom: key("/a/1") },
                    message: "no such program\nsecond line".into(),
                },
            }))
            .unwrap()
    }

    /// An atom whose probe failed is drawn as one whose operation failed,
    /// and an atom whose probe was left unanswered is drawn as not started:
    /// neither failed nor running.
    #[test]
    fn a_failed_probe_is_badged_failed_and_a_probe_left_unanswered_is_not() {
        let view = view_ended_on_a_failed_probe();
        let resources = view.resources.as_ref().unwrap();
        // Arena: 0=root, 1=alpha, 2=/a/1, 3=/a/2, 4=beta, 5=/b/1
        assert_eq!(
            badge_for_leaf(leaf_at(&view, 2).unwrap(), None),
            Badge::Failed
        );
        assert_eq!(
            badge_for_leaf(leaf_at(&view, 3).unwrap(), None),
            Badge::Planned
        );
        assert_eq!(rollup_for_branch(resources, 1), Badge::Failed);
        assert_eq!(rollup_for_branch(resources, 4), Badge::Planned);
    }

    #[test]
    fn detail_for_a_failed_probe_shows_its_error_and_for_one_cut_short_says_so() {
        let view = view_ended_on_a_failed_probe();
        let palette = RenderPalette::default();
        let detail = |index| {
            text_to_plain(&detail_for_node(
                &view,
                index,
                &palette,
                DiffOptions::default(),
            ))
        };

        let failed = detail(2);
        assert!(failed.contains("Probe failed"), "rendered:\n{failed}");
        assert!(
            failed.contains("Error") && failed.contains("no such program\nsecond line"),
            "the whole error under its header; rendered:\n{failed}"
        );

        let cut = detail(3);
        assert!(cut.contains("No answer"), "rendered:\n{cut}");
        assert!(!cut.contains("Error"), "rendered:\n{cut}");
        assert!(!cut.contains("Probing"), "rendered:\n{cut}");
    }

    #[test]
    fn filter_dims_non_matches_without_removing() {
        let view = view_with_two_branches();
        let mut state = TreePageState::new();
        state.filter = "beta".into();
        let rows = build_visible_rows(&view, &state);
        let labels: Vec<(String, bool)> = rows.iter().map(|r| (r.label.clone(), r.dim)).collect();
        // Every branch + leaf is present; only "beta" branch and its leaf are
        // un-dimmed (substring match).
        assert!(labels.iter().any(|(l, d)| l == "beta" && !*d));
        assert!(labels.iter().any(|(l, d)| l == "alpha" && *d));
    }

    #[test]
    fn show_unchanged_false_hides_ok_leaves() {
        let view = view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/1"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/1"),
                change: None,
            })
            .unwrap();
        let mut state = TreePageState::new();
        state.show_unchanged = false;
        let rows = build_visible_rows(&view, &state);
        // The Ok leaf at arena index 2 is hidden; the others remain.
        assert!(rows.iter().all(|r| r.arena_index != 2));
        assert!(rows.iter().any(|r| r.arena_index == 3));
    }

    /// The atom has no change, and the run leaves something of it: it is
    /// not as wanted, so it is not badged or hidden as one that is, and
    /// its detail says what is left.
    #[test]
    fn an_atom_with_no_change_of_which_the_run_leaves_something_offline_is_not_shown_as_ok() {
        let view = view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/1"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceLeftOffline {
                atom: key("/a/1"),
                left: Left::Start,
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/1"),
                change: None,
            })
            .unwrap();
        let mut state = TreePageState::new();
        state.show_unchanged = false;
        let rows = build_visible_rows(&view, &state);
        let row = rows
            .iter()
            .find(|row| row.arena_index == 2)
            .expect("the atom's row is shown");
        assert_eq!(row.badge, Badge::LeftOffline);
        assert_eq!(
            rollup_for_branch(view.resources.as_ref().unwrap(), 1),
            Badge::LeftOffline
        );

        let detail = text_to_plain(&detail_for_node(
            &view,
            2,
            &RenderPalette::default(),
            DiffOptions::default(),
        ));
        assert!(
            detail
                .contains("Left (not started: nothing can start on a machine that is not booted)"),
            "rendered:\n{detail}"
        );
    }

    /// A filter that doesn't match anything still leaves every row visible
    /// (just dimmed). Navigation must keep working — `build_visible_rows`
    /// returns the full set so j/k still finds rows to land on.
    #[test]
    fn filter_with_no_match_dims_all_but_keeps_rows() {
        let view = view_with_two_branches();
        let mut state = TreePageState::new();
        state.filter = "no-such-id".into();
        let rows = build_visible_rows(&view, &state);
        assert!(!rows.is_empty(), "rows must remain navigable");
        assert!(rows.iter().all(|r| r.dim), "every row dimmed");
    }

    // ------------------------------------------------------------------
    // Epochs page
    // ------------------------------------------------------------------

    fn command_op(label: &str) -> lusid_operation::Operation {
        use lusid_operation::operations::command::{CommandExecutor, CommandOperation};
        lusid_operation::Operation::Command(CommandOperation {
            command: label.into(),
            executor: CommandExecutor::Shell,
            sudo: false,
        })
    }

    /// Three-leaf view with `PipelineInfo` populating `atom_epoch`. Leaves at
    /// arena indices 2, 3, 5; epochs 0, 0, 1 respectively (alpha's leaves in
    /// epoch 0, beta's leaf in epoch 1).
    fn epochs_view() -> AppView {
        let view = view_with_two_branches();
        let atom_epoch = epochs_of([("/a/1", 0), ("/a/2", 0), ("/b/1", 1)]);
        view.update(AppUpdate::PipelineInfo {
            resource_epochs_total: 2,
            atom_epoch,
        })
        .unwrap()
    }

    #[test]
    fn epochs_rows_render_a_section_per_resource_epoch() {
        let view = epochs_view();
        let state = EpochsPageState::default();
        let rows = build_epochs_rows(&view, None, &state);

        let headers: Vec<usize> = rows
            .iter()
            .filter_map(|r| match r.cursor {
                EpochsCursor::EpochHeader { epoch } => Some(epoch),
                _ => None,
            })
            .collect();
        assert_eq!(headers, vec![0, 1]);

        let atoms_epoch_0: Vec<usize> = rows
            .iter()
            .filter_map(|r| match r.cursor {
                EpochsCursor::Atom { arena_index } => Some(arena_index),
                _ => None,
            })
            .filter(|i| matches!(i, 2 | 3))
            .collect();
        assert_eq!(atoms_epoch_0, vec![2, 3]);
    }

    /// Before any op events arrive, no phase headers are emitted. Operators
    /// only see the section's atoms; the "Plan Operations" / "Change Event
    /// Operations" labels appear once their respective ops materialise.
    #[test]
    fn epochs_rows_suppress_phase_headers_until_ops_arrive() {
        let view = epochs_view();
        let state = EpochsPageState::default();
        let rows = build_epochs_rows(&view, None, &state);
        assert!(
            rows.iter()
                .all(|r| !matches!(r.cursor, EpochsCursor::PhaseHeader { .. })),
            "no phase headers should be present before ops arrive: {:?}",
            rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
        );
    }

    /// The change-phase header (re-labelled "Plan Operations") appears only
    /// once the first op event for that epoch arrives.
    #[test]
    fn epochs_rows_emit_plan_operations_header_after_change_phase_op() {
        let view = epochs_view()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("op-a")],
            })
            .unwrap();
        let rows = build_epochs_rows(&view, None, &EpochsPageState::default());
        let header = rows
            .iter()
            .find(|r| {
                matches!(
                    r.cursor,
                    EpochsCursor::PhaseHeader {
                        epoch: 0,
                        phase: Phase::Change
                    }
                )
            })
            .expect("plan operations header");
        assert!(
            header.label.starts_with("Plan Operations"),
            "label: {}",
            header.label
        );
        // Epoch 1 has no change-phase ops yet - so still no header there.
        assert!(
            !rows.iter().any(|r| matches!(
                r.cursor,
                EpochsCursor::PhaseHeader {
                    epoch: 1,
                    phase: Phase::Change,
                }
            )),
            "epoch 1 should still suppress its change-phase header",
        );
    }

    /// The on-change-phase header is labelled "Change Event Operations" and
    /// only appears once a handler op event arrives. An empty on-change
    /// phase produces no synthetic annotation row; the header is suppressed
    /// entirely.
    #[test]
    fn epochs_rows_emit_change_event_operations_header_after_on_change_phase_op() {
        let view = epochs_view()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::OnChange,
                operations: vec![command_op("reload")],
            })
            .unwrap();
        let rows = build_epochs_rows(&view, None, &EpochsPageState::default());
        let header = rows
            .iter()
            .find(|r| {
                matches!(
                    r.cursor,
                    EpochsCursor::PhaseHeader {
                        epoch: 0,
                        phase: Phase::OnChange
                    }
                )
            })
            .expect("change event operations header");
        assert!(
            header.label.starts_with("Change Event Operations"),
            "label: {}",
            header.label
        );
        assert!(
            !rows
                .iter()
                .any(|r| r.label.contains("no on_change handlers fired")),
            "empty on-change phase must not synthesise an annotation row",
        );
    }

    /// Collapsing an epoch header strips the section's atoms and phase rows
    /// from the visible list - only the header itself remains.
    #[test]
    fn epochs_collapse_hides_section_body() {
        let view = epochs_view();
        let mut state = EpochsPageState::default();
        state.collapsed.insert(0);
        let rows = build_epochs_rows(&view, None, &state);
        // Epoch 0's body should be gone; epoch 1's body should remain.
        let epoch_0_atoms = rows
            .iter()
            .any(|r| matches!(r.cursor, EpochsCursor::Atom { arena_index: 2 | 3 }));
        assert!(!epoch_0_atoms, "epoch 0's atoms hidden");
        let epoch_1_atoms = rows
            .iter()
            .any(|r| matches!(r.cursor, EpochsCursor::Atom { arena_index: 5 }));
        assert!(epoch_1_atoms, "epoch 1's atoms still visible");
    }

    #[test]
    fn epochs_change_phase_op_rows_appear_under_phase_header() {
        let view = epochs_view()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("op-a"), command_op("op-b")],
            })
            .unwrap();
        let state = EpochsPageState::default();
        let rows = build_epochs_rows(&view, None, &state);
        // Change-phase op events should appear directly after the
        // change-phase header. (The on-change-phase header is suppressed since
        // no on-change-phase ops have arrived.)
        let change_phase_header_pos = rows
            .iter()
            .position(|r| {
                matches!(
                    r.cursor,
                    EpochsCursor::PhaseHeader {
                        epoch: 0,
                        phase: Phase::Change
                    }
                )
            })
            .expect("change-phase header");
        // Walk forward from the change-phase header collecting Op rows; stop
        // at the next non-Op row (the next epoch header).
        let ops_after: Vec<&EpochsRow> = rows[change_phase_header_pos + 1..]
            .iter()
            .take_while(|r| matches!(r.cursor, EpochsCursor::Op { .. }))
            .collect();
        assert_eq!(ops_after.len(), 2);
    }

    /// On-change-phase handlers must surface under the epoch that scheduled
    /// them, not under some other epoch. The wire ships `resource_epoch` per
    /// `OperationsApplyEpochAdded` event; the page groups by that field.
    #[test]
    fn epochs_on_change_phase_handlers_land_under_their_resource_epoch() {
        let view = epochs_view()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 1,
                phase: Phase::OnChange,
                operations: vec![command_op("reload-nginx")],
            })
            .unwrap();
        let state = EpochsPageState::default();
        let rows = build_epochs_rows(&view, None, &state);
        // The handler op should sit under epoch 1's on-change-phase section,
        // after epoch 1's "Change Event Operations" header. Epoch 0 has no
        // on-change-phase ops so its header is suppressed entirely.
        let mut current_epoch = None;
        let mut current_phase = None;
        for row in &rows {
            match row.cursor {
                EpochsCursor::EpochHeader { epoch } => current_epoch = Some(epoch),
                EpochsCursor::PhaseHeader { phase, .. } => current_phase = Some(phase),
                EpochsCursor::Op { .. } => {
                    assert_eq!(current_epoch, Some(1));
                    assert_eq!(current_phase, Some(Phase::OnChange));
                }
                _ => {}
            }
        }
    }

    /// An atom whose parent branch declares `requires: [<id>]` must render
    /// the `← requires: <id> (epoch K)` annotation when the id resolves to a
    /// branch in an earlier epoch.
    #[test]
    fn epochs_atom_row_shows_requires_annotation_across_epochs() {
        let upstream = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("install")),
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/install")],
        };
        let downstream = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("reload")),
                requires: vec![pi_id("install")],
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/reload")],
        };
        let root = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![upstream, downstream],
        };
        // Arena: 0=root, 1=install branch, 2=/install leaf, 3=reload branch, 4=/reload leaf.
        let atom_epoch = epochs_of([("/install", 0), ("/reload", 1)]);
        let view = AppView::default()
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode { tree: root })
            .unwrap()
            .update(AppUpdate::PipelineInfo {
                resource_epochs_total: 2,
                atom_epoch,
            })
            .unwrap();
        let state = EpochsPageState::default();
        let rows = build_epochs_rows(&view, None, &state);
        let reload_row = rows
            .iter()
            .find(|r| matches!(r.cursor, EpochsCursor::Atom { arena_index: 4 }))
            .expect("reload atom row");
        let ann = reload_row.annotation.as_ref().expect("annotation present");
        assert!(ann.contains("install"), "annotation: {ann}");
        // Epoch numbers in operator-facing text are 1-based to match the
        // header strip; the upstream `install` plan-item ran in 0-based
        // epoch 0, displayed as `epoch 1`.
        assert!(ann.contains("epoch 1"), "annotation: {ann}");
    }

    /// An entry of `requires` that is a key names an atom, which may stand
    /// under any branch. The annotation names the key and that atom's
    /// epoch.
    #[test]
    fn epochs_atom_row_shows_requires_annotation_for_an_entry_that_is_a_key() {
        let upstream = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("install")),
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/install")],
        };
        let downstream = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("reload")),
                requires: vec![PlanNodeId::Key(key("/install"))],
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/reload")],
        };
        let root = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![upstream, downstream],
        };
        // Arena: 0=root, 1=install branch, 2=/install leaf, 3=reload branch, 4=/reload leaf.
        let atom_epoch = epochs_of([("/install", 0), ("/reload", 1)]);
        let view = AppView::default()
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode { tree: root })
            .unwrap()
            .update(AppUpdate::PipelineInfo {
                resource_epochs_total: 2,
                atom_epoch,
            })
            .unwrap();
        let rows = build_epochs_rows(&view, None, &EpochsPageState::default());
        let reload_row = rows
            .iter()
            .find(|r| matches!(r.cursor, EpochsCursor::Atom { arena_index: 4 }))
            .expect("reload atom row");
        assert_eq!(
            reload_row.annotation.as_deref(),
            Some("← requires: file:/install (epoch 1)")
        );
    }

    /// Header rows must use 1-based epoch numbers (`Epoch K/N`) to match the
    /// global header strip's `epoch K/N` and avoid mixing conventions.
    #[test]
    fn epochs_header_label_uses_one_based_numbering() {
        let view = epochs_view();
        let state = EpochsPageState::default();
        let rows = build_epochs_rows(&view, None, &state);
        let labels: Vec<&str> = rows
            .iter()
            .filter(|r| matches!(r.cursor, EpochsCursor::EpochHeader { .. }))
            .map(|r| r.label.as_str())
            .collect();
        assert!(
            labels.iter().any(|l| l.starts_with("Epoch 1/2")),
            "labels: {labels:?}",
        );
        assert!(
            labels.iter().any(|l| l.starts_with("Epoch 2/2")),
            "labels: {labels:?}",
        );
    }

    #[test]
    fn epochs_collapse_clamps_selection_to_remaining_header() {
        let view = epochs_view();
        let mut app = TuiApp::new("test".into());
        app.app_view = view;
        // Atom 5 lives in epoch 1 (see `epochs_view`); collapsing epoch 1
        // hides it and the clamp must land on epoch 1's header, not bounce
        // back to the first row (epoch 0's header).
        app.epochs.selected = Some(EpochsCursor::Atom { arena_index: 5 });

        app.epochs.collapsed.insert(1);
        app.clamp_epochs_selection_to_visible();
        assert_eq!(
            app.epochs.selected,
            Some(EpochsCursor::EpochHeader { epoch: 1 }),
        );
    }

    /// An empty resource epoch (no atoms map to it) is valid and must still
    /// render its header. Phase headers stay suppressed because no ops have
    /// arrived for them.
    #[test]
    fn epochs_empty_resource_epoch_still_renders_section() {
        let view = view_with_two_branches();
        let atom_epoch = epochs_of([("/a/1", 0), ("/a/2", 0), ("/b/1", 0)]);
        let view = view
            .update(AppUpdate::PipelineInfo {
                resource_epochs_total: 2,
                atom_epoch,
            })
            .unwrap();
        let state = EpochsPageState::default();
        let rows = build_epochs_rows(&view, None, &state);

        // Epoch 1's header is present even though no atoms land in it.
        let epoch_1_header = rows
            .iter()
            .find(|r| matches!(r.cursor, EpochsCursor::EpochHeader { epoch: 1 }))
            .expect("epoch 1 header");
        assert!(
            epoch_1_header.label.contains("0 atoms"),
            "label: {}",
            epoch_1_header.label,
        );
        // No atom rows under epoch 1.
        let atom_rows_in_1 = rows
            .iter()
            .filter(|r| matches!(r.cursor, EpochsCursor::Atom { arena_index } if [2,3,5].contains(&arena_index) && view.epoch_of_atom(arena_index) == Some(1)))
            .count();
        assert_eq!(atom_rows_in_1, 0);
        // No phase headers yet for either epoch - no ops have arrived.
        assert!(
            rows.iter()
                .all(|r| !matches!(r.cursor, EpochsCursor::PhaseHeader { .. })),
        );
    }

    /// A `requires` edge that resolves to the same epoch (or later) adds no
    /// signal about why this atom ran where it did - the annotation is
    /// reserved for cross-epoch edges per the spec.
    #[test]
    fn epochs_same_epoch_requires_does_not_annotate() {
        let a = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("a")),
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/a")],
        };
        let b = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("b")),
                requires: vec![pi_id("a")],
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/b")],
        };
        let root = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![a, b],
        };
        // Both atoms in epoch 0.
        let atom_epoch = epochs_of([("/a", 0), ("/b", 0)]);
        let view = AppView::default()
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode { tree: root })
            .unwrap()
            .update(AppUpdate::PipelineInfo {
                resource_epochs_total: 1,
                atom_epoch,
            })
            .unwrap();
        let state = EpochsPageState::default();
        let rows = build_epochs_rows(&view, None, &state);
        let b_row = rows
            .iter()
            .find(|r| matches!(r.cursor, EpochsCursor::Atom { arena_index: 4 }))
            .expect("b atom row");
        assert!(
            b_row.annotation.is_none(),
            "annotation: {:?}",
            b_row.annotation
        );
    }

    /// Without `PipelineInfo`, the Epochs page can't know how many epochs
    /// exist - the row list must be empty so the renderer falls through to
    /// the "waiting for pipeline info" placeholder.
    #[test]
    fn epochs_rows_empty_until_pipeline_info_arrives() {
        let view = view_with_two_branches();
        let state = EpochsPageState::default();
        assert!(build_epochs_rows(&view, None, &state).is_empty());
    }

    /// An epoch's ask, with `atoms_changed` changes and `handlers` items'
    /// handlers due, each of which fires for no atom of its own.
    fn empty_summary(atoms_changed: usize, handlers: usize) -> lusid_apply_stdio::EpochSummary {
        let fired = |n: usize| FiredHandler {
            item: format!("item{n}").parse().expect("a path"),
            atoms: vec![],
            operations: vec![],
            left_offline: vec![],
            owed: None,
        };
        lusid_apply_stdio::EpochSummary {
            ask: lusid_apply_stdio::EpochAsk::Epoch,
            atoms_total: 0,
            atoms_changed,
            handlers: (0..handlers).map(fired).collect(),
            change_labels: vec![],
            truncated_count: 0,
        }
    }

    /// `EpochReady` for an epoch surfaces a `PendingPreview` row right after
    /// that epoch's header, showing the summary's change/handler counts.
    /// Other epochs remain preview-free.
    #[test]
    fn epochs_rows_show_pending_preview_under_awaiting_epoch() {
        let view = epochs_view();
        let pending = (1, token_of(1), empty_summary(3, 2));
        let rows = build_epochs_rows(&view, Some(&pending), &EpochsPageState::default());

        let preview_pos = rows
            .iter()
            .position(|r| matches!(r.cursor, EpochsCursor::PendingPreview { epoch: 1 }))
            .expect("pending preview row");
        let header_pos = rows
            .iter()
            .position(|r| matches!(r.cursor, EpochsCursor::EpochHeader { epoch: 1 }))
            .expect("epoch 1 header");
        assert_eq!(
            preview_pos,
            header_pos + 1,
            "pending preview must sit directly under the awaiting epoch's header",
        );

        let preview = &rows[preview_pos];
        assert!(
            preview.label.contains("3 atom changes") && preview.label.contains("2 handlers"),
            "label: {}",
            preview.label
        );

        assert!(
            !rows
                .iter()
                .any(|r| matches!(r.cursor, EpochsCursor::PendingPreview { epoch: 0 })),
            "no pending preview for non-pending epoch 0",
        );
    }

    /// `j`/`k` and friends must skip the non-selectable `PendingPreview`
    /// cursor so it never lands as the selected row.
    #[test]
    fn epochs_move_skips_pending_preview_cursor() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::EpochReady {
            resource_epoch: 0,
            token: token_of(0),
            summary: empty_summary(1, 0),
        })
        .unwrap();
        // Park selection on epoch 0's header; the next visible row is the
        // PendingPreview, which `epochs_move` must hop over.
        app.epochs.selected = Some(EpochsCursor::EpochHeader { epoch: 0 });
        app.epochs_move(1);
        assert!(
            !matches!(
                app.epochs.selected,
                Some(EpochsCursor::PendingPreview { .. })
            ),
            "selection landed on PendingPreview: {:?}",
            app.epochs.selected,
        );
        // Specifically: with epoch 0's atoms in arena indices 2 & 3, the next
        // navigable row is the first atom.
        assert!(matches!(
            app.epochs.selected,
            Some(EpochsCursor::Atom { arena_index: 2 })
        ));
    }

    /// `gg`/`G` (jump-first / jump-last) must also avoid the non-selectable
    /// `PendingPreview` cursor.
    #[test]
    fn epochs_jump_skips_pending_preview() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::EpochReady {
            resource_epoch: 0,
            token: token_of(0),
            summary: empty_summary(1, 0),
        })
        .unwrap();
        // First row is the epoch 0 header, then PendingPreview - the jump
        // would otherwise land on it.
        app.epochs_jump_first();
        assert!(matches!(
            app.epochs.selected,
            Some(EpochsCursor::EpochHeader { epoch: 0 })
        ));
        // `G` lands on the last row, which in this view is no
        // PendingPreview.
        let last = app.epochs_rows().last().expect("the view has rows").cursor;
        assert!(!matches!(last, EpochsCursor::PendingPreview { .. }));
        assert_ne!(
            app.epochs.selected,
            Some(last),
            "the last row is not the first"
        );
        app.handle_event_epochs(KeyCode::Char('G'));
        assert_eq!(app.epochs.selected, Some(last));
    }

    /// Op rows must derive their badge from the live `OperationView` so the
    /// epochs page tracks running/complete/failed state during apply.
    #[test]
    fn epochs_op_badge_reflects_operation_view_state() {
        let view = epochs_view()
            .update(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("op-x"), command_op("op-y")],
            })
            .unwrap()
            .update(AppUpdate::OperationApplyStart { index: (0, 0) })
            .unwrap()
            .update(AppUpdate::OperationApplyComplete {
                index: (0, 1),
                error: Some("boom".into()),
            })
            .unwrap();
        let state = EpochsPageState::default();
        let rows = build_epochs_rows(&view, None, &state);
        let op_rows: Vec<&EpochsRow> = rows
            .iter()
            .filter(|r| matches!(r.cursor, EpochsCursor::Op { .. }))
            .collect();
        assert_eq!(op_rows.len(), 2);
        assert_eq!(op_rows[0].badge, Some(Badge::Running));
        assert_eq!(op_rows[1].badge, Some(Badge::Failed));
    }

    // ------------------------------------------------------------------
    // n / N jump-to-change
    // ------------------------------------------------------------------

    /// A view with a Changed leaf at arena index 3 and an Ok leaf at arena
    /// index 2. Branch alpha (index 1) rolls up Changed (mix of Ok and
    /// Changed children); branch beta (4) and its leaf (5) stay Planned.
    fn view_with_one_change() -> AppView {
        view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/1"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/1"),
                change: None,
            })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/2") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/2"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/2"),
                change: Some(lusid_resource::ResourceChange::Apt(
                    lusid_resource::apt::AptChange::Install {
                        package: "nginx".into(),
                    },
                )),
            })
            .unwrap()
    }

    /// Pressing `n` from the root walks forward to the first change-bearing
    /// row. With `view_with_one_change`, alpha (arena 1) rolls up Changed,
    /// so it gets selected before alpha's `/a/2` leaf (the actual change).
    #[test]
    fn tree_n_jumps_to_first_change_target() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_one_change();
        app.tree.selected = Some(0);

        app.handle_event_tree(KeyCode::Char('n'));

        assert_eq!(app.tree.selected, Some(1), "alpha branch rolls up Changed");
        assert!(app.tree.toast.is_none());
    }

    /// From the Changed branch itself, `n` descends into the first Changed
    /// descendant - alpha's `/a/2` at arena index 3. The Ok leaf at index 2
    /// is skipped.
    #[test]
    fn tree_n_skips_ok_leaves() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_one_change();
        app.tree.selected = Some(1);

        app.handle_event_tree(KeyCode::Char('n'));

        assert_eq!(app.tree.selected, Some(3));
        assert!(app.tree.toast.is_none());
    }

    /// Past the last change-bearing row, `n` is a no-op: selection stays
    /// and the footer toast surfaces.
    #[test]
    fn tree_n_past_last_change_sets_toast() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_one_change();
        app.tree.selected = Some(3);

        app.handle_event_tree(KeyCode::Char('n'));

        assert_eq!(app.tree.selected, Some(3));
        assert_eq!(app.tree.toast.as_deref(), Some("no more changes"));
    }

    /// `N` walks the same set in reverse. From `/a/2` (arena 3), the
    /// previous change target is alpha (arena 1).
    #[test]
    fn tree_capital_n_walks_backward() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_one_change();
        app.tree.selected = Some(3);

        app.handle_event_tree(KeyCode::Char('N'));

        assert_eq!(app.tree.selected, Some(1));
        assert!(app.tree.toast.is_none());
    }

    /// All leaves Planned (no changes anywhere); `n` is a no-op and the
    /// toast appears so the operator isn't left wondering whether the key
    /// did anything.
    #[test]
    fn tree_n_with_no_changes_sets_toast() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_two_branches();
        app.tree.selected = Some(0);

        app.handle_event_tree(KeyCode::Char('n'));

        assert_eq!(app.tree.selected, Some(0));
        assert_eq!(app.tree.toast.as_deref(), Some("no more changes"));
    }

    /// Any subsequent keypress clears the prior `n`/`N` toast; it's a
    /// one-shot indicator, not a sticky message.
    #[test]
    fn tree_toast_clears_on_next_keypress() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_two_branches();
        app.tree.selected = Some(0);

        app.handle_event_tree(KeyCode::Char('n'));
        assert!(app.tree.toast.is_some());

        app.handle_event_tree(KeyCode::Char('j'));
        assert!(app.tree.toast.is_none());
    }

    // ------------------------------------------------------------------
    // n/N: walk to next/prev change (Epochs page)
    // ------------------------------------------------------------------

    /// Add `PipelineInfo` to `view_with_one_change` so the Epochs page has
    /// something to render. Atom 3 (`/a/2`) lives in epoch 0 and is Changed;
    /// every other atom is Ok or Planned.
    fn epochs_view_with_one_change() -> AppView {
        let atom_epoch = epochs_of([("/a/1", 0), ("/a/2", 0), ("/b/1", 1)]);
        view_with_one_change()
            .update(AppUpdate::PipelineInfo {
                resource_epochs_total: 2,
                atom_epoch,
            })
            .unwrap()
    }

    /// `n` from the epoch-0 header advances to the Changed atom inside it
    /// (the header itself is the current selection, so the search starts
    /// past it).
    #[test]
    fn epochs_n_advances_past_header_to_changed_atom() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view_with_one_change();
        app.epochs.selected = Some(EpochsCursor::EpochHeader { epoch: 0 });

        app.handle_event_epochs(KeyCode::Char('n'));

        assert_eq!(
            app.epochs.selected,
            Some(EpochsCursor::Atom { arena_index: 3 }),
        );
        assert!(app.epochs.toast.is_none());
    }

    /// With no current selection, `n` lands on the first change-target row.
    /// Epoch 0's header rolls up Changed, so it's the first match.
    #[test]
    fn epochs_n_with_no_selection_jumps_to_first_change_target() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view_with_one_change();
        app.epochs.selected = None;

        app.handle_event_epochs(KeyCode::Char('n'));

        assert_eq!(
            app.epochs.selected,
            Some(EpochsCursor::EpochHeader { epoch: 0 }),
        );
        assert!(app.epochs.toast.is_none());
    }

    /// Past the last change-bearing row, `n` is a no-op: selection stays
    /// and the footer toast surfaces.
    #[test]
    fn epochs_n_past_last_change_sets_toast() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view_with_one_change();
        app.epochs.selected = Some(EpochsCursor::Atom { arena_index: 3 });

        app.handle_event_epochs(KeyCode::Char('n'));

        assert_eq!(
            app.epochs.selected,
            Some(EpochsCursor::Atom { arena_index: 3 }),
        );
        assert_eq!(app.epochs.toast.as_deref(), Some("no more changes"));
    }

    /// `N` walks the same set in reverse. From Atom 3, the previous change
    /// target is the epoch-0 header (the rollup).
    #[test]
    fn epochs_capital_n_walks_backward() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view_with_one_change();
        app.epochs.selected = Some(EpochsCursor::Atom { arena_index: 3 });

        app.handle_event_epochs(KeyCode::Char('N'));

        assert_eq!(
            app.epochs.selected,
            Some(EpochsCursor::EpochHeader { epoch: 0 }),
        );
        assert!(app.epochs.toast.is_none());
    }

    /// `epochs_view()` has no Changed/Failed atoms anywhere; `n` is a no-op
    /// and the toast appears so the operator isn't left wondering whether
    /// the key did anything.
    #[test]
    fn epochs_n_with_no_changes_sets_toast() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.epochs.selected = Some(EpochsCursor::EpochHeader { epoch: 0 });

        app.handle_event_epochs(KeyCode::Char('n'));

        assert_eq!(
            app.epochs.selected,
            Some(EpochsCursor::EpochHeader { epoch: 0 }),
        );
        assert_eq!(app.epochs.toast.as_deref(), Some("no more changes"));
    }

    /// Any subsequent keypress clears the prior epochs `n`/`N` toast.
    #[test]
    fn epochs_toast_clears_on_next_keypress() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.epochs.selected = Some(EpochsCursor::EpochHeader { epoch: 0 });

        app.handle_event_epochs(KeyCode::Char('n'));
        assert!(app.epochs.toast.is_some());

        app.handle_event_epochs(KeyCode::Char('j'));
        assert!(app.epochs.toast.is_none());
    }

    // ------------------------------------------------------------------
    // (epoch K) branch annotation
    // ------------------------------------------------------------------

    /// After `PipelineInfo` arrives, named plan-item branches carry the
    /// latest descendant epoch. The anonymous root does not - the global
    /// header strip already shows `epoch K/N`, so a duplicate tag here
    /// would be noise.
    #[test]
    fn tree_branch_rows_carry_epoch_after_pipeline_info() {
        let view = view_with_two_branches()
            .update(AppUpdate::PipelineInfo {
                resource_epochs_total: 2,
                atom_epoch: epochs_of([("/a/1", 0), ("/a/2", 0), ("/b/1", 1)]),
            })
            .unwrap();
        let state = TreePageState::new();
        let rows = build_visible_rows(&view, &state);

        let alpha = rows
            .iter()
            .find(|r| r.arena_index == 1)
            .expect("alpha branch");
        assert_eq!(alpha.epoch, Some(0), "alpha's leaves are both in epoch 0");

        let beta = rows
            .iter()
            .find(|r| r.arena_index == 4)
            .expect("beta branch");
        assert_eq!(beta.epoch, Some(1), "beta's leaf is in epoch 1");

        let root = rows
            .iter()
            .find(|r| r.arena_index == 0)
            .expect("root branch");
        assert!(root.epoch.is_none(), "anonymous root carries no epoch tag");

        // Leaves never carry the tag - the spec reserves it for plan-item
        // branches.
        for leaf in rows.iter().filter(|r| !r.is_branch) {
            assert!(
                leaf.epoch.is_none(),
                "leaf at {} got an epoch tag",
                leaf.arena_index
            );
        }
    }

    /// Without `PipelineInfo`, no atom_epoch entries exist and the
    /// `latest_epoch_by_branch` map is empty - every branch row reports
    /// `epoch: None` and the tag is suppressed.
    #[test]
    fn tree_branch_rows_have_no_epoch_until_pipeline_info_arrives() {
        let view = view_with_two_branches();
        let state = TreePageState::new();
        let rows = build_visible_rows(&view, &state);
        for row in &rows {
            assert!(
                row.epoch.is_none(),
                "row {} has epoch before pipeline info",
                row.arena_index
            );
        }
    }

    /// A branch whose descendant atoms span multiple epochs reports the
    /// latest one - matching `build_latest_epoch_by_branch` and so
    /// matching the "when does this branch finish?" question the tag
    /// answers.
    #[test]
    fn tree_branch_epoch_picks_latest_descendant() {
        let mixed = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("mixed")),
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/m/early"), resource_leaf("/m/late")],
        };
        let root = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![mixed],
        };
        // Arena: 0=root, 1=mixed, 2=/m/early (epoch 0), 3=/m/late (epoch 2).
        let view = AppView::default()
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode { tree: root })
            .unwrap()
            .update(AppUpdate::PipelineInfo {
                resource_epochs_total: 3,
                atom_epoch: epochs_of([("/m/early", 0), ("/m/late", 2)]),
            })
            .unwrap();
        let state = TreePageState::new();
        let rows = build_visible_rows(&view, &state);
        let mixed = rows
            .iter()
            .find(|r| r.arena_index == 1)
            .expect("mixed branch");
        assert_eq!(mixed.epoch, Some(2));
    }

    /// The atom of the file at `path` as the items `items` declare it, the
    /// first of them first, which is where the tree holds it.
    fn shared_leaf<const N: usize>(path: &str, items: [&str; N]) -> PlanTree<Atom> {
        let resource = Resource::File(FileResource::Present {
            mode: None,
            owner: Default::default(),
            path: FilePath::new(path),
            sudo: false,
        });
        let paths: Vec<PlanPath> = items
            .into_iter()
            .map(|item| item.parse().expect("the test's path is one"))
            .collect();
        PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: Atom {
                key: resource.key(&paths[0]),
                paths,
                resource,
            },
        }
    }

    /// The view of `tree` once its epochs are in.
    fn view_with_epochs(
        tree: PlanTree<Atom>,
        total: usize,
        atom_epoch: BTreeMap<AtomKey, usize>,
    ) -> AppView {
        AppView::default()
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode { tree })
            .unwrap()
            .update(AppUpdate::PipelineInfo {
                resource_epochs_total: total,
                atom_epoch,
            })
            .unwrap()
    }

    /// An item whose only atom another item declared first has an empty
    /// branch, and still runs in that atom's epoch.
    #[test]
    fn tree_branch_epoch_counts_an_atom_another_item_declared_first() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                item_branch("early", Vec::new(), vec![resource_leaf("/early")]),
                PlanTree::Branch {
                    meta: PlanMeta {
                        id: Some(pi_id("one")),
                        requires: vec![pi_id("early")],
                        ..PlanMeta::default()
                    },
                    children: vec![shared_leaf("/etc/motd", ["one", "again"])],
                },
                item_branch("again", Vec::new(), Vec::new()),
            ],
        };
        // Arena: 0=root, 1=early, 2=/early, 3=one, 4=/etc/motd, 5=again.
        let view = view_with_epochs(tree, 2, epochs_of([("/early", 0), ("/etc/motd", 1)]));
        let rows = build_visible_rows(&view, &TreePageState::new());
        let again = rows
            .iter()
            .find(|r| r.arena_index == 5)
            .expect("again's row");
        assert_eq!(again.epoch, Some(1), "rows: {rows:?}");
    }

    /// The badge of each item's row, by its label.
    fn badges_of(view: &AppView) -> HashMap<String, Badge> {
        build_visible_rows(view, &TreePageState::new())
            .into_iter()
            .filter(|row| row.is_branch)
            .map(|row| (row.label, row.badge))
            .collect()
    }

    /// An item whose only atom another item declared first has an empty
    /// branch, and its badge, and that of the item that encloses it, still
    /// say that atom failed.
    #[test]
    fn tree_branch_badge_counts_an_atom_another_item_declared_first() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                item_branch(
                    "one",
                    Vec::new(),
                    vec![shared_leaf("/etc/motd", ["one", "outer/again"])],
                ),
                item_branch(
                    "outer",
                    Vec::new(),
                    vec![item_branch("outer/again", Vec::new(), Vec::new())],
                ),
            ],
        };
        let view = view_with_epochs(tree, 1, epochs_of([("/etc/motd", 0)]))
            .update(AppUpdate::ResourceStatesNodeStart {
                atom: key("/etc/motd"),
            })
            .unwrap()
            .update(AppUpdate::RunEnded(RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::Probe {
                        atom: key("/etc/motd"),
                    },
                    message: "no such file".into(),
                },
            }))
            .unwrap();
        let badges = badges_of(&view);
        assert_eq!(badges.get("again"), Some(&Badge::Failed), "{badges:?}");
        assert_eq!(badges.get("outer"), Some(&Badge::Failed), "{badges:?}");
        assert_eq!(badges.get("one"), Some(&Badge::Failed), "{badges:?}");
    }

    /// An item's badge rolls up the atoms under it, and an item with no
    /// atom of its own or shared reads `Ok`.
    #[test]
    fn tree_branch_badge_rolls_up_the_atoms_under_it_and_an_item_with_none_reads_ok() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                item_branch(
                    "alpha",
                    Vec::new(),
                    vec![resource_leaf("/a/1"), resource_leaf("/a/2")],
                ),
                item_branch("empty", Vec::new(), Vec::new()),
            ],
        };
        let view = view_with_epochs(tree, 1, epochs_of([("/a/1", 0), ("/a/2", 0)]))
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/2") })
            .unwrap();
        let badges = badges_of(&view);
        assert_eq!(badges.get("alpha"), Some(&Badge::Running), "{badges:?}");
        assert_eq!(badges.get("empty"), Some(&Badge::Ok), "{badges:?}");
        assert_eq!(badges.get("."), Some(&Badge::Running), "{badges:?}");
    }

    /// An atom that requires an item whose only atom another item declared
    /// first runs after that atom, and its hint says so.
    #[test]
    fn epochs_requires_annotation_names_an_item_whose_atom_another_item_declared_first() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                item_branch(
                    "one",
                    Vec::new(),
                    vec![shared_leaf("/etc/motd", ["one", "again"])],
                ),
                item_branch("again", Vec::new(), Vec::new()),
                PlanTree::Branch {
                    meta: PlanMeta {
                        id: Some(pi_id("later")),
                        requires: vec![pi_id("again")],
                        ..PlanMeta::default()
                    },
                    children: vec![resource_leaf("/later")],
                },
            ],
        };
        // Arena: 0=root, 1=one, 2=/etc/motd, 3=again, 4=later, 5=/later.
        let view = view_with_epochs(tree, 2, epochs_of([("/etc/motd", 0), ("/later", 1)]));
        let rows = build_epochs_rows(&view, None, &EpochsPageState::default());
        let later = rows
            .iter()
            .find(|r| matches!(r.cursor, EpochsCursor::Atom { arena_index: 5 }))
            .expect("later's atom row");
        assert_eq!(
            later.annotation.as_deref(),
            Some("← requires: again (epoch 1)")
        );
    }

    /// An atom two items share runs after what the second requires, though
    /// it stands under the first, and its hint names what the second
    /// requires.
    #[test]
    fn epochs_requires_annotation_of_a_shared_atom_names_what_its_second_item_requires() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                item_branch("base", Vec::new(), vec![resource_leaf("/base")]),
                item_branch(
                    "one",
                    Vec::new(),
                    vec![shared_leaf("/etc/motd", ["one", "again"])],
                ),
                PlanTree::Branch {
                    meta: PlanMeta {
                        id: Some(pi_id("again")),
                        requires: vec![pi_id("base")],
                        ..PlanMeta::default()
                    },
                    children: Vec::new(),
                },
            ],
        };
        // Arena: 0=root, 1=base, 2=/base, 3=one, 4=/etc/motd, 5=again.
        let view = view_with_epochs(tree, 2, epochs_of([("/base", 0), ("/etc/motd", 1)]));
        let rows = build_epochs_rows(&view, None, &EpochsPageState::default());
        let motd = rows
            .iter()
            .find(|r| matches!(r.cursor, EpochsCursor::Atom { arena_index: 4 }))
            .expect("the shared atom's row");
        assert_eq!(
            motd.annotation.as_deref(),
            Some("← requires: base (epoch 1)")
        );
    }

    // ------------------------------------------------------------------
    // Help overlay
    // ------------------------------------------------------------------

    fn key_event(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn help_overlay_opens_and_closes_on_question_mark() {
        let mut app = TuiApp::new("test".into());
        assert!(!app.show_help);
        app.handle_event(key_event(KeyCode::Char('?'))).unwrap();
        assert!(app.show_help);
        app.handle_event(key_event(KeyCode::Char('?'))).unwrap();
        assert!(!app.show_help);
    }

    #[test]
    fn help_overlay_closes_on_esc() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_two_branches();
        app.tree.selected = Some(3);
        app.handle_event(key_event(KeyCode::Char('?'))).unwrap();
        assert!(app.show_help);
        app.handle_event(key_event(KeyCode::Esc)).unwrap();
        assert!(!app.show_help);
        assert_eq!(app.tree.selected, Some(3), "selection unchanged");
    }

    #[test]
    fn help_overlay_does_not_block_quit() {
        let mut app = TuiApp::new("test".into());
        app.handle_event(key_event(KeyCode::Char('?'))).unwrap();
        assert!(app.show_help);
        let quit = app.handle_event(key_event(KeyCode::Char('q'))).unwrap();
        assert!(quit, "q must still quit while help is open");
    }

    // ------------------------------------------------------------------
    // Branch detail
    // ------------------------------------------------------------------

    fn text_to_plain(text: &Text<'static>) -> String {
        text.lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A populated branch's detail pane drops `children: N atom(s)` and
    /// surfaces a "Resources" tree listing every descendant leaf.
    #[test]
    fn detail_for_branch_lists_resources_under_indented_tree() {
        let view = view_with_two_branches();
        let resources = view.resources.as_ref().unwrap();
        let palette = RenderPalette::default();
        // Arena index 1 is the `alpha` branch with two file leaves.
        let ResourcesNode::Branch { meta, .. } = resources
            .nodes
            .get(1)
            .and_then(Option::as_ref)
            .expect("alpha branch")
        else {
            panic!("expected branch at index 1");
        };
        let text = detail_for_branch(resources, 1, meta, None, &palette);
        let plain = text_to_plain(&text);

        assert!(
            !plain.contains("children:"),
            "children-count must be gone; rendered:\n{plain}"
        );
        assert!(
            plain.contains("Resources"),
            "Resources section header missing; rendered:\n{plain}"
        );
        // termtree adds ASCII connectors (├── / └──) and the leaf labels
        // carry the resource family identifier.
        assert!(
            plain.contains("file  ") && plain.contains("/a/1") && plain.contains("/a/2"),
            "expected both leaves listed with family prefix; rendered:\n{plain}"
        );
    }

    /// A branch with no descendant leaves omits the Resources section
    /// entirely so the pane doesn't show a header with no body.
    #[test]
    fn detail_for_branch_omits_resources_when_no_leaves() {
        let empty = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("empty")),
                ..PlanMeta::default()
            },
            children: vec![],
        };
        let root = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![empty],
        };
        let view = AppView::default()
            .update(AppUpdate::ResourcesStart {})
            .unwrap()
            .update(AppUpdate::ResourcesNode { tree: root })
            .unwrap();
        let resources = view.resources.as_ref().unwrap();
        let palette = RenderPalette::default();
        let ResourcesNode::Branch { meta, .. } = resources
            .nodes
            .get(1)
            .and_then(Option::as_ref)
            .expect("empty branch")
        else {
            panic!("expected branch at index 1");
        };
        let text = detail_for_branch(resources, 1, meta, None, &palette);
        let plain = text_to_plain(&text);
        assert!(
            !plain.contains("Resources"),
            "empty branch must not render Resources section; rendered:\n{plain}"
        );
    }

    // ------------------------------------------------------------------
    // Tab strip
    // ------------------------------------------------------------------

    fn render_tab_strip(width: u16, app: &TuiApp) -> ratatui::buffer::Buffer {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let backend = TestBackend::new(width, 1);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                draw_tab_strip(frame, area, app);
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer.cell((x, y)).unwrap().symbol().to_string())
            .collect()
    }

    fn segment_has_underline(buffer: &ratatui::buffer::Buffer, y: u16, needle: &str) -> bool {
        let text = row_text(buffer, y);
        let Some(start) = text.find(needle) else {
            return false;
        };
        let end = start + needle.len();
        // Map byte index back to a char index since text is ASCII here.
        for x in start as u16..end as u16 {
            let cell = buffer.cell((x, y)).unwrap();
            if !cell.modifier.contains(Modifier::UNDERLINED) {
                return false;
            }
        }
        true
    }

    #[test]
    fn tab_strip_marks_active_page() {
        for (page, label) in [
            (UiPage::Tree, "[1 Tree]"),
            (UiPage::Epochs, "[2 Epochs]"),
            (UiPage::Stderr, "[e Stderr]"),
        ] {
            let mut app = TuiApp::new("test".into());
            app.page = page;
            let buffer = render_tab_strip(80, &app);
            assert!(
                segment_has_underline(&buffer, 0, label),
                "page {page:?} should underline {label}; row: {:?}",
                row_text(&buffer, 0)
            );
        }
    }

    #[test]
    fn tab_strip_compacts_below_60_cols() {
        let app = TuiApp::new("test".into());
        let buffer = render_tab_strip(50, &app);
        let text = row_text(&buffer, 0);
        assert!(text.contains("[1]"), "row: {text:?}");
        assert!(text.contains("[2]"), "row: {text:?}");
        assert!(text.contains("[e]"), "row: {text:?}");
        assert!(!text.contains("Tree"), "labels dropped: {text:?}");
        assert!(!text.contains("Epochs"), "labels dropped: {text:?}");
        assert!(!text.contains("Stderr"), "labels dropped: {text:?}");
    }

    #[test]
    fn help_overlay_passes_through_confirm_keys() {
        let summary = lusid_apply_stdio::EpochSummary {
            ask: lusid_apply_stdio::EpochAsk::Epoch,
            atoms_total: 1,
            atoms_changed: 1,
            handlers: Vec::new(),
            change_labels: vec![],
            truncated_count: 0,
        };
        let mut app = TuiApp::new("test".into());
        app.pending_epoch = Some((0, token_of(0), summary));
        app.show_help = true;

        app.handle_event(key_event(KeyCode::Esc)).unwrap();
        assert_eq!(
            app.pending_answer.as_ref().map(|answer| answer.action),
            Some(AckAction::Abort)
        );
        assert!(app.show_help, "overlay stays open after confirm answer");

        // Re-stage a pending confirm and try the Apply path.
        app.pending_answer = None;
        app.pending_epoch = Some((
            0,
            token_of(0),
            lusid_apply_stdio::EpochSummary {
                ask: lusid_apply_stdio::EpochAsk::Epoch,
                atoms_total: 1,
                atoms_changed: 1,
                handlers: Vec::new(),
                change_labels: vec![],
                truncated_count: 0,
            },
        ));
        app.handle_event(key_event(KeyCode::Enter)).unwrap();
        assert_eq!(
            app.pending_answer.as_ref().map(|answer| answer.action),
            Some(AckAction::Apply)
        );
        assert!(app.show_help);
    }

    /// An answer holds the token of the ask that was on screen, as that
    /// ask's `EpochReady` gave it, and names its ask by nothing else: the
    /// worker drops an answer that holds another. Two asks of one run hold
    /// two tokens, and each answer holds its own ask's.
    #[test]
    fn an_answer_holds_the_token_of_the_ask_on_screen() {
        for (key, action) in [
            (KeyCode::Char('y'), AckAction::Apply),
            (KeyCode::Esc, AckAction::Abort),
        ] {
            let mut app = TuiApp::new("test".into());
            app.app_view = epochs_view();
            for (resource_epoch, token) in [(0, token_of(0xa1)), (1, token_of(0xb2))] {
                app.apply_update(AppUpdate::EpochReady {
                    resource_epoch,
                    token: token.clone(),
                    summary: summary_of(1),
                })
                .unwrap();
                app.handle_event(key_event(key)).unwrap();
                assert_eq!(
                    app.pending_answer.take(),
                    Some(AskAnswer { token, action }),
                    "the ask of epoch {resource_epoch}"
                );
                assert!(app.pending_epoch.is_none(), "the ask is answered");
            }
        }
    }

    // ------------------------------------------------------------------
    // Follow mode
    // ------------------------------------------------------------------

    /// `f` toggles follow on and off; the top-level handler swallows the key
    /// so per-page handlers never see it.
    #[test]
    fn follow_key_toggles_follow_state() {
        let mut app = TuiApp::new("test".into());
        assert!(!app.follow);
        app.handle_event(key_event(KeyCode::Char('f'))).unwrap();
        assert!(app.follow);
        app.handle_event(key_event(KeyCode::Char('f'))).unwrap();
        assert!(!app.follow);
    }

    /// The run's first probe arms follow, and no later probe arms it again,
    /// so a later probe never turns it back on after the operator turned it
    /// off.
    #[test]
    fn follow_arms_on_the_first_probe_and_never_again() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_two_branches();
        assert!(!app.follow, "starts off");
        assert!(!app.auto_follow_armed, "starts disarmed");

        app.apply_update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap();
        assert!(app.follow, "follow arms on the first probe");
        assert!(app.auto_follow_armed);

        // Operator turns it off via a nav key.
        app.handle_event_tree(KeyCode::Char('j'));
        assert!(!app.follow);

        // A second Probing on a different atom must NOT re-arm follow.
        app.apply_update(AppUpdate::ResourceStatesNodeComplete {
            atom: key("/a/1"),
            state: ResourceState::File(FileState::Absent),
        })
        .unwrap();
        app.apply_update(AppUpdate::ResourceChangesNode {
            atom: key("/a/1"),
            change: None,
        })
        .unwrap();
        app.apply_update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/2") })
            .unwrap();
        assert!(
            !app.follow,
            "follow must not re-arm after operator disabled it",
        );
        assert!(app.auto_follow_armed, "stays armed after the second probe");
    }

    /// The change set that ends a preview takes the selection back to the
    /// top where follow still holds it, and leaves a selection the
    /// operator took where it is.
    #[test]
    fn the_change_set_takes_a_followed_selection_to_the_top_and_leaves_one_the_operator_took() {
        let b = AtomAnswer::new(&atom_of("/b"), true, None);
        let lines = web_preview(&web_change_set(Some(write_of("/a")), b));
        let (probes, rest) = lines.split_at(lines.len() - 2);
        assert!(rest[0].contains("ChangeSet"), "{}", rest[0]);

        let mut followed = Screen::new();
        read(&mut followed, "preview web", probes);
        draw_screen(&mut followed.app);
        assert!(followed.app.follow, "the first probe armed follow");
        assert!(
            followed.app.tree.selected.is_some(),
            "follow selected the atom"
        );
        followed.app.tree.detail_scroll = 5;
        read(&mut followed, "preview web", rest);
        assert!(!followed.app.follow);
        assert_eq!(followed.app.tree.selected, None);
        assert_eq!(followed.app.tree.detail_scroll, 0, "the plan, at its top");

        let mut taken = Screen::new();
        read(&mut taken, "preview web", probes);
        draw_screen(&mut taken.app);
        press(&mut taken, KeyCode::Char('k'));
        assert!(!taken.app.follow, "a move takes the selection");
        let selected = taken.app.tree.selected;
        assert!(selected.is_some());
        read(&mut taken, "preview web", rest);
        assert_eq!(taken.app.tree.selected, selected);
    }

    /// A probe, and the changes the worker reports, move follow-mode to
    /// their atom, and the tree page selects it. An atom that resolves to
    /// no change has nothing to follow to, and leaves follow where it was.
    #[test]
    fn the_selection_follows_the_atom_that_is_probed() {
        fn selected_on_tree_page(app: &mut TuiApp) -> Option<usize> {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
            terminal.draw(|f| draw_tree_page(f, f.area(), app)).unwrap();
            app.tree.selected
        }
        let absent = || ResourceState::File(FileState::Absent);
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_two_branches();
        assert_eq!(app.last_activity_atom, None);

        // `/a/1` is leaf 2, `/a/2` leaf 3 and `/b/1` leaf 5.
        app.apply_update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap();
        assert_eq!(app.last_activity_atom, Some(2), "probing");
        assert_eq!(selected_on_tree_page(&mut app), Some(2));
        app.apply_update(AppUpdate::ResourceStatesNodeComplete {
            atom: key("/a/1"),
            state: absent(),
        })
        .unwrap();

        app.apply_update(AppUpdate::ResourceStatesNodeStart { atom: key("/b/1") })
            .unwrap();
        assert_eq!(selected_on_tree_page(&mut app), Some(5));

        // A result for `/a/1` goes back to it.
        app.apply_update(AppUpdate::ResourceChangesNode {
            atom: key("/a/1"),
            change: Some(lusid_resource::ResourceChange::Apt(
                lusid_resource::apt::AptChange::Install {
                    package: "nginx".into(),
                },
            )),
        })
        .unwrap();
        assert_eq!(app.last_activity_atom, Some(2), "changed");
        assert_eq!(selected_on_tree_page(&mut app), Some(2));

        app.apply_update(AppUpdate::ResourceStatesNodeComplete {
            atom: key("/b/1"),
            state: absent(),
        })
        .unwrap();
        assert_eq!(app.last_activity_atom, Some(5), "probed");

        app.apply_update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/2") })
            .unwrap();
        app.apply_update(AppUpdate::ResourceStatesNodeComplete {
            atom: key("/a/2"),
            state: absent(),
        })
        .unwrap();
        assert_eq!(app.last_activity_atom, Some(3));
        // `/b/1` resolves to no change, and follow stays on `/a/2`.
        app.apply_update(AppUpdate::ResourceChangesNode {
            atom: key("/b/1"),
            change: None,
        })
        .unwrap();
        assert_eq!(app.last_activity_atom, Some(3), "no change is no activity");
        assert_eq!(selected_on_tree_page(&mut app), Some(3));
    }

    /// An atom's operations, an atom whose apply failed, and the atom whose
    /// probe the run failed on are where follow-mode goes.
    #[test]
    fn follow_mode_goes_to_an_atom_s_operations_and_to_an_atom_that_failed() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_one_change();
        app.apply_update(AppUpdate::OperationsNode {
            atom: key("/a/2"),
            operations: PlanTree::Leaf {
                meta: PlanMeta::default(),
                node: command_op("op"),
            },
        })
        .unwrap();
        assert_eq!(app.last_activity_atom, Some(3), "its operations");
        app.last_activity_atom = None;
        app.apply_update(AppUpdate::ResourceApplyFailed {
            atom: key("/a/2"),
            error: "boom".into(),
        })
        .unwrap();
        assert_eq!(app.last_activity_atom, Some(3), "apply failed");

        app.apply_update(AppUpdate::ResourceStatesNodeStart { atom: key("/b/1") })
            .unwrap();
        app.last_activity_atom = None;
        app.apply_update(AppUpdate::RunEnded(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Probe { atom: key("/b/1") },
                message: "no such program".into(),
            },
        }))
        .unwrap();
        assert_eq!(app.last_activity_atom, Some(5), "probe failed");
    }

    /// Every event of an operation's run moves follow-mode to it, and the
    /// Epochs page selects it.
    #[test]
    fn the_selection_follows_the_operation_that_runs() {
        fn selected_on_epochs_page(app: &mut TuiApp) -> Option<EpochsCursor> {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
            terminal
                .draw(|f| draw_epochs_page(f, f.area(), app))
                .unwrap();
            app.epochs.selected
        }
        let op = |op_index| {
            Some(EpochsCursor::Op {
                epoch_index: 0,
                op_index,
            })
        };
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.follow = true;
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("op-a"), command_op("op-b")],
        })
        .unwrap();
        assert_eq!(app.last_activity_op, None);

        app.apply_update(AppUpdate::OperationApplyStart { index: (0, 0) })
            .unwrap();
        assert_eq!(selected_on_epochs_page(&mut app), op(0), "start");
        app.apply_update(AppUpdate::OperationApplyStderr {
            index: (0, 1),
            stderr: b"warn".to_vec(),
        })
        .unwrap();
        assert_eq!(selected_on_epochs_page(&mut app), op(1), "stderr");
        app.apply_update(AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: b"line".to_vec(),
        })
        .unwrap();
        assert_eq!(selected_on_epochs_page(&mut app), op(0), "stdout");
        app.apply_update(AppUpdate::OperationApplyComplete {
            index: (0, 1),
            error: None,
        })
        .unwrap();
        assert_eq!(selected_on_epochs_page(&mut app), op(1), "complete");
    }

    fn render_footer(width: u16, app: &TuiApp) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 1)).unwrap();
        terminal
            .draw(|frame| draw_footer(frame, frame.area(), app))
            .unwrap();
        row_text(terminal.backend().buffer(), 0)
    }

    /// A token a test gives an ask: each of its bytes is `byte`. A run's
    /// own is random.
    fn token_of(byte: u8) -> AskToken {
        AskToken::of([byte; AskToken::BYTES])
    }

    fn summary_of(atoms_changed: usize) -> lusid_apply_stdio::EpochSummary {
        lusid_apply_stdio::EpochSummary {
            ask: lusid_apply_stdio::EpochAsk::Epoch,
            atoms_total: 2,
            atoms_changed,
            handlers: Vec::new(),
            change_labels: vec![],
            truncated_count: 0,
        }
    }

    /// The confirm prompt shows on `EpochReady`, with what the epoch would
    /// do, and clears once that epoch makes progress.
    #[test]
    fn the_confirm_prompt_shows_on_epoch_ready_and_clears_on_the_epochs_progress() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        assert!(!render_footer(120, &app).contains("apply"));

        app.apply_update(AppUpdate::EpochReady {
            resource_epoch: 0,
            token: token_of(0),
            summary: summary_of(1),
        })
        .unwrap();
        let footer = render_footer(120, &app);
        assert!(footer.contains("Epoch 1/2 · 1 atoms"), "{footer:?}");
        assert!(footer.contains("y apply"), "{footer:?}");

        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("op")],
        })
        .unwrap();
        assert!(app.pending_epoch.is_none(), "running clears the prompt");
        assert!(!render_footer(120, &app).contains("apply"));
    }

    /// An op epoch of another resource epoch than the one asked about
    /// leaves the prompt up, so it never goes before the epoch it asks
    /// about is answered.
    #[test]
    fn the_confirm_prompt_stays_up_through_another_epochs_progress() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::EpochReady {
            resource_epoch: 1,
            token: token_of(1),
            summary: summary_of(1),
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("op")],
        })
        .unwrap();
        assert_eq!(
            app.pending_epoch.as_ref().map(|(epoch, _, _)| *epoch),
            Some(1)
        );
        assert!(render_footer(120, &app).contains("Epoch 2/2"));
    }

    /// The final event clears the prompt, however the run ended.
    #[test]
    fn the_confirm_prompt_clears_on_the_final_event() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::EpochReady {
            resource_epoch: 0,
            token: token_of(0),
            summary: summary_of(1),
        })
        .unwrap();
        app.apply_update(AppUpdate::RunEnded(RunEnding::Aborted {
            resource_epoch: 0,
            at: AbortedAt::Ask,
            by: AbortedBy::No,
        }))
        .unwrap();
        assert!(app.pending_epoch.is_none());
        assert!(!render_footer(120, &app).contains("apply"));
    }

    /// With follow on, drawing the tree page snaps selection to the latest
    /// probed atom recorded on the AppView.
    #[test]
    fn follow_selects_latest_atom_on_tree_page() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_two_branches();
        app.follow = true;
        // As though the TUI had read an event of leaf 3.
        app.last_activity_atom = Some(3);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|f| draw_tree_page(f, f.area(), &mut app))
            .unwrap();
        assert_eq!(app.tree.selected, Some(3));
    }

    /// With follow on, the epochs page prefers the latest op (we're in apply
    /// phase) and falls back to the latest atom otherwise.
    #[test]
    fn follow_selects_latest_op_then_atom_on_epochs_page() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("op-a"), command_op("op-b")],
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStart { index: (0, 1) })
            .unwrap();
        app.follow = true;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|f| draw_epochs_page(f, f.area(), &mut app))
            .unwrap();
        assert_eq!(
            app.epochs.selected,
            Some(EpochsCursor::Op {
                epoch_index: 0,
                op_index: 1,
            }),
        );
    }

    /// With follow on but no ops yet, the epochs page follows the latest
    /// atom instead.
    #[test]
    fn follow_falls_back_to_atom_on_epochs_page_without_ops() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.last_activity_atom = Some(3);
        app.follow = true;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|f| draw_epochs_page(f, f.area(), &mut app))
            .unwrap();
        assert_eq!(
            app.epochs.selected,
            Some(EpochsCursor::Atom { arena_index: 3 }),
        );
    }

    /// Every row of a drawn screen, top to bottom.
    fn screen_text(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> String {
        buffer_text(terminal.backend().buffer())
    }

    /// Every row of `buffer`, top to bottom.
    fn buffer_text(buffer: &ratatui::buffer::Buffer) -> String {
        (0..buffer.area.height)
            .map(|y| row_text(buffer, y))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The terminal UI names an atom by its key and its paths, in the
    /// atom's detail, on both pages that show one. An atom's place in the
    /// tree, which would be drawn as `#3`, is on neither.
    #[test]
    fn the_terminal_ui_names_an_atom_by_its_key_and_its_paths_and_draws_no_index() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.follow = false;
        // The atom at arena index 3, the file `/a/2` of the item `item`.
        app.epochs.selected = Some(EpochsCursor::Atom { arena_index: 3 });
        app.tree.selected = Some(3);

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        terminal
            .draw(|f| draw_epochs_page(f, f.area(), &mut app))
            .unwrap();
        let epochs = screen_text(&terminal);
        terminal
            .draw(|f| draw_tree_page(f, f.area(), &mut app))
            .unwrap();
        let tree = screen_text(&terminal);

        for (page, screen) in [("epochs", &epochs), ("tree", &tree)] {
            // The row keeps the label it had, what the plan asks.
            assert!(
                screen.contains("FilePresent(/a/2)"),
                "{page}: the atom's row:\n{screen}"
            );
            assert!(
                screen.contains("key: file:/a/2"),
                "{page}: the atom's key:\n{screen}"
            );
            assert!(
                screen.contains("paths: item"),
                "{page}: the atom's paths:\n{screen}"
            );
            let place = screen
                .split('#')
                .skip(1)
                .any(|after| after.starts_with(|next: char| next.is_ascii_digit()));
            assert!(!place, "{page}: no place in the tree:\n{screen}");
        }
    }

    /// Follow-mode on the Epochs page lands selection on the running op, and
    /// the `PseudoTerminal` in the bottom half of the detail pane always
    /// shows the latest screenful of output (vt100 scrolls to the bottom on
    /// every byte fed in). 40 lines into a few-row terminal means the early
    /// lines have scrolled off but the most recent one must still be on
    /// screen.
    ///
    /// The first draw is what sizes the parser to fit the pane; in real use,
    /// frames are interleaved with bytes so this happens implicitly. In the
    /// test we draw once after `OperationApplyStart` so the parser is the
    /// right shape before lines arrive, then feed and draw a second time.
    #[test]
    fn follow_pins_op_detail_to_latest_stdout_line() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.follow = true;
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("noisy")],
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStart { index: (0, 0) })
            .unwrap();
        // Seed one byte so the parser exists, then draw to sync its size to
        // the pane. Subsequent feeds land on a correctly-sized screen and
        // scroll the top off as expected.
        app.apply_update(AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: b"start\n".to_vec(),
        })
        .unwrap();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|f| draw_epochs_page(f, f.area(), &mut app))
            .unwrap();
        for i in 0..40 {
            app.apply_update(AppUpdate::OperationApplyStdout {
                index: (0, 0),
                stdout: format!("line {i:03}\n").into_bytes(),
            })
            .unwrap();
        }
        terminal
            .draw(|f| draw_epochs_page(f, f.area(), &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let rendered: String = (0..buffer.area.height)
            .map(|y| row_text(&buffer, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains("line 039"),
            "expected last stdout line in PseudoTerminal pane; got:\n{rendered}",
        );
    }

    /// One of the screen's pieces that draws into the area it is given.
    type Draw = fn(&mut ratatui::Frame, Rect, &mut TuiApp);

    /// What `draw` puts on a terminal of `width` by `height`, row by row.
    fn drawn((width, height): (u16, u16), app: &mut TuiApp, draw: Draw) -> String {
        let mut terminal = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| draw(f, f.area(), app)).unwrap();
        screen_text(&terminal)
    }

    /// A press of `j` for each row of a text of 200 rows, more than any
    /// text of these tests takes.
    fn scroll_to_the_end(app: &mut TuiApp) {
        for _ in 0..200 {
            app.handle_event(key_event(KeyCode::Char('j'))).unwrap();
        }
    }

    /// The view of a run whose atom at arena index 3 has an upgrade of 100
    /// packages for its change, `package-1:amd64` to `package-100:amd64`.
    fn view_with_an_upgrade_of_100_packages() -> AppView {
        let packages = (1..=100).map(|n| lusid_operation::Waiting {
            package: format!("package-{n}:amd64"),
            from: Some("8.14.1-1".into()),
            to: "8.14.1-2".into(),
        });
        let upgrade = lusid_resource::apt_upgrade::AptUpgradeChange::Upgrade {
            packages: packages.collect(),
        };
        view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/2") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/2"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/2"),
                change: Some(lusid_resource::ResourceChange::AptUpgrade(upgrade)),
            })
            .unwrap()
    }

    /// An upgrade's change is one line that names every package, and wraps
    /// at its words. A person reads the last package in the atom's detail,
    /// on both pages that show one, by scrolling there and by follow-mode.
    #[test]
    fn the_detail_of_an_upgrade_of_100_packages_scrolls_to_the_last_package() {
        let pane = (60, 30);
        let last = "package-100:amd64";
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_an_upgrade_of_100_packages();
        app.tree.selected = Some(3);
        app.tree.detail_focus = DetailFocus::Detail;
        app.epochs.selected = Some(EpochsCursor::Atom { arena_index: 3 });
        app.epochs.detail_focus = DetailFocus::Detail;

        let pages: [(UiPage, &str, Draw); 2] = [
            (UiPage::Tree, "tree", draw_detail_pane),
            (UiPage::Epochs, "epochs", draw_epochs_detail),
        ];
        for (page, name, draw) in pages {
            app.page = page;
            app.follow = false;
            let top = drawn(pane, &mut app, draw);
            assert!(!top.contains(last), "{name}: more than a pane:\n{top}");

            scroll_to_the_end(&mut app);
            let end = drawn(pane, &mut app, draw);
            assert!(end.contains(last), "{name}: scrolled to the end:\n{end}");

            app.follow = true;
            let followed = drawn(pane, &mut app, draw);
            assert!(followed.contains(last), "{name}: followed:\n{followed}");
        }
    }

    /// The summary of an operation that has output stands above it in half
    /// of the pane. One that takes more rows than that scrolls to its end,
    /// and a followed one stays at its top: what follow-mode shows of an
    /// operation is its output.
    #[test]
    fn the_summary_above_an_operation_s_output_scrolls_to_its_last_line() {
        let pane = (60, 30);
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        for update in [
            AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("noisy")],
            },
            AppUpdate::OperationApplyStart { index: (0, 0) },
            AppUpdate::OperationApplyStdout {
                index: (0, 0),
                stdout: b"the output\n".to_vec(),
            },
            AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: Some(format!("{}the-cause", "a-long-reason ".repeat(100))),
            },
        ] {
            app.apply_update(update).unwrap();
        }
        app.page = UiPage::Epochs;
        app.epochs.selected = Some(EpochsCursor::Op {
            epoch_index: 0,
            op_index: 0,
        });
        app.epochs.detail_focus = DetailFocus::Detail;

        app.follow = true;
        let followed = drawn(pane, &mut app, draw_epochs_detail);
        assert!(followed.contains("status: failed"), "{followed}");
        assert!(followed.contains("the output"), "{followed}");
        assert!(!followed.contains("the-cause"), "{followed}");

        scroll_to_the_end(&mut app);
        let end = drawn(pane, &mut app, draw_epochs_detail);
        assert!(end.contains("the-cause"), "{end}");
        assert!(end.contains("the output"), "{end}");
    }

    /// A collapse that hides the selected atom selects its branch, whose
    /// detail opens at its top, wherever the atom's was scrolled to.
    #[test]
    fn a_collapse_that_moves_the_selection_opens_the_branch_s_detail_at_the_top() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_two_branches();
        app.tree.selected = Some(3);
        app.tree.detail_scroll = 5;
        app.tree.toggle_collapse(1);
        app.clamp_tree_selection_to_visible();
        assert_eq!(app.tree.selected, Some(1));
        assert_eq!(app.tree.detail_scroll, 0);
    }

    /// A row jumped to shows its detail from the top, wherever the detail
    /// of the row before it was scrolled to.
    #[test]
    fn a_jump_to_the_first_or_the_last_row_opens_its_detail_at_the_top() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        for page in [UiPage::Tree, UiPage::Epochs] {
            app.page = page;
            for keys in ["gg", "G"] {
                app.tree.detail_scroll = 5;
                app.epochs.detail_scroll = 5;
                for key in keys.chars() {
                    app.handle_event(key_event(KeyCode::Char(key))).unwrap();
                }
                let scroll = match page {
                    UiPage::Tree => app.tree.detail_scroll,
                    _ => app.epochs.detail_scroll,
                };
                assert_eq!(scroll, 0, "{page:?}, {keys}");
            }
        }
    }

    /// A line of stderr longer than the page wraps, and the page still
    /// follows to its last line.
    #[test]
    fn the_stderr_page_follows_to_its_last_line_past_lines_that_wrap() {
        let mut app = TuiApp::new("test".into());
        app.page = UiPage::Stderr;
        for _ in 0..20 {
            app.push_stderr("a warning of the worker ".repeat(10));
        }
        app.push_stderr("the last line".into());
        let screen = drawn((60, 30), &mut app, draw_stderr_page);
        assert!(screen.contains("the last line"), "{screen}");
    }

    /// Verifies that ANSI colour escapes survive the wire and reach the
    /// `vt100::Parser` intact. The producer's chunk reader preserves
    /// escape bytes (which are 7-bit ASCII), and the base64 adapter is
    /// binary-safe; this test exercises both ends.
    #[test]
    fn ansi_colour_bytes_reach_the_vt100_screen() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("colored")],
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStart { index: (0, 0) })
            .unwrap();
        // `\x1b[31m` selects red foreground; `\x1b[0m` resets. The data
        // lands in the parser exactly as bytes, and the screen's cell at
        // (0, 0) must report red.
        app.apply_update(AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: b"\x1b[31mhi\x1b[0m".to_vec(),
        })
        .unwrap();
        let parser = app
            .op_terminals
            .get(&(0, 0))
            .expect("parser created on first output");
        let screen = parser.screen();
        let cell = screen.cell(0, 0).expect("cell present");
        assert_eq!(cell.contents(), "h");
        assert!(
            matches!(cell.fgcolor(), vt100::Color::Idx(1)),
            "expected red fg, got {:?}",
            cell.fgcolor(),
        );
    }

    /// Cursor-positioning escapes are interpreted (not just colour). After
    /// `\x1b[H` (cursor home) the next character must land at (0, 0)
    /// regardless of what was written before.
    #[test]
    fn ansi_cursor_home_repositions_writes() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("cursor")],
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStart { index: (0, 0) })
            .unwrap();
        // Two `\n`-terminated lines, then a no-terminator chunk that
        // jumps home and overwrites. The first two chunks land on rows
        // 0/1 (consumer injects CR for LF-only); `\x1b[HX` then
        // repositions the cursor and writes `X` at (0,0).
        app.apply_update(AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: b"hello\n".to_vec(),
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: b"world\n".to_vec(),
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: b"\x1b[HX".to_vec(),
        })
        .unwrap();
        let parser = app.op_terminals.get(&(0, 0)).expect("parser exists");
        let cell = parser.screen().cell(0, 0).expect("cell present");
        assert_eq!(cell.contents(), "X");
    }

    /// Each `\n`-terminated `OperationApplyStdout` event lands its
    /// content on its own row: the consumer injects `\r` before the `\n`
    /// (operation pipes aren't a PTY), and vt100 honours both the CR
    /// (return to col 0) and the LF (advance row). Without the CR
    /// injection, content would staircase to the right.
    #[test]
    fn stdout_events_each_land_on_a_fresh_row() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("two")],
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStart { index: (0, 0) })
            .unwrap();
        app.apply_update(AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: b"a\n".to_vec(),
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: b"b\n".to_vec(),
        })
        .unwrap();
        let parser = app.op_terminals.get(&(0, 0)).expect("parser exists");
        let screen = parser.screen();
        assert_eq!(screen.cell(0, 0).map(|c| c.contents()), Some("a"));
        assert_eq!(screen.cell(1, 0).map(|c| c.contents()), Some("b"));
    }

    /// Bare-`\r` chunks (progress bars: apt, curl, dd, docker pull)
    /// reset the cursor column without advancing the row, so successive
    /// chunks overwrite the current row in place. The first update's
    /// "45%" text must not survive to a second row, and row 0 must end
    /// in "46%".
    #[test]
    fn cr_terminated_chunks_overwrite_in_place() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("progress")],
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStart { index: (0, 0) })
            .unwrap();
        app.apply_update(AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: b"Downloading 45%\r".to_vec(),
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: b"Downloading 46%\r".to_vec(),
        })
        .unwrap();
        let parser = app.op_terminals.get(&(0, 0)).expect("parser exists");
        let screen = parser.screen();
        let row0: String = (0..b"Downloading 46%".len() as u16)
            .filter_map(|col| screen.cell(0, col).map(|c| c.contents()))
            .collect();
        assert_eq!(row0, "Downloading 46%");
        // The bare `\r` does not advance the cursor to row 1, so the
        // second row should be untouched (empty).
        let row1: String = (0..b"Downloading".len() as u16)
            .filter_map(|col| screen.cell(1, col).map(|c| c.contents()))
            .collect();
        assert!(
            row1.trim().is_empty(),
            "row 1 should be empty after CR-only redraw; got {row1:?}",
        );
    }

    /// Stderr events are wrapped in `\x1b[31m`...`\x1b[0m` before reaching the
    /// shared parser, so stderr characters land on the screen with a red
    /// foreground while stdout keeps whatever attributes the program set.
    #[test]
    fn stderr_styled_red_via_sgr_wrap() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("warning")],
        })
        .unwrap();
        app.apply_update(AppUpdate::OperationApplyStart { index: (0, 0) })
            .unwrap();
        app.apply_update(AppUpdate::OperationApplyStderr {
            index: (0, 0),
            stderr: b"oops".to_vec(),
        })
        .unwrap();
        let parser = app.op_terminals.get(&(0, 0)).expect("parser exists");
        let cell = parser.screen().cell(0, 0).expect("cell present");
        assert_eq!(cell.contents(), "o");
        assert!(
            matches!(cell.fgcolor(), vt100::Color::Idx(1)),
            "stderr should be red, got {:?}",
            cell.fgcolor(),
        );
    }

    /// The pane shows an output's chunks as they come, so it says, in a
    /// line of lusid's own, where the stream takes no more of them, and
    /// how much it left out before the output's end. The first comes
    /// where the output left the cursor in the middle of a line, and
    /// starts a line of its own. The second comes after a line the output
    /// was redrawing, and takes its place.
    #[test]
    fn the_op_pane_says_where_an_output_is_cut_and_how_much_of_it_was_left_out() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("noisy")],
        })
        .unwrap();
        let stdout = |text: &str| AppUpdate::OperationApplyStdout {
            index: (0, 0),
            stdout: text.as_bytes().to_vec(),
        };
        for update in [
            AppUpdate::OperationApplyStart { index: (0, 0) },
            stdout("first\n"),
            stdout("a line with no end"),
            AppUpdate::OperationApplyOutputCut {
                index: (0, 0),
                stream: OutputStream::Stdout,
            },
            stdout("12%\r"),
            AppUpdate::OperationApplyOutputLeftOut {
                index: (0, 0),
                stream: OutputStream::Stdout,
                chunks: 3,
                bytes: 42,
            },
            stdout("last\n"),
        ] {
            app.apply_update(update).unwrap();
        }

        let parser = app.op_terminals.get(&(0, 0)).expect("parser exists");
        assert_eq!(
            parser.screen().contents(),
            "first\n\
             a line with no end\n\
             [lusid: stdout past here is left out, but for its end, which comes when the \
             operation ends]\n\
             [lusid: 42 byte(s) of stdout were left out, in 3 chunk(s), and its end follows]\n\
             last"
        );
    }

    /// Any nav key (j/k/h/l/Space/n/N/PgUp/PgDn/Home/End/g/G/arrow/`/`)
    /// clears follow on each page. The exhaustive table here is so a future
    /// reader doesn't accidentally drop one of the bindings.
    #[test]
    fn follow_clears_on_nav_keys() {
        for code in [
            KeyCode::Char('j'),
            KeyCode::Char('k'),
            KeyCode::Char('h'),
            KeyCode::Char('l'),
            KeyCode::Char(' '),
            KeyCode::Char('n'),
            KeyCode::Char('N'),
            KeyCode::Char('g'),
            KeyCode::Char('G'),
            KeyCode::Char('/'),
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Home,
            KeyCode::End,
        ] {
            assert!(
                is_disabling_nav_key(code),
                "nav key {code:?} should disable follow",
            );
        }
    }

    /// Tab/focus toggle, page switches (1/2/e), view toggles (u/s),
    /// the follow toggle itself (f), and help (?) must NOT clear follow.
    #[test]
    fn follow_survives_non_nav_keys() {
        for code in [
            KeyCode::Tab,
            KeyCode::Char('1'),
            KeyCode::Char('2'),
            KeyCode::Char('e'),
            KeyCode::Char('u'),
            KeyCode::Char('s'),
            KeyCode::Char('f'),
            KeyCode::Char('?'),
            KeyCode::Char('q'),
        ] {
            assert!(
                !is_disabling_nav_key(code),
                "non-nav key {code:?} should not disable follow",
            );
        }
    }

    /// Pressing `j` on the Tree page clears follow.
    #[test]
    fn follow_pressing_j_on_tree_clears_follow() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_two_branches();
        app.tree.selected = Some(0);
        app.follow = true;
        app.handle_event_tree(KeyCode::Char('j'));
        assert!(!app.follow);
    }

    /// `Tab` swaps focus and must NOT clear follow. Operators want to be
    /// able to inspect the detail pane while their cursor still tracks the
    /// latest activity.
    #[test]
    fn follow_pressing_tab_on_tree_keeps_follow() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_two_branches();
        app.tree.selected = Some(0);
        app.follow = true;
        app.handle_event_tree(KeyCode::Tab);
        assert!(app.follow);
    }

    /// Answering the confirm prompt (Enter/y/Esc while pending_epoch is set)
    /// preserves follow so the cursor can track ops streaming in during the
    /// apply phase. Only nav keys disarm follow.
    #[test]
    fn follow_confirm_answer_preserves_follow() {
        for (key, expected_ack) in [
            (KeyCode::Char('y'), AckAction::Apply),
            (KeyCode::Enter, AckAction::Apply),
            (KeyCode::Esc, AckAction::Abort),
        ] {
            let mut app = TuiApp::new("test".into());
            app.follow = true;
            app.pending_epoch = Some((
                0,
                token_of(0),
                lusid_apply_stdio::EpochSummary {
                    ask: lusid_apply_stdio::EpochAsk::Epoch,
                    atoms_total: 1,
                    atoms_changed: 1,
                    handlers: Vec::new(),
                    change_labels: vec![],
                    truncated_count: 0,
                },
            ));
            app.handle_event(key_event(key)).unwrap();
            assert!(app.follow, "follow must survive {key:?} at confirm");
            assert_eq!(
                app.pending_answer.as_ref().map(|answer| answer.action),
                Some(expected_ack)
            );
        }
    }

    /// While an epoch ack is pending, `n` must reach the tree handler and
    /// walk to the next change rather than being swallowed as an abort
    /// alias. The change-count strip advertises `n/N walk`, so the operator
    /// must be able to use it before answering the prompt.
    #[test]
    fn pending_epoch_lets_n_walk_changes() {
        let mut app = TuiApp::new("test".into());
        app.app_view = view_with_one_change();
        app.pending_epoch = Some((
            0,
            token_of(0),
            lusid_apply_stdio::EpochSummary {
                ask: lusid_apply_stdio::EpochAsk::Epoch,
                atoms_total: 1,
                atoms_changed: 1,
                handlers: Vec::new(),
                change_labels: vec![],
                truncated_count: 0,
            },
        ));
        app.tree.selected = Some(0);

        app.handle_event(key_event(KeyCode::Char('n'))).unwrap();

        assert_eq!(app.pending_answer, None, "n must not trigger ack");
        assert!(
            app.pending_epoch.is_some(),
            "prompt stays up so the operator can still answer",
        );
        assert_eq!(
            app.tree.selected,
            Some(1),
            "n walked to the first change-bearing row",
        );
    }

    /// Hiding Ok leaves while one of them is selected must move the
    /// selection to its parent branch (the nearest still-visible ancestor
    /// in pre-order), not all the way back to the root.
    #[test]
    fn toggling_show_unchanged_clamps_selection_to_parent_branch() {
        let view = view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/1"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/1"),
                change: None,
            })
            .unwrap();
        let mut app = TuiApp::new("test".into());
        app.app_view = view;
        // Arena: 0=root, 1=alpha, 2=/a/1 (now NoChange), 3=/a/2, 4=beta, 5=/b/1
        app.tree.selected = Some(2);

        app.handle_event_tree(KeyCode::Char('u'));

        assert!(!app.tree.show_unchanged);
        assert_eq!(
            app.tree.selected,
            Some(1),
            "selection should land on the parent branch (alpha), not bounce to root",
        );
    }

    // ------------------------------------------------------------------
    // Change-count header indicator
    // ------------------------------------------------------------------

    fn render_header(width: u16, app: &TuiApp) -> ratatui::buffer::Buffer {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let backend = TestBackend::new(width, 1);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                draw_header(frame, area, app, None);
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    /// One Changed leaf surfaces the indicator with the count and the
    /// n/N walk binding.
    #[test]
    fn header_shows_change_indicator_when_one_changed() {
        let view = view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/1"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/1"),
                change: Some(lusid_resource::ResourceChange::Apt(
                    lusid_resource::apt::AptChange::Install {
                        package: "nginx".into(),
                    },
                )),
            })
            .unwrap();
        let mut app = TuiApp::new("test".into());
        app.app_view = view;
        let buffer = render_header(120, &app);
        let text = row_text(&buffer, 0);
        assert!(
            text.contains("~1 changes (n/N walk)"),
            "header missing indicator: {text:?}",
        );
    }

    /// Many Changed leaves: indicator displays the full count.
    #[test]
    fn header_shows_change_indicator_when_many_changed() {
        let view = view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/1"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/1"),
                change: Some(lusid_resource::ResourceChange::Apt(
                    lusid_resource::apt::AptChange::Install {
                        package: "a".into(),
                    },
                )),
            })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/2") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/2"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/2"),
                change: Some(lusid_resource::ResourceChange::Apt(
                    lusid_resource::apt::AptChange::Install {
                        package: "b".into(),
                    },
                )),
            })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/b/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/b/1"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/b/1"),
                change: Some(lusid_resource::ResourceChange::Apt(
                    lusid_resource::apt::AptChange::Install {
                        package: "c".into(),
                    },
                )),
            })
            .unwrap();
        let mut app = TuiApp::new("test".into());
        app.app_view = view;
        let buffer = render_header(120, &app);
        let text = row_text(&buffer, 0);
        assert!(
            text.contains("~3 changes (n/N walk)"),
            "header missing indicator: {text:?}",
        );
    }

    /// Zero changes: indicator absent (keeps the strip clean on a no-change
    /// apply).
    #[test]
    fn header_suppresses_change_indicator_when_zero() {
        let app = TuiApp::new("test".into());
        let buffer = render_header(120, &app);
        let text = row_text(&buffer, 0);
        assert!(
            !text.contains("changes (n/N walk)"),
            "header should not show indicator at zero changes: {text:?}",
        );
    }

    /// Below 80 cols the indicator is suppressed: the strip already crowds
    /// at narrow widths so we drop the optional segment to keep the rest
    /// of the strip visible on one line.
    #[test]
    fn header_suppresses_change_indicator_below_80_cols() {
        let view = view_with_two_branches()
            .update(AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") })
            .unwrap()
            .update(AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/1"),
                state: ResourceState::File(FileState::Absent),
            })
            .unwrap()
            .update(AppUpdate::ResourceChangesNode {
                atom: key("/a/1"),
                change: Some(lusid_resource::ResourceChange::Apt(
                    lusid_resource::apt::AptChange::Install {
                        package: "nginx".into(),
                    },
                )),
            })
            .unwrap();
        let mut app = TuiApp::new("test".into());
        app.app_view = view;
        let buffer = render_header(70, &app);
        let text = row_text(&buffer, 0);
        assert!(
            !text.contains("changes (n/N walk)"),
            "header should suppress indicator below 80 cols: {text:?}",
        );
    }

    /// At the boundary between epochs - epoch K's ops applied, `EpochReady`
    /// for K+1 received - the header must advance with the footer prompt
    /// instead of dangling on K with the "applying" status. Otherwise the
    /// operator sees the footer ask about epoch 2 while the header still
    /// reads "epoch 1 · applying", which contradicts what the prompt says.
    #[test]
    fn header_reflects_pending_epoch_at_boundary() {
        let mut app = TuiApp::new("test".into());
        app.app_view = epochs_view();
        app.apply_update(AppUpdate::OperationsApplyEpochAdded {
            epoch_index: 0,
            resource_epoch: 0,
            phase: Phase::Change,
            operations: vec![command_op("op-a")],
        })
        .unwrap();
        app.apply_update(AppUpdate::EpochReady {
            resource_epoch: 1,
            token: token_of(1),
            summary: lusid_apply_stdio::EpochSummary {
                ask: lusid_apply_stdio::EpochAsk::Epoch,
                atoms_total: 1,
                atoms_changed: 1,
                handlers: Vec::new(),
                change_labels: vec![],
                truncated_count: 0,
            },
        })
        .unwrap();
        let buffer = render_header(120, &app);
        let text = row_text(&buffer, 0);
        assert!(
            text.contains("epoch 2/2"),
            "header should advance to the pending epoch: {text:?}",
        );
        assert!(
            text.contains("awaiting confirm"),
            "status should reflect the confirm prompt, not 'applying': {text:?}",
        );
        assert!(
            !text.contains("applying"),
            "status must not still say 'applying' at the boundary: {text:?}",
        );
    }

    // ------------------------------------------------------------------
    // How the run ended, in the header
    // ------------------------------------------------------------------

    fn app_ended(ending: RunEnding) -> TuiApp {
        let mut app = TuiApp::new("test".into());
        app.app_view = AppView::default()
            .update(AppUpdate::RunEnded(ending))
            .unwrap();
        app
    }

    /// A plan error ends the run before any tree arrives. The header shows
    /// the run failed, with where the error is and its first line, before
    /// the process's outcome is known and after.
    #[test]
    fn status_shows_a_failed_run_after_a_plan_error() {
        let app = app_ended(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Plan {
                    file: "plan.lusid".into(),
                    span: Some(SourceSpan {
                        start: SourcePosition { line: 3, column: 9 },
                        end: SourcePosition {
                            line: 3,
                            column: 12,
                        },
                    }),
                },
                message: "Failed to load plan source: no such state\nsecond line".into(),
            },
        });
        assert!(app.app_view.resources.is_none(), "no tree ever arrived");

        let (status, style) = status_summary(&app, None);
        assert_eq!(
            status,
            "failed (plan): plan.lusid:3:9: Failed to load plan source: no such state"
        );
        assert_eq!(style.fg, Some(Color::Red));

        let outcome = Err(TuiError::Worker(WorkerFailure::Exited { code: 1 }));
        assert_eq!(status_summary(&app, Some(&outcome)).0, status);
    }

    /// A key conflict has no one place: its message names each item, and
    /// the header shows it under the kind's own word.
    #[test]
    fn status_shows_a_failed_run_after_a_key_conflict() {
        let message = "items that declare file:/etc/motd want different things for it: \
                       motd in plan.lusid, web/motd in plans/web.lusid";
        let app = app_ended(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::KeyConflict {
                    key: "file:/etc/motd".parse().unwrap(),
                    places: vec![
                        ConflictPlace {
                            path: "motd".parse().unwrap(),
                            file: "plan.lusid".into(),
                        },
                        ConflictPlace {
                            path: "web/motd".parse().unwrap(),
                            file: "plans/web.lusid".into(),
                        },
                    ],
                },
                message: message.into(),
            },
        });

        let (status, style) = status_summary(&app, None);
        assert_eq!(status, format!("failed (key-conflict): {message}"));
        assert_eq!(style.fg, Some(Color::Red));
    }

    /// A parse probes no machine, so the header of one that succeeded says
    /// that the plan was read, and "no changes" is an apply's alone.
    #[test]
    fn status_shows_a_parse_that_succeeded_as_plan_read_and_an_apply_as_no_changes() {
        let ended = |kind: RunKind| {
            let run = RunName::new("2026-12-06T02:36:43Z".parse().unwrap(), kind);
            let start = RunStart::new(run, "plan.lusid".to_owned(), Vec::new());
            let mut app = TuiApp::new("test".into());
            app.app_view = AppView::default()
                .update(AppUpdate::RunStarted(start))
                .unwrap()
                .update(AppUpdate::RunEnded(RunEnding::Succeeded {
                    had_changes: false,
                }))
                .unwrap();
            app
        };

        let (parse, _) = status_summary(&ended(RunKind::Parse), Some(&Ok(())));
        let (apply, _) = status_summary(&ended(RunKind::Apply), Some(&Ok(())));

        assert_eq!(parse, "plan read");
        assert_eq!(apply, "no changes");
    }

    /// Once its tree has come and before its first epoch's work, the
    /// header says "previewing" of a preview and "planning" of any other
    /// run. Before the tree, neither.
    #[test]
    fn status_says_previewing_of_a_preview_and_planning_of_another_run_once_the_tree_has_come() {
        for (kind, word) in [
            (RunKind::Preview, "previewing"),
            (RunKind::Apply, "planning"),
        ] {
            let mut events = run_begins(kind, web_selection(), web_tree(), WEB_EPOCHS).into_iter();
            let mut app = TuiApp::new("test".into());
            let started = events.next().expect("the run's start");
            assert!(matches!(started, AppUpdate::RunStarted(_)), "{started:?}");
            app.apply_update(started).unwrap();
            assert_eq!(status_summary(&app, None).0, "waiting for plan", "{kind:?}");
            for event in events {
                app.apply_update(event).unwrap();
            }
            assert_eq!(status_summary(&app, None).0, word, "{kind:?}");
        }
    }

    #[test]
    fn status_shows_an_aborted_run_with_its_epoch() {
        let app = app_ended(RunEnding::Aborted {
            resource_epoch: 1,
            at: AbortedAt::Ask,
            by: AbortedBy::No,
        });
        let outcome = Err(TuiError::Worker(WorkerFailure::Exited { code: 130 }));
        let (status, _) = status_summary(&app, Some(&outcome));
        assert_eq!(status, "aborted at epoch 2");
    }

    #[test]
    fn status_shows_a_run_that_needs_approval_with_its_epoch() {
        let app = app_ended(RunEnding::NeedsApproval {
            resource_epoch: 3,
            ask: EpochAsk::Unknown,
            differences: vec![Unapproved {
                atom: AtomKey::new("command", "check"),
                difference: Difference::WasUnknown {},
            }],
        });
        let outcome = Err(TuiError::Worker(WorkerFailure::Exited { code: 4 }));
        let (status, style) = status_summary(&app, Some(&outcome));
        assert_eq!(status, "needs approval at epoch 4");
        assert_eq!(style.fg, Some(Color::Yellow));
    }

    /// The TUI reads each line through the stream's reader: a stream of
    /// the version it knows is folded, and one of another version, or that
    /// opens with none, is refused before anything of it is.
    #[test]
    fn a_line_is_folded_only_from_a_stream_that_opens_with_the_known_version() {
        let mut app = TuiApp::new("test".into());
        app.read_line(&version_line(STREAM_VERSION)).unwrap();
        app.read_line(SUCCEEDED_LINE).unwrap();
        assert_eq!(
            app.app_view.ending,
            Some(RunEnding::Succeeded { had_changes: false })
        );
        app.end_stream().expect("the final event was read");

        let other = STREAM_VERSION + 1;
        let mut app = TuiApp::new("test".into());
        let refused = app.read_line(&version_line(other));
        assert!(
            matches!(
                refused,
                Err(TuiError::Stream(StreamError::UnknownVersion { read, known }))
                    if read == other && known == STREAM_VERSION
            ),
            "{refused:?}"
        );

        let mut app = TuiApp::new("test".into());
        let refused = app.read_line(SUCCEEDED_LINE);
        assert!(
            matches!(
                refused,
                Err(TuiError::Stream(StreamError::NoVersion { .. }))
            ),
            "{refused:?}"
        );
        assert_eq!(app.app_view.ending, None, "nothing was folded");
    }

    /// A stream that ends with no final event, as when the worker is
    /// killed, is a failed run once the worker is seen to end, whatever
    /// the view had reached. Until then the stream's end says nothing of
    /// the run: a session that closes cuts it too.
    #[test]
    fn status_shows_a_stream_with_no_final_event_as_failed_once_its_worker_was_seen_to_end() {
        let mut app = TuiApp::new("test".into());
        assert_eq!(status_summary(&app, None).0, "waiting for plan");

        let refused = app.end_stream();
        assert!(
            matches!(refused, Err(StreamError::NoFinalEvent)),
            "{refused:?}"
        );
        let (status, style) = status_summary(&app, None);
        assert_eq!(status, STREAM_ENDED);
        assert_eq!(style.fg, Some(Color::Yellow));
        assert_eq!(run_failure(&app), None);

        app.child_exited = true;
        let (status, style) = status_summary(&app, Some(&Ok(())));
        assert_eq!(
            status,
            "failed: the worker's stream ended with no final event"
        );
        assert_eq!(style.fg, Some(Color::Red));
        let (title, _) = run_failure(&app).expect("the page says why nothing comes");
        assert_eq!(title, "failed");
    }

    /// A stream cut by its session's close, with no word of the worker's
    /// end, says nothing of the run: the screen calls it no failure, and
    /// says that how the run goes is not known here.
    #[test]
    fn status_shows_a_stream_cut_by_its_session_s_close_as_a_closed_session_and_not_as_failed() {
        let mut app = TuiApp::new("test".into());
        let _ = app.end_stream();
        let outcome = Err(TuiError::Worker(WorkerFailure::NoStatus));
        app.child_exited = true;
        app.end_not_reported = end_not_reported(&outcome);

        let (status, style) = status_summary(&app, Some(&outcome));
        assert_eq!(status, SESSION_CLOSED);
        assert_eq!(style.fg, Some(Color::Yellow));
        let (title, text) = run_failure(&app).expect("the page says why nothing comes");
        assert_eq!(
            (title.as_str(), text.as_str()),
            ("session closed", SESSION_CLOSED_PAGE)
        );

        // A worker that was seen to end is a failed run.
        let exited = Err(TuiError::Worker(WorkerFailure::Exited { code: 101 }));
        assert!(!end_not_reported(&exited));
        assert!(
            status_summary(&app, Some(&exited))
                .0
                .starts_with("process error: ")
        );
    }

    /// A run that succeeded and whose worker then ended badly is no clean
    /// run: the process's error shows.
    #[test]
    fn status_shows_a_process_error_over_a_succeeded_ending() {
        let mut app = app_ended(RunEnding::Succeeded { had_changes: true });
        assert_eq!(
            status_summary(&app, None).0,
            "complete (waiting for process)"
        );

        app.child_exited = true;
        assert_eq!(status_summary(&app, Some(&Ok(()))).0, "complete");

        let outcome = Err(TuiError::Worker(WorkerFailure::Signaled { signal: 9 }));
        let (status, style) = status_summary(&app, Some(&outcome));
        assert!(status.starts_with("process error: "), "{status}");
        assert_eq!(style.fg, Some(Color::Red));
    }

    /// The epoch label ends on the last epoch only for a run that
    /// succeeded. A run that was aborted or needs approval stays on the
    /// epoch it stopped at.
    #[test]
    fn epoch_label_follows_how_the_run_ended() {
        let view = AppView::default()
            .update(AppUpdate::PipelineInfo {
                resource_epochs_total: 3,
                atom_epoch: BTreeMap::new(),
            })
            .unwrap();

        let succeeded = view
            .clone()
            .update(AppUpdate::RunEnded(RunEnding::Succeeded {
                had_changes: false,
            }))
            .unwrap();
        assert_eq!(epoch_label(&succeeded, None, None), "epoch 3/3");

        let aborted = view
            .clone()
            .update(AppUpdate::RunEnded(RunEnding::Aborted {
                resource_epoch: 1,
                at: AbortedAt::Ask,
                by: AbortedBy::No,
            }))
            .unwrap();
        assert_eq!(epoch_label(&aborted, None, None), "epoch 2/3");

        let needs_approval = view
            .update(AppUpdate::RunEnded(RunEnding::NeedsApproval {
                resource_epoch: 1,
                ask: EpochAsk::Unknown,
                differences: Vec::new(),
            }))
            .unwrap();
        assert_eq!(epoch_label(&needs_approval, None, None), "epoch 2/3");
    }

    // ------------------------------------------------------------------
    // A run's screen
    // ------------------------------------------------------------------

    /// A plan error ends the run before the tree comes. The body shows the
    /// error whole, with its plan file, line and column, where it would
    /// wait for the tree, on both pages that draw one.
    #[test]
    fn after_a_plan_error_the_screen_shows_the_error_with_its_place_and_waits_for_no_tree() {
        let error = RunError {
            kind: RunErrorKind::Plan {
                file: "plans/web.lusid".into(),
                span: Some(SourceSpan {
                    start: SourcePosition { line: 3, column: 7 },
                    end: SourcePosition {
                        line: 3,
                        column: 14,
                    },
                }),
            },
            message: "unknown field 'pakages'\nexpected one of: packages".into(),
        };
        let mut app = app_after_run(
            "apply web",
            vec![AppUpdate::RunEnded(RunEnding::Failed { error })],
        );

        for page in [UiPage::Tree, UiPage::Epochs] {
            app.page = page;
            let screen = draw_screen(&mut app);
            // The header holds the first line too, so the body is read
            // below the header and the tab strip.
            let body = screen.lines().skip(2).collect::<Vec<_>>().join("\n");
            assert!(
                body.contains("plans/web.lusid:3:7: unknown field 'pakages'"),
                "{page:?}: the error and its place:\n{screen}"
            );
            assert!(
                body.contains("expected one of: packages"),
                "{page:?}: the error whole:\n{screen}"
            );
            assert!(
                !screen.contains("Waiting for"),
                "{page:?}: nothing is waited for:\n{screen}"
            );
        }
    }

    /// A stream that ends with no final event and no tree, from a worker
    /// that was seen to end, is a failed run, and the body says so where it
    /// would wait for the tree.
    #[test]
    fn a_stream_that_ends_with_no_tree_and_no_final_event_waits_for_no_tree() {
        let mut app = TuiApp::new("apply web".into());
        app.read_line(&version_line(STREAM_VERSION)).unwrap();
        assert!(app.end_stream().is_err(), "the stream has no final event");
        app.child_exited = true;

        let screen = draw_screen(&mut app);
        let body = screen.lines().skip(2).collect::<Vec<_>>().join("\n");
        assert!(
            body.contains("the worker's stream ended with no final event"),
            "{screen}"
        );
        assert!(!screen.contains("Waiting for"), "{screen}");
    }

    /// A probe that fails in the epoch after one that ran an operation is
    /// labeled with the probe's epoch. A run that failed before its first
    /// probe is labeled with none.
    #[test]
    fn a_run_whose_probe_fails_in_the_epoch_after_an_operation_is_labeled_with_the_probe_s_epoch() {
        let planned = || {
            vec![
                AppUpdate::ResourcesStart {},
                AppUpdate::ResourcesNode {
                    tree: two_branches(),
                },
                AppUpdate::ResourcesComplete {},
                AppUpdate::PipelineInfo {
                    resource_epochs_total: 2,
                    atom_epoch: epochs_of([("/a/1", 0), ("/a/2", 0), ("/b/1", 1)]),
                },
            ]
        };

        let mut events = planned();
        events.extend([
            AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") },
            AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("touch /a/1")],
            },
            AppUpdate::OperationApplyStart { index: (0, 0) },
            AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: None,
            },
            AppUpdate::ResourceStatesNodeStart { atom: key("/b/1") },
            AppUpdate::RunEnded(RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::Probe { atom: key("/b/1") },
                    message: "no such program".into(),
                },
            }),
        ]);
        let mut app = app_after_run("apply web", events);
        let screen = draw_screen(&mut app);
        let header = screen.lines().next().unwrap_or_default();
        assert!(header.contains("epoch 2/2"), "{header}");

        let mut events = planned();
        events.push(AppUpdate::RunEnded(RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Secrets,
                message: "no key".into(),
            },
        }));
        let mut app = app_after_run("apply web", events);
        let screen = draw_screen(&mut app);
        let header = screen.lines().next().unwrap_or_default();
        assert!(header.contains("epoch 0/2"), "{header}");
    }

    /// A handler that fails in the on-change phase of epoch 2, fired by a
    /// change to an atom of epoch 1, is labeled with epoch 2, where it ran,
    /// though the last event before the final one names the atom.
    #[test]
    fn a_run_whose_handler_fails_is_labeled_with_the_epoch_it_ran_in() {
        let events = vec![
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode {
                tree: two_branches(),
            },
            AppUpdate::ResourcesComplete {},
            AppUpdate::PipelineInfo {
                resource_epochs_total: 2,
                atom_epoch: epochs_of([("/a/1", 0), ("/a/2", 0), ("/b/1", 1)]),
            },
            AppUpdate::ResourceStatesNodeStart { atom: key("/a/1") },
            AppUpdate::ResourceStatesNodeComplete {
                atom: key("/a/1"),
                state: ResourceState::File(FileState::Absent),
            },
            AppUpdate::ResourceChangesNode {
                atom: key("/a/1"),
                change: Some(write_of("/a/1")),
            },
            AppUpdate::OperationsNode {
                atom: key("/a/1"),
                operations: PlanTree::Leaf {
                    meta: PlanMeta::default(),
                    node: command_op("write /a/1"),
                },
            },
            AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("write /a/1")],
            },
            AppUpdate::OperationApplyStart { index: (0, 0) },
            AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: None,
            },
            AppUpdate::ResourceStatesNodeStart { atom: key("/b/1") },
            AppUpdate::ResourceStatesNodeComplete {
                atom: key("/b/1"),
                state: ResourceState::File(FileState::Absent),
            },
            AppUpdate::ResourceChangesNode {
                atom: key("/b/1"),
                change: None,
            },
            AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 1,
                resource_epoch: 1,
                phase: Phase::OnChange,
                operations: vec![command_op("reload")],
            },
            AppUpdate::OperationApplyStart { index: (1, 0) },
            AppUpdate::OperationApplyComplete {
                index: (1, 0),
                error: Some("exit 1".into()),
            },
            AppUpdate::ResourceApplyFailed {
                atom: key("/a/1"),
                error: "exit 1".into(),
            },
            AppUpdate::RunEnded(RunEnding::Failed {
                error: RunError {
                    kind: RunErrorKind::Operation {
                        atoms: vec![key("/a/1")],
                    },
                    message: "exit 1".into(),
                },
            }),
        ];
        let mut app = app_after_run("apply web", events);
        let screen = draw_screen(&mut app);
        let header = screen.lines().next().unwrap_or_default();
        assert!(header.contains("epoch 2/2"), "{header}");
    }

    /// An entry of `requires` that is a key reads as the key, in the
    /// details pane of the item that holds it.
    #[test]
    fn the_details_pane_shows_a_key_entry_of_requires_as_the_key() {
        let curl = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id("curl")),
                requires: vec![PlanNodeId::Key(AtomKey::new("apt", "curl"))],
                ..PlanMeta::default()
            },
            children: vec![resource_leaf("/usr/local/bin/fetch")],
        };
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![curl],
        };
        let mut app = app_after_run(
            "apply web",
            vec![
                AppUpdate::ResourcesStart {},
                AppUpdate::ResourcesNode { tree },
                AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false }),
            ],
        );
        app.follow = false;
        app.tree.selected = Some(1);

        let screen = draw_screen(&mut app);
        assert!(screen.contains("Requires"), "{screen}");
        assert!(screen.contains("apt:curl"), "{screen}");
        assert!(!screen.contains("Key("), "{screen}");
    }

    /// An atom that two items share stands once in the tree, under the
    /// first, and the details pane lists it under each item.
    #[test]
    fn the_details_pane_shows_an_atom_two_items_share_under_each_and_the_tree_holds_it_once() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                item_branch(
                    "one",
                    Vec::new(),
                    vec![shared_leaf("/etc/motd", ["one", "again"])],
                ),
                item_branch("again", Vec::new(), vec![resource_leaf("/etc/issue")]),
            ],
        };
        // Its arena: 0=root, 1=one, 2=/etc/motd, 3=again, 4=/etc/issue.
        let mut app = app_after_run(
            "apply web",
            vec![
                AppUpdate::ResourcesStart {},
                AppUpdate::ResourcesNode { tree },
                AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false }),
            ],
        );
        app.follow = false;

        let rows = build_visible_rows(&app.app_view, &app.tree);
        let motd_rows = rows
            .iter()
            .filter(|row| row.label == "FilePresent(/etc/motd)")
            .count();
        assert_eq!(motd_rows, 1, "the tree holds the atom once: {rows:?}");

        for (item, index) in [("one", 1), ("again", 3)] {
            app.tree.selected = Some(index);
            let screen = draw_screen(&mut app);
            assert!(
                screen.contains("file  FilePresent(/etc/motd)"),
                "{item}: the shared atom is listed:\n{screen}"
            );
        }
        app.tree.selected = Some(3);
        let screen = draw_screen(&mut app);
        assert!(
            screen.contains("file  FilePresent(/etc/issue)"),
            "again: its own atom is listed too:\n{screen}"
        );
    }

    // ------------------------------------------------------------------
    // A preview
    // ------------------------------------------------------------------

    /// When each line of [`stream_of`] was written.
    const STREAM_WRITTEN: &str = "2026-12-06T02:36:43Z";

    /// [`STREAM_WRITTEN`], as a screen's clock reads it.
    fn stream_written() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_524_603)
    }

    /// The lines of a worker's stream that holds `events` after its
    /// version, each in its envelope, written at [`STREAM_WRITTEN`].
    fn stream_of(events: Vec<AppUpdate>) -> Vec<String> {
        let version = AppUpdate::StreamVersion {
            version: STREAM_VERSION,
        };
        std::iter::once(version)
            .chain(events)
            .enumerate()
            .map(|(seq, event)| {
                let at = STREAM_WRITTEN.parse().unwrap();
                serde_json::to_string(&Sequenced::at(seq as u64, at, event))
                    .expect("a line of the stream is JSON")
            })
            .collect()
    }

    /// A terminal UI that has read the whole stream of a preview that held
    /// `events`, and whose worker has exited.
    fn app_after_preview(events: Vec<AppUpdate>) -> TuiApp {
        app_after_run("preview web", events)
    }

    /// A terminal UI of `subcommand` that has read the whole stream of a
    /// run that held `events`, and whose worker has exited.
    fn app_after_run(subcommand: &str, events: Vec<AppUpdate>) -> TuiApp {
        let mut app = TuiApp::new(subcommand.into());
        for line in stream_of(events) {
            app.read_line(&line).expect("the line is folded");
        }
        app.end_stream().expect("the stream holds its final event");
        app.child_exited = true;
        app
    }

    /// The whole screen, drawn 99 columns wide, so that the tree stands
    /// above the detail and a row of the tree is a line of its own, and
    /// tall enough for the detail to hold an atom's change.
    fn draw_screen(app: &mut TuiApp) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(99, 70)).unwrap();
        terminal
            .draw(|frame| draw_ui(frame, app, Some(&Ok(()))))
            .unwrap();
        screen_text(&terminal)
    }

    /// The first line of `screen` that holds `label`: the row of the tree
    /// with that label, which stands above the detail.
    fn row_of<'a>(screen: &'a str, label: &str) -> &'a str {
        screen
            .lines()
            .find(|line| line.contains(label))
            .unwrap_or_else(|| panic!("no row holds {label}:\n{screen}"))
    }

    /// The atom [`resource_leaf`] makes for `path`.
    fn atom_of(path: &str) -> Atom {
        let PlanTree::Leaf { node, .. } = resource_leaf(path) else {
            unreachable!("`resource_leaf` makes a leaf");
        };
        node
    }

    /// A branch of the plan item `item`, which declares `handlers`.
    fn item_branch(
        item: &str,
        handlers: Vec<lusid_operation::Operation>,
        children: Vec<PlanTree<Atom>>,
    ) -> PlanTree<Atom> {
        PlanTree::Branch {
            meta: PlanMeta {
                id: Some(pi_id(item)),
                handlers,
                ..PlanMeta::default()
            },
            children,
        }
    }

    /// A write of `hello` to the file at `path`, which is not there yet.
    fn write_of(path: &str) -> lusid_resource::ResourceChange {
        use lusid_operation::operations::file::FileSource;
        use lusid_resource::file::{Content, FileChange};
        lusid_resource::ResourceChange::File(FileChange::Write {
            mode: None,
            owner: Default::default(),
            path: FilePath::new(path),
            source: FileSource::Contents(Vec::new()),
            before: None,
            after: Content::Bytes(b"hello\n".to_vec()),
            sudo: false,
        })
    }

    /// What a preview sends as it begins: what the run is, the tree and
    /// the epochs.
    fn preview_begins<const N: usize>(
        selection: Vec<lusid_plan::SelectionName>,
        tree: PlanTree<Atom>,
        epochs: [(&str, usize); N],
    ) -> Vec<AppUpdate> {
        run_begins(RunKind::Preview, selection, tree, epochs)
    }

    /// What a run of `kind` sends as it begins: what the run is, the tree
    /// and the epochs.
    fn run_begins<const N: usize>(
        kind: RunKind,
        selection: Vec<lusid_plan::SelectionName>,
        tree: PlanTree<Atom>,
        epochs: [(&str, usize); N],
    ) -> Vec<AppUpdate> {
        let run = RunName::new("2026-12-06T02:36:43Z".parse().unwrap(), kind);
        vec![
            AppUpdate::RunStarted(RunStart::new(run, "plan.lusid".to_owned(), selection)),
            AppUpdate::ResourcesStart {},
            AppUpdate::ResourcesNode { tree },
            AppUpdate::ResourcesComplete {},
            AppUpdate::PipelineInfo {
                resource_epochs_total: 2,
                atom_epoch: epochs_of(epochs),
            },
        ]
    }

    /// What a preview sends for an atom whose probe answers: the probe,
    /// then `change`, with its operations where it is one.
    fn probed(path: &str, change: Option<lusid_resource::ResourceChange>) -> Vec<AppUpdate> {
        let mut events = vec![
            AppUpdate::ResourceStatesNodeStart { atom: key(path) },
            AppUpdate::ResourceStatesNodeComplete {
                atom: key(path),
                state: ResourceState::File(FileState::Absent),
            },
            AppUpdate::ResourceChangesNode {
                atom: key(path),
                change: change.clone(),
            },
        ];
        if change.is_some() {
            events.push(AppUpdate::OperationsNode {
                atom: key(path),
                operations: PlanTree::Leaf {
                    meta: PlanMeta::default(),
                    node: command_op("write"),
                },
            });
        }
        events
    }

    /// What a preview sends last: its change set, then the final event of
    /// a run that changed nothing.
    fn preview_ends(change_set: ChangeSet) -> Vec<AppUpdate> {
        vec![
            AppUpdate::ChangeSet(change_set),
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false }),
        ]
    }

    /// The terminal UI opens on the whole preview. The plan is the item
    /// `web`, with a handler and three files: `/a` would be written, `/b`
    /// stands, and `/c`, in the second epoch, cannot be probed until `/a`
    /// is there. Once the change set is in, the screen shows each answer
    /// on its atom's row, the handler that would fire on its item's, the
    /// counts and the digest, and says that nothing was changed.
    #[test]
    fn the_terminal_ui_opens_on_the_whole_preview() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![item_branch(
                "web",
                vec![command_op("reload")],
                vec![
                    resource_leaf("/a"),
                    resource_leaf("/b"),
                    resource_leaf("/c"),
                ],
            )],
        };
        let change_set = ChangeSet::new(
            vec![
                AtomAnswer::new(&atom_of("/a"), false, Some(write_of("/a"))),
                AtomAnswer::new(&atom_of("/b"), false, None),
                AtomAnswer::unknown(&atom_of("/c"), true, Vec::new()),
            ],
            vec![FiredHandler {
                item: "web".parse().expect("a path"),
                atoms: vec![key("/a")],
                operations: vec![command_op("reload")],
                left_offline: vec![],
                owed: None,
            }],
        );
        let digest = change_set.digest().to_string();
        let mut events = preview_begins(Vec::new(), tree, [("/a", 0), ("/b", 0), ("/c", 1)]);
        events.extend(probed("/a", Some(write_of("/a"))));
        events.extend(probed("/b", None));
        // The probe of `/c` starts and has no answer: the change set says
        // that it is unknown.
        events.push(AppUpdate::ResourceStatesNodeStart { atom: key("/c") });
        events.extend(preview_ends(change_set));

        let mut app = app_after_preview(events);
        let screen = draw_screen(&mut app);

        // The header says that a preview ended and what it found. The view
        // holds a change, and the header of an apply that made one reads
        // `complete`.
        assert!(app.app_view.had_changes, "the preview found a change");
        assert!(
            screen.contains("preview ended: 1 of 3 atom(s) would change, 1 unknown"),
            "the header:\n{screen}"
        );
        assert!(!screen.contains("complete"), "no `complete`:\n{screen}");

        assert!(screen.contains(&digest), "the digest:\n{screen}");
        assert!(
            screen.contains("1 of 3 atom(s) would change, 1 unknown, 1 handler(s) would fire"),
            "the counts:\n{screen}"
        );
        assert!(
            screen.contains("nothing was changed"),
            "that nothing was changed:\n{screen}"
        );

        for (atom, answer) in [
            ("FilePresent(/a)", "would change: added"),
            ("FilePresent(/b)", "would not change"),
            ("FilePresent(/c)", "unknown"),
        ] {
            let row = row_of(&screen, atom);
            assert!(row.contains(answer), "the answer of {atom}: {row}");
        }
        let item = row_of(&screen, "▼ web");
        assert!(
            item.contains("would fire: Command(reload)"),
            "the handler that would fire: {item}"
        );

        // The screen opens at the top of the tree, with nothing left to
        // follow.
        assert!(!app.follow, "follow ended with the preview");
        assert_eq!(app.tree.selected, Some(ROOT_ARENA_INDEX));

        // The change is one `n` away from its item, with its diff.
        app.handle_event(key_event(KeyCode::Char('n'))).unwrap();
        app.handle_event(key_event(KeyCode::Char('n'))).unwrap();
        let screen = draw_screen(&mut app);
        assert!(
            screen.contains("preview: would change: added"),
            "the atom's answer in its detail:\n{screen}"
        );
        assert!(screen.contains("hello"), "the diff:\n{screen}");
    }

    /// A terminal UI of an apply that has read `events` after the stream's
    /// version, and whose stream has not ended: what it asks, it asks now.
    fn app_asked(events: Vec<AppUpdate>) -> TuiApp {
        let mut app = TuiApp::new("apply web".into());
        for line in stream_of(events) {
            app.read_line(&line).expect("the line is folded");
        }
        app
    }

    /// An apply of the item `web`, which declares `/a` and `/c` and the
    /// handler `reload`: epoch 1 has probed `/c`, found that it changes,
    /// and asks `ask` about that change and the handler it fires. The
    /// worker left two more changes out of the summary.
    fn asked_about_c(ask: lusid_apply_stdio::EpochAsk) -> TuiApp {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![item_branch(
                "web",
                vec![command_op("reload")],
                vec![resource_leaf("/a"), resource_leaf("/c")],
            )],
        };
        let mut events = run_begins(RunKind::Apply, Vec::new(), tree, [("/a", 0), ("/c", 1)]);
        events.extend(probed("/c", Some(write_of("/c"))));
        events.push(AppUpdate::EpochReady {
            resource_epoch: 1,
            token: token_of(1),
            summary: lusid_apply_stdio::EpochSummary {
                ask,
                atoms_total: 1,
                atoms_changed: 1,
                handlers: vec![FiredHandler {
                    item: "web".parse().expect("a path"),
                    atoms: vec![key("/c")],
                    operations: vec![command_op("reload")],
                    left_offline: vec![],
                    owed: None,
                }],
                change_labels: vec![lusid_apply_stdio::ChangeLabel {
                    atom: key("/c"),
                    kind: lusid_apply_stdio::ChangeKind::Added,
                    summary: "write /c".to_string(),
                }],
                truncated_count: 2,
            },
        });
        app_asked(events)
    }

    /// The ask of a run held to a change set says that the run is held to
    /// one and that the rest of the epoch is as approved, and names the
    /// change the preview could not know by its atom's key, and the
    /// handler it fires by its item's path, with its operations, and
    /// counts the changes the worker left out. The header says what is
    /// asked. An epoch's ask, in an apply with no change set, names the
    /// handler too, and says nothing of a change set.
    #[test]
    fn the_ask_of_a_run_held_to_a_change_set_says_so_and_names_the_atom_and_the_handler() {
        let mut app = asked_about_c(lusid_apply_stdio::EpochAsk::Unknown);
        let screen = draw_screen(&mut app);
        assert!(
            screen.contains("held to an approved change set"),
            "that the run is held to one:\n{screen}"
        );
        assert!(
            screen.contains("the rest of epoch 2 of 2 is as approved"),
            "that the rest is as approved:\n{screen}"
        );
        assert!(
            screen.contains("• file:/c: added: write /c"),
            "the atom's key, with its change:\n{screen}"
        );
        assert!(
            screen.contains("  and 2 more"),
            "the changes left out, counted:\n{screen}"
        );
        assert!(
            screen.contains("awaiting confirm of a change the preview could not know"),
            "the header:\n{screen}"
        );
        assert!(
            screen.contains("web fires: Command(reload), on a change of file:/c"),
            "the handler's item path, with its operations:\n{screen}"
        );

        let mut app = asked_about_c(lusid_apply_stdio::EpochAsk::Epoch);
        let screen = draw_screen(&mut app);
        assert!(
            screen.contains("web fires: Command(reload), on a change of file:/c"),
            "an epoch's ask names the handler:\n{screen}"
        );
        assert!(
            !screen.contains("change set"),
            "an epoch's ask is held to no change set:\n{screen}"
        );
    }

    /// An ask that shows a handler the run carried in names the run that
    /// left it owed, and no change: it fires whether or not an atom of its
    /// item changes.
    #[test]
    fn the_ask_shows_a_handler_the_run_carried_in_as_left_owed_by_its_run() {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![item_branch(
                "web",
                vec![command_op("reload")],
                vec![resource_leaf("/a")],
            )],
        };
        let mut events = run_begins(RunKind::Apply, Vec::new(), tree, [("/a", 0)]);
        events.extend(probed("/a", None));
        events.push(AppUpdate::EpochReady {
            resource_epoch: 0,
            token: token_of(1),
            summary: lusid_apply_stdio::EpochSummary {
                ask: lusid_apply_stdio::EpochAsk::Epoch,
                atoms_total: 1,
                atoms_changed: 0,
                handlers: vec![FiredHandler {
                    item: "web".parse().expect("a path"),
                    atoms: vec![key("/a")],
                    operations: vec![command_op("reload")],
                    left_offline: vec![],
                    owed: Some("20261206-023643-123-apply".parse().expect("a run's name")),
                }],
                change_labels: Vec::new(),
                truncated_count: 0,
            },
        });
        let mut app = app_asked(events);

        let screen = draw_screen(&mut app);

        assert!(
            screen.contains(
                "web fires: Command(reload), left owed by the run 20261206-023643-123-apply"
            ),
            "the handler, as owed:\n{screen}"
        );
        assert!(!screen.contains("on a change of"), "no change:\n{screen}");
    }

    /// While a preview probes, the header says that it previews, where an
    /// apply's says that it plans. A preview that succeeds sends its change
    /// set, so one whose stream ends as succeeded with none is at fault:
    /// the header says so, in the style of a failed run, and never reads
    /// as an apply's does.
    #[test]
    fn status_shows_a_preview_in_flight_as_previewing_and_one_that_ended_with_no_change_set_as_that()
     {
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![resource_leaf("/a")],
        };
        let mut events = preview_begins(Vec::new(), tree, [("/a", 0)]);
        events.extend(probed("/a", Some(write_of("/a"))));
        let mut app = TuiApp::new("preview web".into());
        for line in stream_of(events) {
            app.read_line(&line).expect("the line is folded");
        }
        assert_eq!(status_summary(&app, None).0, "previewing");

        app.apply_update(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: false,
        }))
        .unwrap();
        app.child_exited = true;
        assert!(app.app_view.had_changes, "the preview found a change");
        let (status, style) = status_summary(&app, Some(&Ok(())));
        assert_eq!(status, "preview ended, and its stream lacks the change set");
        assert_eq!(style.fg, Some(Color::Red));
    }

    /// That an atom is left out is the fold's word, which the run says as
    /// it opens, with a change set or with none. An atom that a change set
    /// has no answer for is not called left out for that.
    #[test]
    fn an_atom_is_called_left_out_where_the_fold_marks_it_and_nowhere_else() {
        let answers = vec![AtomAnswer::new(&atom_of("/a"), false, None)];
        let selection = vec!["alpha".parse().expect("a path")];
        let part = ChangeSet::of_selection(selection, answers, Vec::new());
        let resource = atom_of("/b").resource;
        let planned = LeafState::Planned {
            resource: resource.clone(),
        };
        let left_out = LeafState::LeftOut {
            resource: resource.clone(),
            to: None,
        };
        let left_to_the_user = LeafState::LeftOut {
            resource,
            to: Some(Side::User),
        };

        assert!(Found::of(&planned, Some(&part), &key("/b")).is_none());
        assert!(matches!(
            Found::of(&planned, Some(&part), &key("/a")),
            Some(Found::Answered(_))
        ));
        for change_set in [Some(&part), None] {
            assert!(matches!(
                Found::of(&left_out, change_set, &key("/b")),
                Some(Found::LeftOut(None))
            ));
            let left = Found::of(&left_to_the_user, change_set, &key("/b")).expect("left");
            assert_eq!(left.words(), "left to the user's side");
        }
    }

    /// A row is one line: a failed probe's holds the first line of its
    /// message, and an unknown atom's what it waits on.
    #[test]
    fn a_preview_s_words_for_an_atom_say_that_its_probe_failed_and_what_an_unknown_atom_waits_on() {
        let failed = AtomAnswer::failed(&atom_of("/a"), false, "sudo: no\nmore".to_owned());
        assert_eq!(Found::Answered(&failed).words(), "probe failed: sudo: no");
        let unknown = AtomAnswer::unknown(&atom_of("/b"), false, vec![key("/a")]);
        assert_eq!(
            Found::Answered(&unknown).words(),
            "unknown: waits on file:/a"
        );
    }

    #[test]
    fn a_preview_s_words_for_an_atom_say_what_an_apply_would_leave_of_it_offline() {
        let left = AtomAnswer {
            left_offline: Some(Left::Start),
            ..AtomAnswer::new(&atom_of("/a"), false, None)
        };
        assert_eq!(
            Found::Answered(&left).words(),
            "would not change, left not started: nothing can start on a machine that is not booted"
        );
    }

    /// The plan of the tests of a selection: the item `alpha` and its two
    /// files, and `beta` and `gamma`, of one file each.
    fn parts_tree() -> PlanTree<Atom> {
        PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                item_branch(
                    "alpha",
                    Vec::new(),
                    vec![resource_leaf("/a/1"), resource_leaf("/a/2")],
                ),
                item_branch("beta", Vec::new(), vec![resource_leaf("/b/1")]),
                item_branch("gamma", Vec::new(), vec![resource_leaf("/c/1")]),
            ],
        }
    }

    const PARTS_EPOCHS: [(&str, usize); 4] = [("/a/1", 0), ("/a/2", 0), ("/b/1", 1), ("/c/1", 0)];

    /// The names of a selection of `beta` in [`parts_tree`].
    fn beta() -> Vec<SelectionName> {
        vec!["beta".parse().expect("a path")]
    }

    /// What a run of [`beta`] says it covers, before its first probe:
    /// `/b/1`, and `/a/1`, which that file requires. It leaves out `/a/2`
    /// and `/c/1`.
    fn covers_beta() -> AppUpdate {
        let covered = |path: &str, pulled_in: bool| lusid_apply_stdio::Covered {
            atom: key(path),
            pulled_in,
        };
        AppUpdate::RunCovers {
            covered: vec![covered("/a/1", true), covered("/b/1", false)],
        }
    }

    /// The change set of a preview of [`beta`]: `/a/1` stands, and `/b/1`
    /// would be written.
    fn beta_change_set() -> ChangeSet {
        let a = AtomAnswer {
            pulled_in: true,
            ..AtomAnswer::new(&atom_of("/a/1"), false, None)
        };
        let b = AtomAnswer::new(&atom_of("/b/1"), false, Some(write_of("/b/1")));
        ChangeSet::of_selection(beta(), vec![a, b], Vec::new())
    }

    /// `screen` shows each atom that a run of [`beta`] leaves out as left
    /// out, and neither such an atom nor an item that holds no other as
    /// one that waits. `said` is which screen it is.
    fn assert_shows_what_beta_leaves_out(screen: &str, said: &str) {
        let waiting = Badge::Planned.glyph();
        for left_out in ["FilePresent(/a/2)", "FilePresent(/c/1)"] {
            let row = row_of(screen, left_out);
            assert!(
                row.contains("left out"),
                "{said}: {left_out} is left out: {row}"
            );
            assert!(
                !row.contains(waiting),
                "{said}: {left_out} does not wait: {row}"
            );
        }
        let item = row_of(screen, "▼ gamma");
        assert!(
            !item.contains(waiting),
            "{said}: gamma does not wait: {item}"
        );
    }

    /// Go to `/a/2`, which a run of [`beta`] leaves out, and return the
    /// screen: its detail says that the atom is left out, and why. `said`
    /// is which screen it is.
    fn detail_of_an_atom_beta_leaves_out(app: &mut TuiApp, said: &str) -> String {
        app.follow = false;
        app.tree.selected = app.app_view.index_of_atom(&key("/a/2"));
        let screen = draw_screen(app);
        assert!(
            screen.contains("Left out (the selection does not cover it)"),
            "{said}: the atom's detail:\n{screen}"
        );
        assert!(
            !screen.contains("Planned (not started)"),
            "{said}:\n{screen}"
        );
        screen
    }

    /// A run told a side leaves each atom of the other. Its row says the
    /// side it is left to, and so does its detail, with the side the run
    /// applies: it is not shown as one that waits for its probe. The run
    /// says what it leaves as it opens, so the screen shows this before
    /// any change set is in, in an apply as in a preview.
    #[test]
    fn an_atom_a_run_of_a_side_leaves_is_shown_as_left_to_the_other_side() {
        let mut events = preview_begins(Vec::new(), parts_tree(), PARTS_EPOCHS);
        events.push(AppUpdate::RunLeaves {
            side: Side::Machine,
            atoms: vec![key("/a/2"), key("/c/1")],
        });
        events.extend(probed("/a/1", None));

        let mut app = TuiApp::new("preview web".into());
        for line in stream_of(events) {
            app.read_line(&line).expect("the line is folded");
        }
        let screen = draw_screen(&mut app);

        let waiting = Badge::Planned.glyph();
        for left in ["FilePresent(/a/2)", "FilePresent(/c/1)"] {
            let row = row_of(&screen, left);
            assert!(row.contains("left to the user's side"), "{left}: {row}");
            assert!(!row.contains(waiting), "{left} does not wait: {row}");
        }
        app.follow = false;
        app.tree.selected = app.app_view.index_of_atom(&key("/a/2"));
        let screen = draw_screen(&mut app);
        assert!(
            screen.contains("Left to the user's side (this run applies the machine's side)"),
            "the atom's detail:\n{screen}"
        );
        assert!(!screen.contains("Planned (not started)"), "{screen}");
    }

    /// The preview of a selection covers a part of the plan: the atoms its
    /// names name and those pulled in for them. An atom it leaves out is
    /// never probed. Its row says that it is left out, and so does its
    /// detail: it is not shown as one that waits for its probe. The run
    /// says what it covers as it opens, so the screen shows this before
    /// the change set is in, as it would for a preview that fails and
    /// sends none.
    #[test]
    fn an_atom_the_selection_leaves_out_is_shown_as_left_out() {
        let mut events = preview_begins(beta(), parts_tree(), PARTS_EPOCHS);
        events.push(covers_beta());
        events.extend(probed("/a/1", None));
        events.extend(probed("/b/1", Some(write_of("/b/1"))));
        events.extend(preview_ends(beta_change_set()));
        let lines = stream_of(events);
        let (probes, change_set_and_end) = lines.split_at(lines.len() - 2);

        let mut app = TuiApp::new("preview web".into());
        for line in probes {
            app.read_line(line).expect("the line is folded");
        }
        let screen = draw_screen(&mut app);
        assert_shows_what_beta_leaves_out(&screen, "before the change set");

        for line in change_set_and_end {
            app.read_line(line).expect("the line is folded");
        }
        app.end_stream().expect("the stream holds its final event");
        app.child_exited = true;
        let screen = draw_screen(&mut app);

        assert!(
            screen.contains("selection: beta: 1 atom(s) selected and 1 pulled in, of the plan's 4"),
            "what the selection covers:\n{screen}"
        );
        assert_shows_what_beta_leaves_out(&screen, "after the preview");
        // An atom that is covered says how.
        let pulled_in = row_of(&screen, "FilePresent(/a/1)");
        assert!(
            pulled_in.contains("would not change, pulled in"),
            "{pulled_in}"
        );
        let selected = row_of(&screen, "FilePresent(/b/1)");
        assert!(selected.contains("would change: added"), "{selected}");

        detail_of_an_atom_beta_leaves_out(&mut app, "after the preview");
    }

    /// What an apply of [`beta`] sends after its opening: `/a/1` stands,
    /// and `/b/1` is written. The last five lines are the write and the
    /// final event.
    fn beta_apply() -> Vec<String> {
        let mut events = run_begins(RunKind::Apply, beta(), parts_tree(), PARTS_EPOCHS);
        events.push(covers_beta());
        events.extend(probed("/a/1", None));
        events.extend(probed("/b/1", Some(write_of("/b/1"))));
        events.extend([
            AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 1,
                phase: Phase::Change,
                operations: vec![command_op("write")],
            },
            AppUpdate::OperationApplyStart { index: (0, 0) },
            AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: None,
            },
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: true }),
        ]);
        stream_of(events)
    }

    /// An apply of a selection says which atoms it covers before its first
    /// probe. Its screen shows each other atom as left out, never as one
    /// that waits for its probe: in the middle of the run, and after its
    /// final event. The atom's detail says so too, with no word of a
    /// preview, since an apply's screen holds none.
    #[test]
    fn an_apply_of_a_selection_shows_an_atom_it_leaves_out_as_left_out_while_it_runs_and_after() {
        let lines = beta_apply();
        // The run is in its second epoch, with the write of `/b/1` out.
        let (so_far, rest) = lines.split_at(lines.len() - 2);

        let mut app = TuiApp::new("apply web".into());
        for line in so_far {
            app.read_line(line).expect("the line is folded");
        }
        let screen = draw_screen(&mut app);
        assert!(screen.contains("applying"), "the header:\n{screen}");
        assert_shows_what_beta_leaves_out(&screen, "in the middle of the run");
        let detail = detail_of_an_atom_beta_leaves_out(&mut app, "in the middle of the run");
        assert!(!detail.contains("preview"), "no preview:\n{detail}");

        for line in rest {
            app.read_line(line).expect("the line is folded");
        }
        app.end_stream().expect("the stream holds its final event");
        app.child_exited = true;
        let screen = draw_screen(&mut app);
        assert!(screen.contains("complete"), "the header:\n{screen}");
        assert_shows_what_beta_leaves_out(&screen, "after the final event");
        detail_of_an_atom_beta_leaves_out(&mut app, "after the final event");
    }

    /// Ctrl-C ends the terminal UI, as `q` does. The terminal is in raw
    /// mode, so the key raises no signal and is read as any other. It ends
    /// the UI where `q` is a letter too, in the filter's prompt. Any other
    /// key pressed with Ctrl is still dropped.
    #[test]
    fn ctrl_c_ends_the_terminal_ui_as_q_does() {
        let ctrl = |key: char| Event::Key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL));
        let on = |page: UiPage| {
            let mut app = TuiApp::new("test".into());
            app.page = page;
            app
        };

        for page in [UiPage::Tree, UiPage::Epochs, UiPage::Stderr] {
            let q = on(page).handle_event(key_event(KeyCode::Char('q')));
            assert!(q.unwrap(), "q ends the UI on {page:?}");
            let ctrl_c = on(page).handle_event(ctrl('c'));
            assert!(ctrl_c.unwrap(), "Ctrl-C ends the UI on {page:?}");
            let ctrl_q = on(page).handle_event(ctrl('q'));
            assert!(!ctrl_q.unwrap(), "Ctrl-Q is dropped on {page:?}");
            let c = on(page).handle_event(key_event(KeyCode::Char('c')));
            assert!(!c.unwrap(), "c alone ends nothing on {page:?}");
        }

        let mut help = on(UiPage::Tree);
        help.show_help = true;
        assert!(help.handle_event(ctrl('c')).unwrap(), "under the help");

        let mut filter = on(UiPage::Tree);
        filter.tree.filter_editing = true;
        let q = filter.handle_event(key_event(KeyCode::Char('q')));
        assert!(!q.unwrap(), "q is a letter of the filter");
        assert_eq!(filter.tree.filter, "q");
        assert!(filter.handle_event(ctrl('c')).unwrap(), "in the filter");
    }

    /// `q` during a run leaves the run: the screen ends, and says that it
    /// was left before the run's end, so that `lusid` can say which run
    /// goes on without it. Once the stream has said how the run ended, or
    /// the worker has, `q` leaves no run.
    #[test]
    fn q_during_a_run_leaves_the_run_in_flight_and_q_after_its_end_leaves_none() {
        let lines = beta_apply();
        let (in_flight, final_event) = lines.split_at(lines.len() - 1);

        let mut screen = Screen::new();
        read(&mut screen, "apply web", in_flight);
        assert!(press(&mut screen, KeyCode::Char('q')), "q ends the UI");
        assert!(screen.app.leaves_a_run_in_flight(), "the run has not ended");
        // So the screen that was left says so, which `lusid` turns into
        // the run it names as it goes.
        let left = left_as(&screen.app, None, Ok(()));
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");

        // The final event is read: the run has ended, whatever is known of
        // its worker.
        read(&mut screen, "apply web", final_event);
        assert!(press(&mut screen, KeyCode::Char('q')), "q ends the UI");
        assert!(!screen.app.leaves_a_run_in_flight());
        assert!(left_as(&screen.app, None, Ok(())).is_ok());

        // A worker that ended with no final event left no run in flight:
        // the screen ends as that worker did.
        let mut screen = Screen::new();
        read(&mut screen, "apply web", in_flight);
        screen.app.child_exited = true;
        screen.app.child_failed = true;
        assert!(press(&mut screen, KeyCode::Char('q')), "q ends the UI");
        assert!(!screen.app.leaves_a_run_in_flight());
        let failed = Err(WorkerFailure::Exited { code: 1 }.into());
        let ended = left_as(&screen.app, Some(failed), Ok(()));
        assert!(
            matches!(
                ended,
                Err(TuiError::Worker(WorkerFailure::Exited { code: 1 }))
            ),
            "{ended:?}"
        );
    }

    // ------------------------------------------------------------------
    // `lusid apply` on a terminal: the preview, one approval, then the run
    // ------------------------------------------------------------------

    /// The plan of these tests: the item `web` and its two files, `/a` in
    /// the first epoch and `/b` in the second.
    fn web_tree() -> PlanTree<Atom> {
        PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![item_branch(
                "web",
                Vec::new(),
                vec![resource_leaf("/a"), resource_leaf("/b")],
            )],
        }
    }

    const WEB_EPOCHS: [(&str, usize); 2] = [("/a", 0), ("/b", 1)];

    /// The names of a selection of the whole of [`web_tree`].
    fn web_selection() -> Vec<SelectionName> {
        vec!["web".parse().expect("a path")]
    }

    /// The change set of a preview of [`web_tree`] under [`web_selection`]
    /// that finds `a` for `/a`, a write or no change, and `b` for `/b`.
    fn web_change_set(a: Option<lusid_resource::ResourceChange>, b: AtomAnswer) -> ChangeSet {
        let a = AtomAnswer::new(&atom_of("/a"), false, a);
        ChangeSet::of_selection(web_selection(), vec![a, b], Vec::new())
    }

    /// The lines of the stream of the preview that ends with `change_set`.
    fn web_preview(change_set: &ChangeSet) -> Vec<String> {
        let mut events = preview_begins(web_selection(), web_tree(), WEB_EPOCHS);
        events.push(AppUpdate::ResourceStatesNodeStart { atom: key("/a") });
        events.push(AppUpdate::ResourceStatesNodeStart { atom: key("/b") });
        events.extend(preview_ends(change_set.clone()));
        stream_of(events)
    }

    /// The first epoch of an apply of [`web_tree`], which writes `/a`.
    fn web_apply_begins() -> Vec<AppUpdate> {
        let mut events = run_begins(RunKind::Apply, web_selection(), web_tree(), WEB_EPOCHS);
        events.extend(probed("/a", Some(write_of("/a"))));
        events.extend([
            AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Change,
                operations: vec![command_op("write")],
            },
            AppUpdate::OperationApplyStart { index: (0, 0) },
            AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: None,
            },
        ]);
        events
    }

    /// What [`tui`] does with a run, with no terminal and no worker:
    /// `screen` is given the run's label and reads `lines` of its stream.
    fn read(screen: &mut Screen, label: &str, lines: &[String]) {
        screen.app.subcommand = label.to_owned();
        for line in lines {
            screen.app.read_line(line).expect("the line is folded");
        }
    }

    /// The run's stream ends, and its worker exits cleanly.
    fn worker_ends(screen: &mut Screen) {
        let app = &mut screen.app;
        app.end_stream().expect("the stream holds its final event");
        app.child_exited = true;
    }

    /// A key pressed on `screen`. Returns whether it leaves the screen.
    fn press(screen: &mut Screen, code: KeyCode) -> bool {
        screen.app.handle_event(key_event(code)).unwrap()
    }

    /// Whether `mode` is an apply held to the change set whose digest is
    /// `digest`, whose starter answers, and called what the screen showed
    /// it as.
    fn is_held_to(mode: &Mode, digest: &str) -> bool {
        let Mode::Apply {
            approval:
                Approval::ChangeSet {
                    change_set,
                    answers: true,
                    name,
                },
        } = mode
        else {
            return false;
        };
        change_set.digest() == digest && name == SHOWN_CHANGE_SET
    }

    /// `lusid apply` on a terminal runs a preview and shows it whole. A
    /// yes starts the apply, held to the change set the screen showed, and
    /// the screen then shows that apply's run.
    #[tokio::test]
    async fn apply_on_a_terminal_opens_on_the_preview_and_a_yes_starts_the_apply_of_the_change_set_it_showed()
     {
        let b = AtomAnswer::new(&atom_of("/b"), true, None);
        let change_set = web_change_set(Some(write_of("/a")), b);
        let digest = change_set.digest().to_string();
        let mut started = Vec::new();
        let mut screens = Vec::new();

        let run = async |mode: Mode, screen: &mut Screen| {
            if let Mode::Preview { .. } = mode {
                read(screen, "preview web", &web_preview(&change_set));
                // The ask waits for the worker's end, and a worker that
                // ended badly gets none.
                assert!(screen.app.asked().is_none(), "the worker still runs");
                worker_ends(screen);
                screen.app.child_failed = true;
                assert!(screen.app.asked().is_none(), "the worker failed");
                screen.app.child_failed = false;
                screens.push(draw_screen(&mut screen.app));
                assert!(press(screen, KeyCode::Char('y')), "a yes leaves the screen");
            } else {
                let mut events = web_apply_begins();
                events.extend(probed("/b", None));
                events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
                    had_changes: true,
                }));
                read(screen, "apply web", &stream_of(events));
                worker_ends(screen);
                screens.push(draw_screen(&mut screen.app));
            }
            started.push(mode);
            Ok(())
        };
        preview_then_apply(web_selection(), run)
            .await
            .expect("the apply succeeded");

        // The flow opens on the preview, of the selection it was given.
        let [preview, apply] = &started[..] else {
            panic!("a preview, then an apply: {started:?}");
        };
        assert!(
            matches!(preview, Mode::Preview { selection, answers: true } if *selection == web_selection()),
            "{preview:?}"
        );
        let shown = &screens[0];
        assert!(shown.contains("preview web"), "the label:\n{shown}");
        assert!(
            shown.contains("preview ended: 1 of 2 atom(s) would change"),
            "the header:\n{shown}"
        );
        assert!(shown.contains(&digest), "the digest:\n{shown}");
        assert!(
            row_of(shown, "FilePresent(/a)").contains("would change: added"),
            "the change:\n{shown}"
        );
        assert!(
            shown.contains("Apply this change set? · ↵/y apply  Esc abort"),
            "the ask:\n{shown}"
        );

        // The apply is held to the change set that screen showed.
        assert!(is_held_to(apply, &digest), "{apply:?}");

        // The screen then shows the apply's run, and asks nothing.
        let shown = &screens[1];
        assert!(shown.contains("apply web"), "the label:\n{shown}");
        assert!(shown.contains("complete"), "the header:\n{shown}");
        assert!(!shown.contains("preview"), "no preview:\n{shown}");
        assert!(!shown.contains("Apply this"), "no ask:\n{shown}");
    }

    /// `lusid apply` on a terminal with a selection holds its apply to the
    /// change set of the preview, which holds the selection. That apply
    /// says what it covers as any run of a part does, so its screen shows
    /// each atom the selection leaves out as left out, in the middle of
    /// the run and after its final event, as the preview's screen did.
    #[tokio::test]
    async fn an_apply_held_to_a_selection_s_change_set_shows_an_atom_it_leaves_out_as_left_out() {
        let change_set = beta_change_set();
        let digest = change_set.digest().to_string();
        let mut started = Vec::new();
        let mut screens = Vec::new();

        let run = async |mode: Mode, screen: &mut Screen| {
            if let Mode::Preview { .. } = mode {
                let mut events = preview_begins(beta(), parts_tree(), PARTS_EPOCHS);
                events.push(covers_beta());
                events.extend(probed("/a/1", None));
                events.extend(probed("/b/1", Some(write_of("/b/1"))));
                events.extend(preview_ends(change_set.clone()));
                read(screen, "preview web", &stream_of(events));
                worker_ends(screen);
                screens.push(("the preview", draw_screen(&mut screen.app)));
                assert!(press(screen, KeyCode::Char('y')), "a yes leaves the screen");
            } else {
                let lines = beta_apply();
                let (so_far, rest) = lines.split_at(lines.len() - 2);
                read(screen, "apply web", so_far);
                screens.push(("the apply, in the middle", draw_screen(&mut screen.app)));
                read(screen, "apply web", rest);
                worker_ends(screen);
                screens.push(("the apply, ended", draw_screen(&mut screen.app)));
            }
            started.push(mode);
            Ok(())
        };
        preview_then_apply(beta(), run)
            .await
            .expect("the apply succeeded");

        let [_, apply] = &started[..] else {
            panic!("a preview, then an apply: {started:?}");
        };
        assert!(is_held_to(apply, &digest), "{apply:?}");
        assert_eq!(screens.len(), 3);
        for (said, screen) in &screens {
            assert_shows_what_beta_leaves_out(screen, said);
        }
        let (_, ended) = &screens[2];
        assert!(ended.contains("complete"), "the header:\n{ended}");
    }

    /// A no starts no apply, and neither does leaving the screen with no
    /// answer: at the ask, or before the preview has ended. `lusid` then
    /// exits as it does for an apply that was aborted.
    #[tokio::test]
    async fn a_no_to_the_preview_starts_no_apply_and_neither_does_leaving_its_screen() {
        let b = AtomAnswer::new(&atom_of("/b"), true, None);
        let change_set = web_change_set(Some(write_of("/a")), b);
        // The key that leaves, and whether the preview has ended by then.
        let cases = [
            (KeyCode::Esc, true),
            (KeyCode::Char('q'), true),
            (KeyCode::Char('q'), false),
        ];
        for (key, ended) in cases {
            let case = format!("{key:?}, the preview ended: {ended}");
            let mut started = Vec::new();

            let run = async |mode: Mode, screen: &mut Screen| {
                if let Mode::Preview { .. } = mode {
                    let lines = web_preview(&change_set);
                    if ended {
                        read(screen, "preview web", &lines);
                        worker_ends(screen);
                        assert!(screen.app.asked().is_some(), "{case}: the ask is up");
                    } else {
                        read(screen, "preview web", &lines[..lines.len() - 2]);
                        assert!(screen.app.asked().is_none(), "{case}: no ask yet");
                    }
                    assert!(press(screen, key), "{case}: the key leaves the screen");
                }
                started.push(mode);
                Ok(())
            };
            let refused = preview_then_apply(web_selection(), run)
                .await
                .expect_err("no apply");

            assert!(
                matches!(refused, AppError::NotApproved),
                "{case}: {refused}"
            );
            assert_eq!(refused.exit_code(), 130, "{case}");
            assert!(
                matches!(&started[..], [Mode::Preview { .. }]),
                "{case}: {started:?}"
            );
        }
    }

    /// A preview that finds nothing to change says so. It asks nothing, a
    /// yes pressed there answers nothing, and no apply is started.
    #[tokio::test]
    async fn a_preview_with_nothing_to_change_asks_nothing_and_starts_no_apply() {
        let b = AtomAnswer::new(&atom_of("/b"), false, None);
        let change_set = web_change_set(None, b);
        let mut started = Vec::new();
        let mut screens = Vec::new();

        let run = async |mode: Mode, screen: &mut Screen| {
            if let Mode::Preview { .. } = mode {
                read(screen, "preview web", &web_preview(&change_set));
                worker_ends(screen);
                screens.push(draw_screen(&mut screen.app));
                assert!(!press(screen, KeyCode::Char('y')), "a yes answers nothing");
                assert!(press(screen, KeyCode::Char('q')));
            }
            started.push(mode);
            Ok(())
        };
        preview_then_apply(web_selection(), run)
            .await
            .expect("nothing to apply is no failure");

        assert!(
            matches!(&started[..], [Mode::Preview { .. }]),
            "{started:?}"
        );
        let shown = &screens[0];
        assert!(
            shown.contains("preview ended: 0 of 2 atom(s) would change"),
            "the header:\n{shown}"
        );
        assert!(shown.contains("Nothing to apply"), "the footer:\n{shown}");
        assert!(!shown.contains("Apply this"), "no ask:\n{shown}");
    }

    /// A preview that finds no atom to change and a handler the apply
    /// before left owed has something to do: its screen shows the handler
    /// as owed, with the run that left it, and asks. A yes starts the
    /// apply, held to that change set, which fires the handler.
    #[tokio::test]
    async fn a_preview_with_no_change_and_an_owed_handler_asks_and_a_yes_starts_the_apply() {
        let left_by: RunName = "20261206-023643-123-apply".parse().expect("a run's name");
        let tree = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![item_branch(
                "web",
                vec![command_op("reload")],
                vec![resource_leaf("/a"), resource_leaf("/b")],
            )],
        };
        let answers = vec![
            AtomAnswer::new(&atom_of("/a"), false, None),
            AtomAnswer::new(&atom_of("/b"), false, None),
        ];
        let owed = FiredHandler {
            item: "web".parse().expect("a path"),
            atoms: vec![key("/a"), key("/b")],
            operations: vec![command_op("reload")],
            left_offline: vec![],
            owed: Some(left_by.clone()),
        };
        let change_set = ChangeSet::of_selection(web_selection(), answers, vec![owed]);
        let digest = change_set.digest().to_string();
        let mut started = Vec::new();
        let mut screens = Vec::new();

        let run = async |mode: Mode, screen: &mut Screen| {
            if let Mode::Preview { .. } = mode {
                let mut events = preview_begins(web_selection(), tree.clone(), WEB_EPOCHS);
                events.extend(probed("/a", None));
                events.extend(probed("/b", None));
                events.extend(preview_ends(change_set.clone()));
                read(screen, "preview web", &stream_of(events));
                worker_ends(screen);
                screens.push(draw_screen(&mut screen.app));
                // The item's row, below the root's.
                assert!(!press(screen, KeyCode::Char('j')), "j moves down");
                screens.push(draw_screen(&mut screen.app));
                assert!(press(screen, KeyCode::Char('y')), "a yes leaves the screen");
            } else {
                let mut events =
                    run_begins(RunKind::Apply, web_selection(), tree.clone(), WEB_EPOCHS);
                events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
                    had_changes: true,
                }));
                read(screen, "apply web", &stream_of(events));
                worker_ends(screen);
            }
            started.push(mode);
            Ok(())
        };
        preview_then_apply(web_selection(), run)
            .await
            .expect("the apply succeeded");

        let [_, apply] = &started[..] else {
            panic!("a preview, then an apply: {started:?}");
        };
        assert!(is_held_to(apply, &digest), "{apply:?}");
        let shown = &screens[0];
        assert!(
            shown.contains("preview ended: 0 of 2 atom(s) would change, 1 handler(s) owed"),
            "the header:\n{shown}"
        );
        assert!(
            row_of(shown, "▼ web").contains(&format!(
                "would fire: Command(reload), left owed by the run {left_by}"
            )),
            "the item's row:\n{shown}"
        );
        assert!(
            shown.contains("Apply this change set? · ↵/y apply  Esc abort"),
            "the ask:\n{shown}"
        );
        assert!(!shown.contains("Nothing to apply"), "the footer:\n{shown}");
        let detail = &screens[1];
        assert!(
            detail.contains(&format!(
                "Would fire, left owed by the run {left_by}, for file:/a, file:/b"
            )),
            "the item's detail:\n{detail}"
        );
        assert!(!detail.contains("on a change of"), "no change:\n{detail}");
    }

    /// The preview cannot probe `/b` until `/a` is written, so it answers
    /// unknown for it. The apply finds that `/b` would change, which
    /// nothing approved, and asks. The ask is shown on the screen of the
    /// apply's run, and a yes there is the answer its worker reads.
    #[tokio::test]
    async fn an_ask_in_the_apply_for_an_unknown_that_changes_is_shown_and_answered_on_its_screen() {
        let b = AtomAnswer::unknown(&atom_of("/b"), true, Vec::new());
        let change_set = web_change_set(Some(write_of("/a")), b);
        let digest = change_set.digest().to_string();
        let mut started = Vec::new();
        let mut asked = None;

        let run = async |mode: Mode, screen: &mut Screen| {
            if let Mode::Preview { .. } = mode {
                read(screen, "preview web", &web_preview(&change_set));
                worker_ends(screen);
                assert!(press(screen, KeyCode::Enter), "a yes leaves the screen");
            } else {
                let mut events = web_apply_begins();
                events.extend(probed("/b", Some(write_of("/b"))));
                events.push(AppUpdate::EpochReady {
                    resource_epoch: 1,
                    token: token_of(1),
                    summary: summary_of(1),
                });
                let asks = events.len() + 1;
                events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
                    had_changes: true,
                }));
                let lines = stream_of(events);

                read(screen, "apply web", &lines[..asks]);
                asked = Some(draw_screen(&mut screen.app));
                assert!(!press(screen, KeyCode::Char('y')), "the run goes on");
                assert_eq!(
                    screen
                        .app
                        .pending_answer
                        .as_ref()
                        .map(|answer| answer.action),
                    Some(AckAction::Apply)
                );
                read(screen, "apply web", &lines[asks..]);
                worker_ends(screen);
            }
            started.push(mode);
            Ok(())
        };
        preview_then_apply(web_selection(), run)
            .await
            .expect("the apply succeeded");

        // The screen answers the apply's ask about a change the preview
        // could not know.
        assert!(is_held_to(&started[1], &digest), "{started:?}");
        let shown = asked.expect("the apply was started");
        assert!(shown.contains("apply web"), "the label:\n{shown}");
        assert!(shown.contains("awaiting confirm"), "the header:\n{shown}");
        assert!(
            shown.contains("Epoch 2/2 · 1 atoms, 0 handlers · ↵/y apply  Esc abort"),
            "the ask:\n{shown}"
        );
    }

    /// Only the preview that `lusid apply` shows first asks to apply its
    /// change set, and only once that preview succeeded. The screen of
    /// `lusid preview` asks nothing, and neither does the screen of a
    /// preview whose stream ended with no final event after its change
    /// set.
    #[test]
    fn only_the_preview_of_lusid_apply_that_succeeded_asks_to_apply_its_change_set() {
        const ASK: &str = "Apply this change set?";
        let b = AtomAnswer::new(&atom_of("/b"), true, None);
        let change_set = web_change_set(Some(write_of("/a")), b);
        let lines = web_preview(&change_set);

        let mut asks = Screen::new();
        asks.app.asks_to_apply = true;
        read(&mut asks, "preview web", &lines);
        worker_ends(&mut asks);
        assert!(asks.app.asked().is_some());
        let shown = draw_screen(&mut asks.app);
        assert!(shown.contains(ASK), "lusid apply:\n{shown}");

        let mut preview = Screen::new();
        read(&mut preview, "preview web", &lines);
        worker_ends(&mut preview);
        assert!(preview.app.asked().is_none());
        let shown = draw_screen(&mut preview.app);
        assert!(shown.contains("preview ended"), "lusid preview:\n{shown}");
        assert!(!shown.contains(ASK), "lusid preview:\n{shown}");

        let mut cut = Screen::new();
        cut.app.asks_to_apply = true;
        let (change_set_line, ended) = (&lines[lines.len() - 2], &lines[lines.len() - 1]);
        assert!(change_set_line.contains("ChangeSet"), "{change_set_line}");
        assert!(ended.contains("RunEnded"), "{ended}");
        read(&mut cut, "preview web", &lines[..lines.len() - 1]);
        let _ = cut.app.end_stream();
        cut.app.child_exited = true;
        assert!(cut.app.asked().is_none());
        let shown = draw_screen(&mut cut.app);
        assert!(shown.contains("failed: "), "no final event:\n{shown}");
        assert!(!shown.contains(ASK), "no final event:\n{shown}");
    }

    /// A key typed into the filter's prompt is the filter's: it answers
    /// neither the ask of an apply's preview nor an epoch's.
    #[test]
    fn a_key_typed_into_the_filter_answers_no_ask() {
        let b = AtomAnswer::new(&atom_of("/b"), true, None);
        let change_set = web_change_set(Some(write_of("/a")), b);
        let mut preview = Screen::new();
        preview.app.asks_to_apply = true;
        read(&mut preview, "preview web", &web_preview(&change_set));
        worker_ends(&mut preview);
        let mut epoch = Screen::new();
        epoch.app.pending_epoch = Some((0, token_of(0), summary_of(1)));

        for screen in [&mut preview, &mut epoch] {
            for code in [KeyCode::Char('/'), KeyCode::Char('y'), KeyCode::Enter] {
                assert!(!press(screen, code), "{code:?} leaves no screen");
            }
            assert_eq!(screen.app.tree.filter, "y");
            for code in [KeyCode::Char('/'), KeyCode::Esc] {
                assert!(!press(screen, code), "{code:?} leaves no screen");
            }
        }
        assert_eq!(preview.app.answer, None);
        assert!(preview.app.asked().is_some(), "the ask is still up");
        assert_eq!(epoch.app.pending_answer, None);
        assert!(epoch.app.pending_epoch.is_some(), "the ask is still up");

        // With the prompt closed, the same keys answer.
        assert!(press(&mut preview, KeyCode::Esc));
        assert_eq!(preview.app.answer, Some(false));
        assert!(!press(&mut epoch, KeyCode::Char('y')));
        assert_eq!(
            epoch
                .app
                .pending_answer
                .as_ref()
                .map(|answer| answer.action),
            Some(AckAction::Apply)
        );
    }

    // ------------------------------------------------------------------
    // After a stop: why, a fresh preview, and what differs
    // ------------------------------------------------------------------

    /// `screen` as one line of words, with the panes' borders gone, so
    /// that a sentence a pane wrapped reads whole.
    fn flat(screen: &str) -> String {
        let words: Vec<&str> = screen.split(['│', ' ', '\n']).collect();
        let words: Vec<&str> = words.into_iter().filter(|word| !word.is_empty()).collect();
        words.join(" ")
    }

    fn unapproved(path: &str, difference: Difference) -> Unapproved {
        Unapproved {
            atom: key(path),
            difference,
        }
    }

    /// The final event of an apply held to a change set that failed with
    /// `kind`. The message is the test's own, and not the worker's.
    fn stopped_as(kind: RunErrorKind, message: &str) -> AppUpdate {
        AppUpdate::RunEnded(RunEnding::Failed {
            error: RunError {
                kind,
                message: message.to_owned(),
            },
        })
    }

    /// The final event of an apply that found its second epoch not as
    /// approved, in `differences`.
    fn not_as_approved(differences: Vec<Unapproved>) -> AppUpdate {
        let kind = RunErrorKind::NotAsApproved {
            resource_epoch: 1,
            differences,
        };
        stopped_as(kind, "the second epoch is not as approved")
    }

    /// The run's stream ends, and its worker exits with a failure.
    fn worker_fails(screen: &mut Screen) {
        worker_ends(screen);
        screen.app.child_failed = true;
    }

    /// What a run returns whose worker exited 3, as it does over a change
    /// set it refused and over a run that is not as approved.
    fn exited_3() -> Result<(), AppError> {
        let failure = WorkerFailure::Exited { code: 3 };
        Err(AppError::Tui(TuiError::Worker(failure)))
    }

    const ASKS_TO_APPLY: &str = "Apply this change set? · ↵/y apply  Esc abort";
    const OFFERS_A_PREVIEW: &str = "Preview again? · ↵/y preview  Esc leave";

    /// The apply finds that `/b` would change, where the preview predicted
    /// that it would not, and stops. Its screen then says which epoch is
    /// not as approved, and each difference with its mark, and offers a
    /// fresh preview. A no to the offer ends the command as the run ended.
    #[tokio::test]
    async fn after_a_run_that_ended_as_not_as_approved_the_screen_shows_each_difference_with_its_mark_and_offers_a_preview()
     {
        let b = AtomAnswer::new(&atom_of("/b"), true, None);
        let change_set = web_change_set(Some(write_of("/a")), b);
        let mut started = Vec::new();
        let mut stopped = None;

        let run = async |mode: Mode, screen: &mut Screen| {
            let applies = matches!(mode, Mode::Apply { .. });
            started.push(mode);
            if !applies {
                read(screen, "preview web", &web_preview(&change_set));
                worker_ends(screen);
                assert!(press(screen, KeyCode::Char('y')), "a yes leaves the screen");
                return Ok(());
            }
            let mut events = web_apply_begins();
            events.extend(probed("/b", Some(write_of("/b"))));
            events.push(not_as_approved(vec![
                unapproved("/b", Difference::Change { predicted: true }),
                unapproved(
                    "/b",
                    Difference::Handlers {
                        item: "web".parse().expect("a path"),
                    },
                ),
            ]));
            read(screen, "apply web", &stream_of(events));
            // The offer waits for the worker's end.
            assert!(!screen.app.offered(), "the worker still runs");
            worker_fails(screen);
            stopped = Some(draw_screen(&mut screen.app));
            assert!(press(screen, KeyCode::Esc), "a no leaves the screen");
            exited_3()
        };
        let ended = preview_then_apply(web_selection(), run)
            .await
            .expect_err("the run stopped");

        assert_eq!(ended.exit_code(), 3, "{ended}");
        assert!(
            matches!(&started[..], [Mode::Preview { .. }, Mode::Apply { .. }]),
            "no preview follows a no: {started:?}"
        );
        let stopped = stopped.expect("the apply was started");
        assert!(stopped.contains("not as approved"), "the pane:\n{stopped}");
        assert!(stopped.contains(OFFERS_A_PREVIEW), "the offer:\n{stopped}");
        let said = flat(&stopped);
        for line in [
            "epoch 2 of 2 is not as approved, and no operation of it was run:",
            "file:/b would change, where no change was approved \
             (a prediction, made ahead of an earlier change)",
            "file:/b would fire the `on_change` of web, which was not approved as it would fire",
        ] {
            assert!(said.contains(line), "{line}:\n{stopped}");
        }
    }

    /// The plan was edited after the preview, so the worker refuses the
    /// change set before any probe. The screen then holds the worker's
    /// reason, whole, and offers a fresh preview. A yes to the offer
    /// starts one, of the same selection.
    #[tokio::test]
    async fn after_a_change_set_that_was_refused_the_screen_shows_the_worker_s_reason_and_offers_a_preview()
     {
        const REASON: &str = "the change set at the preview shown before this apply cannot be \
                              applied: it is of another plan: the plan holds the atom \
                              file:/srv/www/sites/example.org/htdocs/static/assets/vendor/fonts/a-long-name.woff2, \
                              and the change set has no answer for it. Preview again, and apply \
                              that change set.";
        let b = AtomAnswer::new(&atom_of("/b"), true, None);
        let change_set = web_change_set(Some(write_of("/a")), b);
        let mut started = Vec::new();
        let mut stopped = None;

        let run = async |mode: Mode, screen: &mut Screen| {
            let applies = matches!(mode, Mode::Apply { .. });
            started.push(mode);
            if applies {
                let mut events =
                    run_begins(RunKind::Apply, web_selection(), web_tree(), WEB_EPOCHS);
                events.push(stopped_as(RunErrorKind::ChangeSet, REASON));
                read(screen, "apply web", &stream_of(events));
                worker_fails(screen);
                stopped = Some(draw_screen(&mut screen.app));
                assert!(press(screen, KeyCode::Enter), "a yes leaves the screen");
                return exited_3();
            }
            read(screen, "preview web", &web_preview(&change_set));
            worker_ends(screen);
            // The first preview gets a yes, and the one after the stop is
            // left with none.
            let key = match started.len() {
                1 => KeyCode::Char('y'),
                _ => KeyCode::Char('q'),
            };
            assert!(press(screen, key), "{key:?} leaves the screen");
            Ok(())
        };
        let ended = preview_then_apply(web_selection(), run)
            .await
            .expect_err("the second preview got no yes");

        assert!(matches!(ended, AppError::NotApproved), "{ended}");
        let [first, _, again] = &started[..] else {
            panic!("a preview, an apply, then a preview: {started:?}");
        };
        for preview in [first, again] {
            assert!(
                matches!(preview, Mode::Preview { selection, answers: true } if *selection == web_selection()),
                "{preview:?}"
            );
        }
        let stopped = stopped.expect("the apply was started");
        assert!(
            stopped.contains("change set refused"),
            "the pane:\n{stopped}"
        );
        assert!(flat(&stopped).contains(REASON), "the reason:\n{stopped}");
        assert!(stopped.contains(OFFERS_A_PREVIEW), "the offer:\n{stopped}");
    }

    /// A difference of no prediction is said to mean that the machine or
    /// the plan has changed since the preview: nothing the run did before
    /// it probed that atom can have caused it. A difference on a
    /// prediction is marked as one, and nothing is said of its cause, nor
    /// of a difference that has no mark.
    ///
    /// An apply that was handed its change set as a file stops the same
    /// way, and its screen offers nothing: it has no preview to make.
    #[test]
    fn a_difference_on_an_answer_that_was_no_prediction_is_said_to_mean_the_machine_or_the_plan_has_changed()
     {
        let mut events = web_apply_begins();
        events.push(not_as_approved(vec![
            unapproved("/a", Difference::NoChange {}),
            unapproved("/b", Difference::OtherChange { predicted: true }),
            unapproved("/b", Difference::WasUnknown {}),
        ]));
        let mut app = app_after_run("apply web --change-set preview.jsonl", events);
        app.child_failed = true;

        let screen = draw_screen(&mut app);
        let said = flat(&screen);

        const CHANGED: &str = "the machine or the plan has changed since the preview";
        let no_prediction = format!(
            "file:/a would not change, where a change was approved no prediction: {CHANGED}"
        );
        assert!(said.contains(&no_prediction), "{screen}");
        // The next difference follows the prediction's own mark.
        let prediction = "file:/b would change another way than was approved \
                          (a prediction, made ahead of an earlier change) • file:/b would change, \
                          which the preview could not know";
        assert!(said.contains(prediction), "{screen}");
        assert_eq!(said.matches(CHANGED).count(), 1, "said of one:\n{screen}");
        assert_eq!(said.matches("no prediction").count(), 1, "{screen}");

        assert!(!app.offered(), "no preview to offer");
        assert!(!screen.contains("Preview again?"), "{screen}");
        let yes = app.handle_event(key_event(KeyCode::Char('y')));
        assert!(!yes.unwrap(), "a yes answers nothing");
        assert!(!app.previews_again());
    }

    /// A run that needs approval, where nobody could be asked, is a stop
    /// too: the screen says what needs it, and offers a fresh preview.
    /// A run that failed any other way, or that was aborted, offers none.
    #[test]
    fn a_run_that_needs_approval_offers_a_preview_and_a_run_that_failed_another_way_does_not() {
        let after = |ending: RunEnding| {
            let mut events = web_apply_begins();
            events.push(AppUpdate::RunEnded(ending));
            let mut app = app_after_run("apply web", events);
            app.offers_preview = true;
            app.child_failed = true;
            app
        };

        let mut needs = after(RunEnding::NeedsApproval {
            resource_epoch: 1,
            ask: EpochAsk::Unknown,
            differences: vec![unapproved("/b", Difference::WasUnknown {})],
        });
        assert!(needs.offered());
        let screen = draw_screen(&mut needs);
        assert!(screen.contains(OFFERS_A_PREVIEW), "the offer:\n{screen}");
        let said = flat(&screen);
        for line in [
            "epoch 2 of 2 needs approval, and no operation of it was run:",
            "file:/b would change, which the preview could not know",
        ] {
            assert!(said.contains(line), "{line}:\n{screen}");
        }

        let failed = RunEnding::Failed {
            error: RunError {
                kind: RunErrorKind::Operation {
                    atoms: vec![key("/a")],
                },
                message: "the write failed".into(),
            },
        };
        for ending in [
            failed,
            RunEnding::Aborted {
                resource_epoch: 1,
                at: AbortedAt::Ask,
                by: AbortedBy::No,
            },
        ] {
            let mut other = after(ending.clone());
            assert!(!other.offered(), "{ending:?}");
            let screen = draw_screen(&mut other);
            assert!(!screen.contains("Preview again?"), "{ending:?}:\n{screen}");
        }
    }

    /// The plan of the tests of a preview made after a stop: the item
    /// `web`, with a handler, and its three files, `/a` in the first epoch
    /// and `/b` and `/c` in the second.
    fn stopped_tree() -> PlanTree<Atom> {
        PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![item_branch(
                "web",
                vec![command_op("reload")],
                vec![
                    resource_leaf("/a"),
                    resource_leaf("/b"),
                    resource_leaf("/c"),
                ],
            )],
        }
    }

    const STOPPED_EPOCHS: [(&str, usize); 3] = [("/a", 0), ("/b", 1), ("/c", 1)];

    /// A change set of [`stopped_tree`] under [`web_selection`]: `/c`
    /// stands, `a` and `b` are what was found for `/a` and `/b`, and the
    /// handlers of `web` fire for `fires`.
    fn stopped_change_set(a: AtomAnswer, b: AtomAnswer, fires: &str) -> ChangeSet {
        let c = AtomAnswer::new(&atom_of("/c"), true, None);
        let handler = FiredHandler {
            item: "web".parse().expect("a path"),
            atoms: vec![key(fires)],
            operations: vec![command_op("reload")],
            left_offline: vec![],
            owed: None,
        };
        ChangeSet::of_selection(web_selection(), vec![a, b, c], vec![handler])
    }

    /// The lines of the stream of a preview of [`stopped_tree`] that ends
    /// with `change_set`.
    fn stopped_preview(change_set: &ChangeSet) -> Vec<String> {
        let mut events = preview_begins(web_selection(), stopped_tree(), STOPPED_EPOCHS);
        events.extend(preview_ends(change_set.clone()));
        stream_of(events)
    }

    /// The first preview predicts that `/a` would be written and that `/b`
    /// would not change. The apply writes `/a`, finds that `/b` would
    /// change, and stops. On a yes to its offer the flow previews again,
    /// and that preview's screen shows what differs from the change set
    /// that was approved: `/a` and `/b`, each with what was approved for
    /// it, and the handlers of `web`, which fire for another atom. `/c`,
    /// which stands in both, is one key away. A yes there starts an apply
    /// held to the new change set.
    #[tokio::test]
    async fn the_fresh_preview_is_shown_as_what_differs_from_the_approved_change_set_and_a_yes_applies_the_new_one()
     {
        let approved = stopped_change_set(
            AtomAnswer::new(&atom_of("/a"), false, Some(write_of("/a"))),
            AtomAnswer::new(&atom_of("/b"), true, None),
            "/a",
        );
        let fresh = stopped_change_set(
            AtomAnswer::new(&atom_of("/a"), false, None),
            AtomAnswer::new(&atom_of("/b"), false, Some(write_of("/b"))),
            "/b",
        );
        let digests = [approved.digest().to_string(), fresh.digest().to_string()];
        assert_ne!(digests[0], digests[1]);
        let mut started = Vec::new();
        let mut screens = Vec::new();

        let run = async |mode: Mode, screen: &mut Screen| {
            started.push(mode);
            match started.len() {
                1 => {
                    read(screen, "preview web", &stopped_preview(&approved));
                    worker_ends(screen);
                    screens.push(draw_screen(&mut screen.app));
                    assert!(press(screen, KeyCode::Char('y')));
                    Ok(())
                }
                2 => {
                    let begins = run_begins(
                        RunKind::Apply,
                        web_selection(),
                        stopped_tree(),
                        STOPPED_EPOCHS,
                    );
                    let mut events = begins;
                    events.push(not_as_approved(vec![unapproved(
                        "/b",
                        Difference::Change { predicted: true },
                    )]));
                    read(screen, "apply web", &stream_of(events));
                    worker_fails(screen);
                    assert!(press(screen, KeyCode::Char('y')), "a yes to the offer");
                    exited_3()
                }
                3 => {
                    read(screen, "preview web", &stopped_preview(&fresh));
                    worker_ends(screen);
                    screens.push(draw_screen(&mut screen.app));
                    // The whole preview is one key away, and so is what
                    // differs again.
                    assert!(!press(screen, KeyCode::Char('d')));
                    screens.push(draw_screen(&mut screen.app));
                    assert!(!press(screen, KeyCode::Char('d')));
                    screens.push(draw_screen(&mut screen.app));
                    assert!(press(screen, KeyCode::Enter), "a yes to the new one");
                    Ok(())
                }
                _ => {
                    let mut events = run_begins(
                        RunKind::Apply,
                        web_selection(),
                        stopped_tree(),
                        STOPPED_EPOCHS,
                    );
                    events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
                        had_changes: true,
                    }));
                    read(screen, "apply web", &stream_of(events));
                    worker_ends(screen);
                    assert!(!screen.app.offered(), "a run that succeeded offers nothing");
                    Ok(())
                }
            }
        };
        preview_then_apply(web_selection(), run)
            .await
            .expect("the second apply succeeded");

        // Each apply is held to the change set of the preview before it.
        let [_, first, again, second] = &started[..] else {
            panic!("a preview and an apply, twice: {started:?}");
        };
        assert!(is_held_to(first, &digests[0]), "{first:?}");
        assert!(matches!(again, Mode::Preview { .. }), "{again:?}");
        assert!(is_held_to(second, &digests[1]), "{second:?}");

        // The first preview is read against nothing.
        let [first, differs, whole, differs_again] = &screens[..] else {
            panic!("four screens: {}", screens.len());
        };
        assert!(first.contains(&digests[0]), "the digest:\n{first}");
        assert!(
            !first.contains("approved"),
            "nothing was approved:\n{first}"
        );
        assert!(row_of(first, "FilePresent(/c)").contains("would not change"));

        // The fresh one opens on what differs from the approved one.
        assert!(differs.contains(&digests[1]), "the digest:\n{differs}");
        assert!(
            flat(differs).contains(
                "since the approved one: 2 atom(s) and the handlers of 1 item(s) differ · \
                 d shows the whole preview"
            ),
            "what differs:\n{differs}"
        );
        assert!(
            row_of(differs, "FilePresent(/a)")
                .contains("would not change (approved: would change: added)"),
            "{differs}"
        );
        assert!(
            row_of(differs, "FilePresent(/b)")
                .contains("would change: added (approved: would not change)"),
            "{differs}"
        );
        assert!(
            row_of(differs, "▼ web").contains("would fire: Command(reload) (other than approved)"),
            "{differs}"
        );
        // `/c` stands in both, so the tree has no row for it. The detail
        // of the plan still lists it.
        assert!(
            !differs.contains("would not change  FilePresent(/c)"),
            "{differs}"
        );
        assert!(differs.contains(ASKS_TO_APPLY), "the ask:\n{differs}");

        // `d` shows the whole preview, with the same marks.
        assert!(
            flat(whole).contains("d shows what differs alone"),
            "the key:\n{whole}"
        );
        let stands = row_of(whole, "FilePresent(/c)");
        assert!(
            stands.contains("would not change  FilePresent(/c)"),
            "{stands}"
        );
        assert!(!stands.contains("approved"), "{stands}");
        assert!(
            row_of(whole, "FilePresent(/b)").contains("(approved: would not change)"),
            "{whole}"
        );
        assert_eq!(differs_again, differs, "`d` again shows what differs");
    }

    /// Where the differences do not all fit the pane, it names as many as
    /// fit and counts the rest. The screen is 70 rows, so the pane may
    /// take 35: its two borders, the line that names the epoch, 31
    /// differences of one row each, and the count.
    #[test]
    fn a_stop_s_pane_names_as_many_differences_as_fit_and_counts_the_rest() {
        let differences = (0..40).map(|n| unapproved(&format!("/f{n}"), Difference::WasUnknown {}));
        let mut events = web_apply_begins();
        events.push(not_as_approved(differences.collect()));
        let mut app = app_after_run("apply web", events);

        let screen = draw_screen(&mut app);

        let named = screen.matches("which the preview could not know").count();
        assert_eq!(named, 31, "{screen}");
        assert!(screen.contains("file:/f30 would change"), "{screen}");
        assert!(!screen.contains("file:/f31 would change"), "{screen}");
        assert!(screen.contains("and 9 more"), "the rest:\n{screen}");

        // All of a few fit, and nothing is counted.
        let mut events = web_apply_begins();
        events.push(not_as_approved(vec![
            unapproved("/a", Difference::WasUnknown {}),
            unapproved("/b", Difference::WasUnknown {}),
        ]));
        let screen = draw_screen(&mut app_after_run("apply web", events));
        assert_eq!(screen.matches("could not know").count(), 2, "{screen}");
        assert!(!screen.contains(" more"), "{screen}");
    }

    /// What only the approved change set holds may not be in the fresh
    /// preview's tree, so the pane above the pages names it: an atom it
    /// no longer covers, and an item whose handlers would no longer fire.
    /// Two change sets that say the same differ in nothing, and the pane
    /// says so.
    #[test]
    fn the_pane_names_what_only_the_approved_change_set_holds() {
        let a = || AtomAnswer::new(&atom_of("/a"), false, Some(write_of("/a")));
        let b = || AtomAnswer::new(&atom_of("/b"), true, None);
        let approved = stopped_change_set(a(), b(), "/a");
        let fresh = ChangeSet::of_selection(web_selection(), vec![a()], Vec::new());

        let differs = ChangeSetDiff::between(&approved, &fresh);
        assert_eq!(
            since_approved(&differs, false),
            vec![
                (
                    "since the approved one",
                    "2 atom(s) and the handlers of 1 item(s) differ · d shows the whole preview"
                        .to_string()
                ),
                (
                    "approved, and not covered now",
                    "file:/b, file:/c".to_string()
                ),
                ("approved to fire, and would not now", "web".to_string()),
            ]
        );

        let same = ChangeSetDiff::between(&approved, &approved);
        assert_eq!(
            since_approved(&same, true),
            vec![(
                "since the approved one",
                "no answer, no handler and no removal differs · d shows what differs alone"
                    .to_string()
            )]
        );

        // A removed thing is in no tree, so the pane names each that
        // differs: what was approved and would not be removed now, and
        // what would be removed and was not approved so.
        let other_way = RemovedChange {
            key: "file:/etc/other".parse().expect("a key"),
            ..removed_old()
        };
        let newly = RemovedChange {
            key: "file:/etc/new".parse().expect("a key"),
            ..removed_old()
        };
        let under_sudo =
            lusid_resource::ResourceChange::File(lusid_resource::file::FileChange::Remove {
                path: FilePath::new("/etc/old"),
                sudo: true,
            });
        let another_way = RemovedChange {
            change: under_sudo,
            ..other_way.clone()
        };
        let approved = approved.with_removals(vec![removed_old(), other_way]);
        let fresh = approved.clone().with_removals(vec![newly, another_way]);
        let differs = ChangeSetDiff::between(&approved, &fresh);
        assert_eq!(
            since_approved(&differs, false),
            vec![
                (
                    "since the approved one",
                    "0 atom(s) and the handlers of 0 item(s) differ, and so do 3 removal(s) · d shows \
                     the whole preview"
                        .to_string()
                ),
                (
                    "approved to be removed, and would not be now",
                    "file:/etc/old".to_string()
                ),
                (
                    "would be removed, and not approved so",
                    "file:/etc/new, file:/etc/other".to_string()
                ),
            ]
        );

        let many = (0..11).map(|n| n.to_string());
        assert_eq!(
            named(many).as_deref(),
            Some("0, 1, 2, 3, 4, 5, 6, 7, and 3 more")
        );
        assert_eq!(named(std::iter::empty()), None);
    }

    // ------------------------------------------------------------------
    // A run `lusid` comes back to
    // ------------------------------------------------------------------

    /// The screen of a run `lusid` came back to, with a cancel that is
    /// written.
    fn came_back() -> Screen {
        Screen::of_a_record(Box::new(|| Box::pin(async { Ok(()) })))
    }

    /// The record of an apply of [`web_tree`] that wrote `/a`, found `/b`
    /// as it should be and succeeded.
    fn web_record() -> Vec<String> {
        let mut events = web_apply_begins();
        events.extend(probed("/b", None));
        events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        stream_of(events)
    }

    /// The screen of [`came_back`], which has read the record of
    /// [`web_record`] but for its last `short` lines: a run in flight,
    /// where it is short of the final event.
    fn came_back_short_by(short: usize) -> Screen {
        let lines = web_record();
        let mut screen = came_back();
        read(&mut screen, "runs web", &lines[..lines.len() - short]);
        screen
    }

    #[test]
    fn the_terminal_ui_renders_a_past_run_from_its_record_as_the_screen_its_live_run_ended_on() {
        let lines = web_record();
        let mut live = Screen::new();
        read(&mut live, "apply web", &lines);
        worker_ends(&mut live);

        let mut back = came_back();
        read(&mut back, "apply web", &lines);
        worker_ends(&mut back);

        let shown = draw_screen(&mut back.app);
        assert_eq!(shown, draw_screen(&mut live.app));
        // How the run ended, and when: the time of its final event.
        assert!(
            shown.contains("complete · ended 2026-12-06T02:36:43Z"),
            "the header:\n{shown}"
        );
        assert!(shown.contains("~ FilePresent(/a)"), "the change:\n{shown}");
        let succeeded = RunEnding::Succeeded { had_changes: true };
        assert_eq!(back.ending(), Some(&succeeded));
    }

    /// The events of an apply of [`web_tree`] that owes the handlers of
    /// `web` once its change of `/a` begins, and that stops, as `ending`
    /// says, before those handlers run: canceled, say, before its second
    /// epoch's probes.
    fn web_stopped_before_its_handler(ending: Option<RunEnding>) -> Vec<AppUpdate> {
        let mut events = web_apply_begins();
        let change = events
            .iter()
            .position(|event| matches!(event, AppUpdate::OperationsApplyEpochAdded { .. }))
            .expect("the change's phase");
        let owed = AppUpdate::HandlersOwed {
            items: vec!["web".parse().expect("a path")],
        };
        events.insert(change, owed);
        events.extend(ending.map(AppUpdate::RunEnded));
        events
    }

    /// The ending of a run canceled before its second epoch's probes.
    fn canceled_before_the_second_epoch() -> RunEnding {
        RunEnding::Aborted {
            resource_epoch: 1,
            at: AbortedAt::Probes,
            by: AbortedBy::Cancel,
        }
    }

    /// The pane that names what a run leaves owed stands once the run is
    /// over: it ended, or its stream ended with no final event, as a
    /// record of a killed worker does. It does not stand while the run
    /// goes on, for a stream a closed session cut, whose run goes on, nor
    /// for a run that settled what it owed.
    #[test]
    fn what_a_run_leaves_owed_has_its_pane_once_the_run_is_over_and_only_then() {
        let pane = |screen: &mut Screen| draw_screen(&mut screen.app).contains(LEFT_OWED);

        let mut in_flight = came_back();
        let lines = stream_of(web_stopped_before_its_handler(None));
        read(&mut in_flight, "runs web", &lines);
        assert!(!pane(&mut in_flight), "a run in flight leaves nothing yet");
        // The record ends there: its worker was killed.
        let _ = in_flight.app.end_stream();
        in_flight.app.child_exited = true;
        let shown = draw_screen(&mut in_flight.app);
        assert!(shown.contains(plain::NOT_ENDED_LINE), "{shown}");
        assert!(shown.contains(LEFT_OWED), "{shown}");
        assert!(shown.contains("  • web"), "{shown}");

        // A live run's stream that its session's close cut.
        let mut cut = Screen::new();
        read(&mut cut, "apply web", &lines);
        let _ = cut.app.end_stream();
        cut.app.child_exited = true;
        cut.app.end_not_reported = true;
        assert!(!pane(&mut cut), "how the run goes is not known");

        // A run that fired the handler leaves nothing owed.
        let mut settled = web_stopped_before_its_handler(None);
        settled.push(AppUpdate::HandlersSettled {
            items: vec!["web".parse().expect("a path")],
        });
        settled.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        let mut app = app_after_run("apply web", settled);
        assert!(!draw_screen(&mut app).contains(LEFT_OWED));
    }

    /// A run whose set names another plan file than its own says so in a
    /// pane above the pages, from the event on: while the run goes, which
    /// is before its first probe, and once it is over. A run that sent no
    /// such event has no such pane.
    #[test]
    fn a_run_whose_set_names_another_plan_file_has_a_pane_that_says_so_with_both_names() {
        let pane = "the set wormfarm was last written by the plan file plans/web.lusid, and this";
        let another = AppUpdate::SetNamesAnotherPlan(lusid_apply_stdio::AnotherPlan {
            set: "wormfarm".to_owned(),
            named: "plans/web.lusid".to_owned(),
            plan: "plans/db.lusid".to_owned(),
        });
        let mut events = web_apply_begins();
        let first_probe = events
            .iter()
            .position(|event| matches!(event, AppUpdate::ResourceStatesNodeStart { .. }))
            .expect("the first probe");
        events.insert(first_probe, another);

        let mut app = TuiApp::new("apply web".into());
        for line in &stream_of(events.clone())[..=first_probe + 1] {
            app.read_line(line).expect("the line is folded");
        }
        let shown = draw_screen(&mut app);
        assert!(shown.contains(pane), "before the first probe:\n{shown}");
        assert!(
            shown.contains("│plans/db.lusid: two descriptions"),
            "{shown}"
        );

        events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        let shown = draw_screen(&mut app_after_run("apply web", events));
        assert!(shown.contains(pane), "once the run is over:\n{shown}");

        let mut none = web_apply_begins();
        none.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        let shown = draw_screen(&mut app_after_run("apply web", none));
        assert!(!shown.contains("was last written by"), "{shown}");
    }

    /// A run that took a package manager's two version lists has a pane
    /// that names each package whose version it moved, with both
    /// versions, from the list after on. It names no package that is as
    /// it was, and a run in flight that holds the list before alone has
    /// no such pane. Where more moved than the pane holds, it counts
    /// the rest.
    #[test]
    fn a_run_that_took_both_version_lists_has_a_pane_that_names_each_package_it_moved_and_no_whole_list()
     {
        let list = |taken, packages: Vec<(String, &str)>| {
            AppUpdate::VersionList(lusid_apply_stdio::VersionList {
                manager: PackageManager::Apt,
                taken,
                packages: packages
                    .into_iter()
                    .map(|(package, version)| (package, version.to_owned()))
                    .collect(),
            })
        };
        let held = |curl: &'static str| {
            vec![
                ("adduser:all".to_owned(), "3.152"),
                ("curl:amd64".to_owned(), curl),
            ]
        };
        let mut events = web_apply_begins();
        events.push(list(lusid_apply_stdio::Taken::Before, held("8.14.1-2")));

        let mut app = TuiApp::new("apply web".into());
        for line in &stream_of(events.clone()) {
            app.read_line(line).expect("the line is folded");
        }
        let shown = draw_screen(&mut app);
        assert!(!shown.contains("package(s) installed"), "{shown}");

        let mut moved = held("8.14.1-3");
        moved.push(("lib-a:all".to_owned(), "1.0"));
        let mut ended = events.clone();
        ended.push(list(lusid_apply_stdio::Taken::After, moved));
        ended.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        let shown = draw_screen(&mut app_after_run("apply web", ended));
        assert!(shown.contains("versions"), "{shown}");
        assert!(
            shown.contains("apt: 3 package(s) installed as the run ended, and 2 differ"),
            "{shown}"
        );
        assert!(
            shown.contains("• curl:amd64 8.14.1-2 -> 8.14.1-3"),
            "{shown}"
        );
        assert!(shown.contains("• lib-a:all added at 1.0"), "{shown}");
        assert!(!shown.contains("adduser"), "{shown}");

        // More packages than a quarter of the screen holds: the pane
        // names as many as fit, and counts the rest.
        let many: Vec<(String, &str)> = (0..40)
            .map(|n| (format!("lib-{n:02}:all"), "1.0"))
            .chain(held("8.14.1-2"))
            .collect();
        let mut ended = events;
        ended.push(list(lusid_apply_stdio::Taken::After, many));
        ended.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        let shown = draw_screen(&mut app_after_run("apply web", ended));
        assert!(shown.contains("• lib-00:all added at 1.0"), "{shown}");
        assert!(shown.contains("more"), "{shown}");
        assert!(!shown.contains("lib-39:all"), "{shown}");
    }

    /// A run whose set holds a thing that is left, a thing lusid made of
    /// a type lusid never removes, shows it in the `set` pane, from the
    /// event on and once the run is over: that it is still on the
    /// machine, and that lusid tracks it no longer.
    #[test]
    fn a_run_whose_set_holds_a_thing_that_is_left_has_a_pane_that_shows_it_live_and_once_the_run_is_over()
     {
        let unnamed = AppUpdate::SetHoldsUnnamed(lusid_apply_stdio::Unnamed {
            left: vec![lusid_apply_stdio::UnnamedKey {
                key: "user:deploy".parse().expect("a key"),
                paths: vec!["web/deploy".parse().expect("a path")],
            }],
            ..Default::default()
        });
        let mut events = web_apply_begins();
        let first_probe = events
            .iter()
            .position(|event| matches!(event, AppUpdate::ResourceStatesNodeStart { .. }))
            .expect("the first probe");
        events.insert(first_probe, unnamed);
        let flat = |shown: &str| -> String {
            shown
                .lines()
                .map(|line| line.trim_matches(|c| c == '│' || c == ' '))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let says_it_is_left = |shown: &str| {
            let flat = flat(shown);
            assert!(flat.contains("lusid made and leaves"), "{shown}");
            assert!(
                flat.contains("which stay on the machine as they are"),
                "{shown}"
            );
            assert!(
                flat.contains("so lusid tracks them no longer: user:deploy (web/deploy)"),
                "{shown}"
            );
        };

        let mut app = TuiApp::new("apply web".into());
        for line in &stream_of(events.clone())[..=first_probe + 1] {
            app.read_line(line).expect("the line is folded");
        }
        says_it_is_left(&draw_screen(&mut app));

        events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        says_it_is_left(&draw_screen(&mut app_after_run("apply web", events)));
    }

    /// A run whose plan names a key to forget that its set holds shows
    /// it in the `set` pane, from the event on and once the run is over:
    /// that the thing is still on the machine, and that lusid tracks it
    /// no longer.
    #[test]
    fn a_run_whose_plan_names_a_key_to_forget_has_a_pane_that_shows_it_live_and_once_the_run_is_over()
     {
        let unnamed = AppUpdate::SetHoldsUnnamed(lusid_apply_stdio::Unnamed {
            named_to_forget: vec![lusid_apply_stdio::UnnamedKey {
                key: "file:/etc/issue".parse().expect("a key"),
                paths: vec!["web/issue".parse().expect("a path")],
            }],
            ..Default::default()
        });
        let mut events = web_apply_begins();
        let first_probe = events
            .iter()
            .position(|event| matches!(event, AppUpdate::ResourceStatesNodeStart { .. }))
            .expect("the first probe");
        events.insert(first_probe, unnamed);
        let says_it_is_forgotten = |shown: &str| {
            let flat: String = shown
                .lines()
                .map(|line| line.trim_matches(|c| c == '│' || c == ' '))
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                flat.contains("the plan names 1 thing(s) to forget that its set holds"),
                "{shown}"
            );
            assert!(
                flat.contains("so lusid tracks them no longer: file:/etc/issue (web/issue)"),
                "{shown}"
            );
        };

        let mut app = TuiApp::new("apply web".into());
        for line in &stream_of(events.clone())[..=first_probe + 1] {
            app.read_line(line).expect("the line is folded");
        }
        says_it_is_forgotten(&draw_screen(&mut app));

        events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        says_it_is_forgotten(&draw_screen(&mut app_after_run("apply web", events)));
    }

    /// A run whose set holds keys the plan stopped naming shows a
    /// forgotten key and a waiting one in the `set` pane, from the event
    /// on and once the run is over, under the plan file the set names
    /// where it says that too, and a key another set of the machine holds
    /// with that set's name. A run that sent no such event shows none.
    #[test]
    fn a_run_whose_set_holds_keys_the_plan_stopped_naming_has_a_pane_that_shows_a_forgotten_key_a_waiting_one_and_one_another_set_holds_with_its_name()
     {
        let key = |key: &str, path: &str| lusid_apply_stdio::UnnamedKey {
            key: key.parse().expect("a key"),
            paths: vec![path.parse().expect("a path")],
        };
        let unnamed = AppUpdate::SetHoldsUnnamed(lusid_apply_stdio::Unnamed {
            no_set: false,
            forgotten: vec![key("file:/etc/motd", "web/motd")],
            waiting: vec![key("apt:curl", "web/tools")],
            left: Vec::new(),
            named_to_forget: Vec::new(),
            held_by_others: vec![lusid_apply_stdio::HeldByOthers {
                key: "file:/etc/issue".parse().expect("a key"),
                paths: vec!["web/issue".parse().expect("a path")],
                sets: vec!["wormfarm-nas".to_owned()],
            }],
            removing: Vec::new(),
        });
        let another = AppUpdate::SetNamesAnotherPlan(lusid_apply_stdio::AnotherPlan {
            set: "wormfarm".to_owned(),
            named: "plans/web.lusid".to_owned(),
            plan: "plans/db.lusid".to_owned(),
        });
        let mut events = web_apply_begins();
        let first_probe = events
            .iter()
            .position(|event| matches!(event, AppUpdate::ResourceStatesNodeStart { .. }))
            .expect("the first probe");
        events.insert(first_probe, unnamed);
        events.insert(first_probe, another);

        let mut app = TuiApp::new("apply web".into());
        for line in &stream_of(events.clone())[..=first_probe + 2] {
            app.read_line(line).expect("the line is folded");
        }
        let shown = draw_screen(&mut app);
        let flat: String = shown
            .lines()
            .map(|line| line.trim_matches(|c| c == '│' || c == ' '))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            flat.contains("the set wormfarm was last written"),
            "{shown}"
        );
        assert!(
            flat.contains("lusid found or changed, which an apply forgets"),
            "before the first probe:\n{shown}"
        );
        assert!(flat.contains("file:/etc/motd (web/motd)"), "{shown}");
        assert!(
            flat.contains("wait on an undo their type has not built, or one a machine that is not booted cannot make: apt:curl (web/tools)"),
            "{shown}"
        );
        assert!(
            flat.contains("file:/etc/issue (web/issue), held by the set wormfarm-nas"),
            "{shown}"
        );

        events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        let shown = draw_screen(&mut app_after_run("apply web", events));
        assert!(
            shown.contains("file:/etc/motd (web/motd)"),
            "once the run is over:\n{shown}"
        );

        let mut none = web_apply_begins();
        none.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        let shown = draw_screen(&mut app_after_run("apply web", none));
        assert!(!shown.contains("the description stopped naming"), "{shown}");
    }

    /// The screen shows a removal from the event that lists it to what
    /// came of it: the `set` pane says what the apply is to remove, the
    /// ask's pane shows each thing by its key and what a yes does, the
    /// removal's operations stand under the first epoch, above its
    /// atoms, and the `set` pane then says the thing was removed. A
    /// removed key is in no tree, and no line of it reads one.
    #[test]
    fn a_run_that_removes_a_thing_shows_what_it_is_to_remove_its_ask_its_operations_and_what_came_of_it()
     {
        let old = lusid_apply_stdio::UnnamedKey {
            key: "file:/etc/old".parse().expect("a key"),
            paths: vec!["web/old".parse().expect("a path")],
        };
        let removing = AppUpdate::SetHoldsUnnamed(lusid_apply_stdio::Unnamed {
            removing: vec![old.clone()],
            ..Default::default()
        });
        let ask = AppUpdate::EpochReady {
            resource_epoch: 0,
            token: token_of(3),
            summary: lusid_apply_stdio::EpochSummary {
                ask: EpochAsk::Removals,
                atoms_total: 1,
                atoms_changed: 1,
                handlers: Vec::new(),
                change_labels: vec![lusid_apply_stdio::ChangeLabel {
                    atom: old.key.clone(),
                    kind: lusid_resource::ChangeKind::Removed,
                    summary: "File::Remove(path = /etc/old)".to_owned(),
                }],
                truncated_count: 0,
            },
        };
        let mut events = run_begins(RunKind::Apply, web_selection(), web_tree(), WEB_EPOCHS);
        events.extend([removing, ask]);
        let flat = |shown: &str| -> String {
            shown
                .lines()
                .map(|line| line.trim_matches(|c| c == '│' || c == ' '))
                .collect::<Vec<_>>()
                .join(" ")
        };

        let mut app = TuiApp::new("apply web".into());
        for line in stream_of(events.clone()) {
            app.read_line(&line).expect("the line is folded");
        }
        let shown = draw_screen(&mut app);
        let asked = flat(&shown);
        assert!(
            asked.contains("which an apply removes once that is approved"),
            "{shown}"
        );
        assert!(
            asked.contains("remove what the description stopped naming?"),
            "{shown}"
        );
        assert!(asked.contains("A yes removes"), "{shown}");
        assert!(
            asked.contains("file:/etc/old: removed: File::Remove(path = /etc/old)"),
            "{shown}"
        );
        let rows = build_epochs_rows(&app.app_view, app.pending_epoch.as_ref(), &app.epochs);
        assert!(
            rows.iter().any(|row| row.label == "Pending: 1 removal(s)"),
            "{rows:?}"
        );
        assert!(
            shown.contains("awaiting confirm of the removals"),
            "{shown}"
        );

        events.extend([
            AppUpdate::OperationsApplyEpochAdded {
                epoch_index: 0,
                resource_epoch: 0,
                phase: Phase::Removal,
                operations: vec![command_op("remove")],
            },
            AppUpdate::OperationApplyStart { index: (0, 0) },
            AppUpdate::OperationApplyComplete {
                index: (0, 0),
                error: None,
            },
            AppUpdate::Removal(lusid_apply_stdio::Removal {
                key: old.key,
                paths: old.paths,
                came: lusid_apply_stdio::RemovalCame::Removed {},
            }),
        ]);
        let mut app = TuiApp::new("apply web".into());
        for line in stream_of(events) {
            app.read_line(&line).expect("the line is folded");
        }
        assert!(app.pending_epoch.is_none(), "the ask was answered");
        let shown = draw_screen(&mut app);
        let removed = flat(&shown);
        let rows = build_epochs_rows(&app.app_view, app.pending_epoch.as_ref(), &app.epochs);
        let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
        let removals = labels
            .iter()
            .position(|label| *label == "Removals · 1 op event(s)");
        let atom = rows
            .iter()
            .position(|row| matches!(row.cursor, EpochsCursor::Atom { .. }));
        assert!(removals.is_some() && removals < atom, "{labels:?}");
        assert!(
            removed.contains(
                "removed file:/etc/old (web/old), which lusid made and the description stopped"
            ),
            "{shown}"
        );
        assert!(
            !removed.contains("remove what the description stopped naming?"),
            "{shown}"
        );
    }

    #[test]
    fn a_record_with_no_final_event_is_followed_to_the_run_s_final_event() {
        let lines = web_record();
        let (record, follows) = lines.split_at(lines.len() - 3);
        let mut back = came_back();
        read(&mut back, "runs web", record);
        let shown = draw_screen(&mut back.app);
        assert!(shown.contains("applying"), "the header:\n{shown}");
        assert!(!shown.contains("ended"), "the header:\n{shown}");
        assert_eq!(back.ending(), None);

        read(&mut back, "runs web", follows);
        worker_ends(&mut back);
        let shown = draw_screen(&mut back.app);
        assert!(shown.contains("complete · ended"), "the header:\n{shown}");
        assert!(left_as(&back.app, Some(Ok(())), Ok(())).is_ok());
    }

    /// A record that ends with no final event, read to its end, is a run
    /// that did not end. The screen says so, and the read did not fail:
    /// `lusid` names the run that did not end from there. On the screen of
    /// a run `lusid` started, the same stream is a failed one.
    #[test]
    fn a_record_read_to_its_end_with_no_final_event_is_a_run_that_did_not_end_and_no_failed_read() {
        for (mut screen, did_not_end) in [(came_back(), true), (Screen::new(), false)] {
            let lines = web_record();
            read(&mut screen, "runs web", &lines[..lines.len() - 1]);
            let stream_end = screen.app.end_stream();
            screen.app.child_exited = true;

            let shown = draw_screen(&mut screen.app);
            let says = shown.contains("run did not end: its record holds no final event");
            assert_eq!(says, did_not_end, "the header:\n{shown}");
            assert!(!shown.contains("x cancel"), "no key:\n{shown}");
            let left = left_as(&screen.app, Some(Ok(())), stream_end);
            assert_eq!(left.is_ok(), did_not_end, "{left:?}");
        }
    }

    /// A reading worker that failed, and whose stream ended with no line
    /// of the run, as one asked for a run with no record, leaves no screen
    /// up: the refusal is `lusid`'s to print on the operator's own
    /// terminal.
    #[test]
    fn a_read_that_is_refused_before_it_shows_a_line_leaves_the_screen_at_once() {
        let mut back = came_back();
        back.app.child_exited = true;
        back.app.child_failed = true;
        assert!(!back.app.read_was_refused(), "its stream may hold the run");
        let _ = back.app.end_stream();
        assert!(back.app.read_was_refused());
        back.app.child_failed = false;
        assert!(!back.app.read_was_refused(), "a worker that ended cleanly");

        let mut shown = came_back_short_by(1);
        shown.app.child_exited = true;
        shown.app.child_failed = true;
        let _ = shown.app.end_stream();
        assert!(!shown.app.read_was_refused(), "the run is on the screen");

        let mut live = Screen::new();
        live.app.child_exited = true;
        live.app.child_failed = true;
        let _ = live.app.end_stream();
        assert!(!live.app.read_was_refused(), "a run lusid started");
    }

    #[test]
    fn the_footer_of_a_run_in_flight_says_that_leaving_does_not_end_the_run() {
        let lines = web_record();
        let (in_flight, final_event) = lines.split_at(lines.len() - 1);
        for mut screen in [Screen::new(), came_back()] {
            read(&mut screen, "apply web", in_flight);
            let footer = render_footer(120, &screen.app);
            assert!(footer.contains("q leave, the run goes on"), "{footer:?}");
            assert!(!footer.contains("quit"), "{footer:?}");

            read(&mut screen, "apply web", final_event);
            let footer = render_footer(120, &screen.app);
            assert!(footer.contains("q quit"), "{footer:?}");
            assert!(!footer.contains("leave"), "{footer:?}");
        }
    }

    #[test]
    fn the_footer_of_a_run_that_ends_with_lusid_says_that_leaving_ends_the_run() {
        let lines = web_record();
        let in_flight = &lines[..lines.len() - 1];
        let mut screen = Screen::new();
        screen.of_a_run_that_ends_with_lusid();

        read(&mut screen, "apply web --root /mnt/root", in_flight);

        let footer = render_footer(120, &screen.app);
        assert!(footer.contains("q quit, which ends the run"), "{footer:?}");
        assert!(!footer.contains("the run goes on"), "{footer:?}");
    }

    /// The ask before a cancel says what it leaves: what the run changed
    /// stays changed, and a handler it leaves owed is fired by the next
    /// apply, whatever approves that apply, so its words name no flag.
    #[test]
    fn the_ask_before_a_cancel_says_the_next_apply_fires_what_is_owed_and_names_no_flag() {
        let text = cancel_text();
        let lines: Vec<String> = text
            .lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
        assert_eq!(
            lines,
            [
                "a yes tells the run to stop: what it has out runs to its end, it starts nothing \
                 more, and it ends as aborted",
                "  • what it changed stays changed: epochs applied stay applied",
                "  • a handler that a change already made would have fired may be left owed: the \
                 next apply fires it",
            ]
        );
        assert!(lines.iter().all(|line| !line.contains("--")), "{lines:?}");
    }

    #[test]
    fn q_and_ctrl_c_send_no_cancel_and_the_cancel_key_sends_one_only_after_it_has_asked() {
        let ctrl_c = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        for leaves in [key_event(KeyCode::Char('q')), ctrl_c] {
            // With no ask up, and at the ask before a cancel.
            for asking in [false, true] {
                let mut back = came_back_short_by(1);
                if asking {
                    press(&mut back, KeyCode::Char('x'));
                }
                assert!(back.app.handle_event(leaves.clone()).unwrap(), "{leaves:?}");
                assert!(!back.app.take_cancel(), "{leaves:?} sends no cancel");
            }
        }

        let mut back = came_back_short_by(1);
        let footer = render_footer(120, &back.app);
        assert!(
            footer.contains("x cancel"),
            "the key is offered: {footer:?}"
        );

        // The key asks, and sends nothing. The ask says what a cancel
        // does not undo.
        assert!(!press(&mut back, KeyCode::Char('x')));
        assert!(!back.app.take_cancel(), "the key asks first");
        let shown = draw_screen(&mut back.app);
        assert!(
            shown.contains("Tell this run to stop?"),
            "the ask:\n{shown}"
        );
        assert!(shown.contains("↵/y stop it"), "the ask:\n{shown}");
        assert!(shown.contains("stay applied"), "the ask:\n{shown}");
        assert!(shown.contains("left owed"), "the ask:\n{shown}");
        // The pane's last line is wrapped after "fires": its words are
        // held whole by the test of `cancel_text`.
        assert!(shown.contains("the next apply fires"), "the ask:\n{shown}");

        // A no sends none, and the key is offered again.
        assert!(!press(&mut back, KeyCode::Esc), "a no leaves no screen");
        assert!(!back.app.take_cancel(), "a no sends no cancel");
        assert!(render_footer(120, &back.app).contains("x cancel"));

        // A yes sends one, once. While it is on its way a second one
        // would change nothing: the key is offered no more, and the
        // screen does not yet say that the run was told.
        press(&mut back, KeyCode::Char('x'));
        assert!(!press(&mut back, KeyCode::Char('y')));
        assert!(back.app.take_cancel(), "a yes sends the cancel");
        assert!(!back.app.take_cancel(), "one cancel");
        let footer = render_footer(160, &back.app);
        assert!(footer.contains("sending the cancel"), "{footer:?}");
        assert!(!footer.contains("told to stop"), "{footer:?}");
        assert!(!footer.contains("x cancel"), "{footer:?}");
        press(&mut back, KeyCode::Char('x'));
        press(&mut back, KeyCode::Char('y'));
        assert!(!back.app.take_cancel(), "a second press sends none");

        // Once it is written the run stops when what it has out has
        // ended, and the key stays away.
        let mut told = came_back_short_by(1);
        press(&mut told, KeyCode::Char('x'));
        press(&mut told, KeyCode::Char('y'));
        assert!(told.app.take_cancel());
        told.app.cancel_came_to(Ok(()));
        let footer = render_footer(160, &told.app);
        assert!(footer.contains("told to stop"), "{footer:?}");
        assert!(!footer.contains("x cancel"), "{footer:?}");
        press(&mut told, KeyCode::Char('x'));
        press(&mut told, KeyCode::Char('y'));
        assert!(!told.app.take_cancel(), "a second press sends none");

        // A cancel that was not sent says why, and the key is offered
        // again.
        back.app.cancel_came_to(Err(AppError::NotApproved));
        let shown = draw_screen(&mut back.app);
        assert!(shown.contains("the cancel was not sent"), "{shown}");
        assert!(
            shown.contains(&AppError::NotApproved.to_string()),
            "{shown}"
        );
        assert!(shown.contains("x cancel"), "{shown}");
    }

    /// The stream says that the run was told to stop, so every screen of
    /// the run knows, whoever sent the cancel: that of
    /// `runs <machine> <run> --cancel`, and one that follows a run another
    /// canceled.
    #[test]
    fn a_screen_whose_stream_says_the_run_was_told_to_stop_says_it_is_stopping_and_offers_no_cancel()
     {
        for by in [ToldBy::Cancel, ToldBy::Signal] {
            let mut events = web_apply_begins();
            events.push(AppUpdate::RunToldToStop { by });
            let mut back = came_back();
            read(&mut back, "runs web", &stream_of(events));

            let shown = draw_screen(&mut back.app);
            let header = format!("stopping: told to stop by {}", by.words());
            assert!(shown.contains(&header), "the header:\n{shown}");
            let footer = render_footer(160, &back.app);
            assert!(footer.contains("told to stop"), "{footer:?}");
            assert!(!footer.contains("x cancel"), "{footer:?}");
            press(&mut back, KeyCode::Char('x'));
            assert!(!back.app.asks_to_cancel(), "the key is offered no more");
            press(&mut back, KeyCode::Char('y'));
            assert!(!back.app.take_cancel(), "a second cancel is not sent");
        }

        // An ask to cancel goes once another has told the run.
        let mut events = web_apply_begins();
        events.push(AppUpdate::RunToldToStop { by: ToldBy::Cancel });
        let lines = stream_of(events);
        let (told, before) = lines.split_last().expect("the stream has lines");
        let mut asking = came_back();
        read(&mut asking, "runs web", before);
        press(&mut asking, KeyCode::Char('x'));
        assert!(asking.app.asks_to_cancel());
        read(&mut asking, "runs web", std::slice::from_ref(told));
        assert!(!asking.app.asks_to_cancel());

        // A run that ended says how it ended, and nothing of stopping.
        let mut ended = web_apply_begins();
        ended.push(AppUpdate::RunToldToStop { by: ToldBy::Cancel });
        ended.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        let mut over = came_back();
        read(&mut over, "runs web", &stream_of(ended));
        worker_ends(&mut over);
        let shown = draw_screen(&mut over.app);
        assert!(!shown.contains("stopping"), "the header:\n{shown}");
        assert!(!shown.contains("told to stop"), "the footer:\n{shown}");
    }

    #[test]
    fn a_record_that_ends_at_an_ask_shows_the_ask_and_the_yes_key_sends_an_answer_and_the_no_key_a_no()
     {
        let answers = [
            (KeyCode::Char('y'), AckAction::Apply),
            (KeyCode::Enter, AckAction::Apply),
            (KeyCode::Esc, AckAction::Abort),
        ];
        for (key, action) in answers {
            let mut events = web_apply_begins();
            events.extend(probed("/b", Some(write_of("/b"))));
            events.push(AppUpdate::EpochReady {
                resource_epoch: 1,
                token: token_of(1),
                summary: summary_of(1),
            });
            let mut back = came_back();
            read(&mut back, "runs web", &stream_of(events));

            let shown = draw_screen(&mut back.app);
            assert!(shown.contains("apply this epoch?"), "the ask:\n{shown}");
            assert!(shown.contains("Epoch 2/2 · 1 atoms"), "the ask:\n{shown}");
            assert!(shown.contains("awaiting confirm"), "the header:\n{shown}");

            // A cancel that was not sent stands below the ask, whose pane
            // says what a yes approves. At the ask before a cancel, a
            // yes is to the cancel, and answers nothing of the run's.
            press(&mut back, KeyCode::Char('x'));
            press(&mut back, KeyCode::Char('y'));
            assert_eq!(back.app.pending_answer, None);
            assert!(back.app.take_cancel());
            back.app.cancel_came_to(Err(AppError::NotApproved));
            let shown = draw_screen(&mut back.app);
            assert!(shown.contains("apply this epoch?"), "the ask:\n{shown}");
            assert!(!shown.contains(CANCEL_NOT_SENT), "the ask:\n{shown}");

            assert!(!press(&mut back, key), "{key:?} leaves no screen");
            // The answer holds the token the record's ask gave.
            let answer = AskAnswer {
                token: token_of(1),
                action,
            };
            assert_eq!(back.app.pending_answer, Some(answer), "{key:?}");
            assert!(!back.app.take_cancel(), "{key:?} sends no cancel");
        }
    }

    #[test]
    fn for_a_run_that_has_ended_the_cancel_key_is_not_offered_and_does_nothing() {
        // A run that ended, and one whose record the read reached the
        // end of.
        let mut ended = came_back_short_by(0);
        let mut read_to_its_end = came_back_short_by(1);
        read_to_its_end.app.child_exited = true;
        // A run `lusid` started has no such key, in flight too.
        let mut live = Screen::new();
        let lines = web_record();
        read(&mut live, "apply web", &lines[..lines.len() - 1]);

        for (screen, case) in [
            (&mut ended, "the run ended"),
            (&mut read_to_its_end, "the read ended"),
            (&mut live, "a run lusid started"),
        ] {
            let shown = draw_screen(&mut screen.app);
            assert!(!shown.contains("x cancel"), "{case}:\n{shown}");

            assert!(!press(screen, KeyCode::Char('x')), "{case}");
            assert_eq!(screen.app.cancel, Cancel::Idle, "{case}");
            press(screen, KeyCode::Char('y'));
            assert!(!screen.app.take_cancel(), "{case}: no cancel is sent");
            let shown = draw_screen(&mut screen.app);
            assert!(
                !shown.contains("Tell this run to stop?"),
                "{case}:\n{shown}"
            );

            // The help lists no key that does nothing.
            press(screen, KeyCode::Char('?'));
            let help = draw_screen(&mut screen.app);
            assert!(help.contains("Help"), "{case}:\n{help}");
            assert!(!help.contains("cancel"), "{case}:\n{help}");
        }

        // The ask before a cancel goes when the run ends under it.
        let mut asking = came_back_short_by(1);
        press(&mut asking, KeyCode::Char('x'));
        read(&mut asking, "runs web", &lines[lines.len() - 1..]);
        assert!(!asking.app.asks_to_cancel());
        press(&mut asking, KeyCode::Char('y'));
        assert!(!asking.app.take_cancel(), "no cancel to a run that ended");

        // While the key is offered, the help lists it.
        let mut in_flight = came_back_short_by(1);
        press(&mut in_flight, KeyCode::Char('?'));
        let help = draw_screen(&mut in_flight.app);
        assert!(help.contains("x            cancel the run"), "{help}");
    }

    /// A letter typed into the filter's prompt is the filter's, the two
    /// that are keys of every page among them.
    #[test]
    fn the_filter_s_prompt_takes_the_letters_that_are_keys_of_every_page() {
        let mut back = came_back_short_by(1);
        back.app.follow = false;
        press(&mut back, KeyCode::Char('/'));
        for letter in ['f', '?', 'x'] {
            press(&mut back, KeyCode::Char(letter));
        }
        assert_eq!(back.app.tree.filter, "f?x");
        assert!(!back.app.follow, "f toggled follow");
        assert!(!back.app.show_help, "? opened the help");
        assert_eq!(back.app.cancel, Cancel::Idle, "x asked to cancel");
    }

    // ------------------------------------------------------------------
    // The loop, over a test backend
    // ------------------------------------------------------------------

    // A test backend never fails, and `show_on` returns what its terminal
    // refused as a `TuiError`.
    impl From<std::convert::Infallible> for TuiError {
        fn from(never: std::convert::Infallible) -> Self {
            match never {}
        }
    }

    /// What a test sees of the terminal [`show_on`] draws on.
    #[derive(Debug, Clone, Default)]
    struct Seen {
        /// The screen, as it was last drawn.
        text: String,

        /// How many times the terminal was told to forget what is on it,
        /// each of which makes the next draw one of the whole screen.
        cleared: usize,

        /// The terminal was dropped, which is where `tui` gives the
        /// operator's terminal back.
        given_back: bool,
    }

    /// A `TestBackend` that tells the test what is done to it, while
    /// [`show_on`] holds the terminal.
    struct Watched {
        inner: TestBackend,
        seen: watch::Sender<Seen>,
    }

    impl Backend for Watched {
        type Error = std::convert::Infallible;

        fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.inner.draw(content)
        }

        fn hide_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.hide_cursor()
        }

        fn show_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.show_cursor()
        }

        fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
            self.inner.get_cursor_position()
        }

        fn set_cursor_position<P: Into<Position>>(&mut self, at: P) -> Result<(), Self::Error> {
            self.inner.set_cursor_position(at)
        }

        fn clear(&mut self) -> Result<(), Self::Error> {
            self.inner.clear()
        }

        // How a terminal that fills the screen forgets what is on it.
        fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
            if clear_type == ClearType::All {
                self.seen.send_modify(|seen| seen.cleared += 1);
            }
            self.inner.clear_region(clear_type)
        }

        fn size(&self) -> Result<Size, Self::Error> {
            self.inner.size()
        }

        fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
            self.inner.window_size()
        }

        // The last call of each draw.
        fn flush(&mut self) -> Result<(), Self::Error> {
            let text = buffer_text(self.inner.buffer());
            self.seen.send_modify(|seen| seen.text = text);
            self.inner.flush()
        }
    }

    impl Drop for Watched {
        fn drop(&mut self) {
            self.seen.send_modify(|seen| seen.given_back = true);
        }
    }

    /// The test's ends of what [`show_on`] is handed: the keys, the
    /// worker and the terminal.
    struct Hands {
        keys: UnboundedSender<Event>,

        /// The worker's stdout, until its stream ends.
        stdout: Option<DuplexStream>,

        /// How the worker ends, until it has.
        ends: Option<oneshot::Sender<Result<(), TuiError>>>,

        seen: watch::Receiver<Seen>,

        /// Whether [`show_on`] has returned.
        returned: Arc<AtomicBool>,

        /// The clock the screen reads the time an ask has left off,
        /// which reads [`stream_written`] until the test sets it.
        clock: watch::Sender<SystemTime>,
    }

    impl Hands {
        /// Set the screen's clock to `at` past [`stream_written`], which
        /// is no earlier than it reads.
        fn advance_to(&self, at: Duration) {
            let at = stream_written() + at;
            assert!(at >= *self.clock.borrow(), "a clock only goes forward");
            self.clock.send_replace(at);
        }

        fn press(&self, code: KeyCode) {
            self.send(key_event(code));
        }

        fn send(&self, event: Event) {
            self.keys.send(event).expect("the screen reads its keys");
        }

        /// The operator types `text`, a key for each character.
        fn type_in(&self, text: &str) {
            for typed in text.chars() {
                self.press(KeyCode::Char(typed));
            }
        }

        /// The worker writes `lines` on its stdout.
        async fn writes(&mut self, lines: &[String]) {
            let stdout = self.stdout.as_mut().expect("the stream has not ended");
            for line in lines {
                let line = format!("{line}\n");
                stdout.write_all(line.as_bytes()).await.unwrap();
            }
        }

        /// The worker's stream ends.
        fn stream_ends(&mut self) {
            self.stdout = None;
        }

        /// The worker ends as `end` says.
        fn worker_ends(&mut self, end: Result<(), TuiError>) {
            let ends = self.ends.take().expect("the worker ends once");
            ends.send(end).expect("the screen waits on its worker");
        }

        /// Wait until the screen is drawn with `text` on it.
        async fn sees(&mut self, text: &str) -> Seen {
            let seen = self.seen.wait_for(|seen| seen.text.contains(text)).await;
            match seen {
                Ok(seen) => seen.clone(),
                Err(_) => panic!("the screen was left before it showed {text:?}"),
            }
        }

        /// Wait until the screen is drawn with no `text` on it.
        async fn sees_no_more(&mut self, text: &str) -> Seen {
            let seen = self.seen.wait_for(|seen| !seen.text.contains(text)).await;
            match seen {
                Ok(seen) => seen.clone(),
                Err(_) => panic!("the screen was left while it showed {text:?}"),
            }
        }

        /// Have the loop turn, twice at least: the help is opened and
        /// seen drawn, then closed and seen gone.
        async fn turns_the_loop(&mut self) {
            const HELP: &str = "Help";
            self.press(KeyCode::Char('?'));
            self.sees(HELP).await;
            self.press(KeyCode::Char('?'));
            let gone = self.seen.wait_for(|seen| !seen.text.contains(HELP)).await;
            gone.expect("the screen is up");
        }

        /// Wait until the terminal is given back.
        async fn sees_the_terminal_given_back(&mut self) {
            let seen = self.seen.wait_for(|seen| seen.given_back).await;
            seen.expect("the terminal says so as it is dropped");
        }

        /// The worker writes [`web_record`] but for its final event, and
        /// the screen shows that run in flight.
        async fn shows_a_run_in_flight(&mut self) {
            let lines = web_record();
            self.writes(&lines[..lines.len() - 1]).await;
            self.sees("applying").await;
        }

        /// The operator presses the key that cancels and says yes at its
        /// ask, and the screen says that the cancel is on its way.
        async fn says_yes_to_a_cancel(&mut self) {
            self.press(KeyCode::Char(CANCEL_KEY));
            self.sees("Tell this run to stop?").await;
            self.press(KeyCode::Char('y'));
            self.sees("sending the cancel").await;
        }
    }

    /// How long a test gives [`show_on`] and its script. All of it is in
    /// memory, so only a screen that waits on what never comes takes this
    /// long.
    const LOOP_BUDGET: Duration = Duration::from_secs(120);

    /// Run [`show_on`] over `screen` with a test backend, a channel of
    /// keys and a worker held in memory, while `script` plays the operator
    /// and the worker. Returns what the screen came to, and what was
    /// written on the worker's stdin.
    ///
    /// The worker is not seen to end, and its stream does not end, unless
    /// the script says so.
    async fn shown<Script>(screen: &mut Screen, script: Script) -> (Result<(), TuiError>, String)
    where
        Script: AsyncFnOnce(&mut Hands),
    {
        let mut stdin = Vec::new();
        let left = shown_writing_on(&mut stdin, screen, script).await;
        let stdin = String::from_utf8(stdin).expect("an answer is JSON");
        (left, stdin)
    }

    /// As [`shown`], with the worker's stdin the test's own: `stdin` is
    /// what the screen writes its answers on, and is dropped
    /// as the screen is left.
    async fn shown_writing_on<Stdin, Script>(
        mut stdin: Stdin,
        screen: &mut Screen,
        script: Script,
    ) -> Result<(), TuiError>
    where
        Stdin: AsyncWrite + Unpin,
        Script: AsyncFnOnce(&mut Hands),
    {
        let (keys, read) = unbounded_channel();
        let (stdout, worker_stdout) = tokio::io::duplex(1 << 20);
        let (ends, ended) = oneshot::channel();
        let (seen, sees) = watch::channel(Seen::default());
        let returned = Arc::new(AtomicBool::new(false));
        let (clock, reads) = watch::channel(stream_written());
        screen.clock = AskClock::Driven(reads);
        let mut hands = Hands {
            keys,
            stdout: Some(stdout),
            ends: Some(ends),
            seen: sees,
            returned: returned.clone(),
            clock,
        };
        let backend = Watched {
            inner: TestBackend::new(160, 50),
            seen,
        };
        let open = move || {
            // Stands for a line another thread logs as the terminal is
            // taken, which is a line over the screen too.
            tracing::info!("the terminal is taken");
            Box::new(ratatui::Terminal::new(backend).unwrap())
        };
        let wait = Box::pin(async {
            match ended.await {
                Ok(end) => end,
                Err(_) => std::future::pending().await,
            }
        });
        let no_stderr = tokio::io::empty();
        let show = async {
            let read = move || read;
            let left = show_on(
                open,
                read,
                screen,
                &mut stdin,
                worker_stdout,
                no_stderr,
                wait,
            );
            let left = left.await;
            returned.store(true, Ordering::SeqCst);
            left
        };
        let both = async { tokio::join!(show, script(&mut hands)) };
        let (left, ()) = tokio::time::timeout(LOOP_BUDGET, both)
            .await
            .expect("the screen is left, and the script ends");
        drop(stdin);
        left
    }

    /// A [`Canceler`] that counts its calls. Each cancel it starts comes
    /// back as the test next sends.
    fn counted_cancel() -> (
        Canceler,
        Arc<AtomicUsize>,
        UnboundedSender<Result<(), AppError>>,
    ) {
        let calls = Arc::new(AtomicUsize::new(0));
        let (comes_back, came_back) = unbounded_channel();
        let came_back = Arc::new(tokio::sync::Mutex::new(came_back));
        let counted = calls.clone();
        let cancel: Canceler = Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            let came_back = came_back.clone();
            Box::pin(async move {
                let told = came_back.lock().await.recv().await;
                told.expect("the test says what each cancel comes to")
            })
        });
        (cancel, calls, comes_back)
    }

    /// The writer of `lusid`'s log in a test: stderr, which on a terminal
    /// is the terminal the screen draws on. It keeps each write, and
    /// whether the screen was up as it was made.
    #[derive(Clone, Default)]
    struct TerminalStderr {
        writes: Arc<std::sync::Mutex<Vec<Written>>>,

        /// The terminal [`show_on`] draws on, once the script has said so.
        screen: Arc<std::sync::Mutex<Option<watch::Receiver<Seen>>>>,
    }

    #[derive(Debug)]
    struct Written {
        text: String,
        over_the_screen: bool,
    }

    impl TerminalStderr {
        /// Tell the writer which terminal is the screen's.
        fn draws_on(&self, hands: &Hands) {
            *self.screen.lock().unwrap() = Some(hands.seen.clone());
        }

        fn written(&self) -> String {
            let writes = self.writes.lock().unwrap();
            writes.iter().map(|written| written.text.as_str()).collect()
        }

        /// What was written while the screen was up.
        fn written_over_the_screen(&self) -> Vec<String> {
            let writes = self.writes.lock().unwrap();
            let over = writes.iter().filter(|written| written.over_the_screen);
            over.map(|written| written.text.clone()).collect()
        }
    }

    impl Write for TerminalStderr {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let screen = self.screen.lock().unwrap();
            let over_the_screen = screen
                .as_ref()
                .is_some_and(|seen| !seen.borrow().given_back);
            self.writes.lock().unwrap().push(Written {
                text: String::from_utf8_lossy(bytes).into_owned(),
                over_the_screen,
            });
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Make `lusid`'s log of this thread one at `info` that writes on
    /// `stderr`, until the guard is dropped.
    fn log_on(stderr: &TerminalStderr) -> tracing::subscriber::DefaultGuard {
        let log = crate::log::Log::new(stderr.clone());
        tracing::subscriber::set_default(crate::log::subscriber("info", log))
    }

    /// A line of `lusid`'s log goes to stderr, the terminal the screen is
    /// drawn on, so one written while the screen is up lands over it.
    #[tokio::test]
    async fn no_line_lusid_logs_at_info_while_a_screen_is_up_reaches_the_terminal() {
        let stderr = TerminalStderr::default();
        let _log = log_on(&stderr);
        let mut screen = Screen::new();
        let (left, _) = shown(&mut screen, async |hands| {
            stderr.draws_on(hands);
            hands.turns_the_loop().await;
            tracing::info!("a line logged while the screen is up");
            hands.turns_the_loop().await;
            assert_eq!(stderr.written(), "", "the screen is still up");
            hands.press(KeyCode::Char('q'));
        })
        .await;
        // No worker was seen to end, so the screen left a run in flight.
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(stderr.written_over_the_screen(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_line_lusid_logs_while_a_screen_is_up_is_written_once_the_terminal_is_given_back_in_the_order_logged()
     {
        let stderr = TerminalStderr::default();
        let _log = log_on(&stderr);
        tracing::info!("before the screen");
        assert!(stderr.written().contains("before the screen"), "at once");

        let mut screen = Screen::new();
        let (left, _) = shown(&mut screen, async |hands| {
            stderr.draws_on(hands);
            hands.turns_the_loop().await;
            tracing::info!("first on the screen");
            tracing::error!("second on the screen");
            tracing::debug!("below the log's level");
            tracing::info!("third on the screen");
            hands.press(KeyCode::Char('q'));
        })
        .await;
        // No worker was seen to end, so the screen left a run in flight.
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        tracing::info!("after the screen");

        assert_eq!(stderr.written_over_the_screen(), Vec::<String>::new());
        let written = stderr.written();
        let lines: Vec<&str> = written.lines().collect();
        let said = [
            "before the screen",
            "the terminal is taken",
            "first on the screen",
            "second on the screen",
            "third on the screen",
            "after the screen",
        ];
        assert_eq!(lines.len(), said.len(), "{written}");
        for (line, said) in lines.iter().zip(said) {
            assert!(line.contains(said), "{said:?} in {line:?}:\n{written}");
        }
        assert!(lines[3].contains("ERROR"), "{written}");
    }

    #[tokio::test]
    async fn a_yes_at_the_ask_before_a_cancel_calls_the_canceler_once_and_q_and_ctrl_c_never_call_it()
     {
        let ctrl_c = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        for leaves in [key_event(KeyCode::Char('q')), ctrl_c] {
            // With no ask up, and at the ask before a cancel.
            for asking in [false, true] {
                let (cancel, calls, _comes_back) = counted_cancel();
                let mut back = Screen::of_a_record(cancel);
                let (left, _) = shown(&mut back, async |hands| {
                    hands.shows_a_run_in_flight().await;
                    if asking {
                        hands.press(KeyCode::Char(CANCEL_KEY));
                        hands.sees("Tell this run to stop?").await;
                    }
                    hands.send(leaves.clone());
                })
                .await;
                assert!(matches!(left, Err(TuiError::Left)), "{leaves:?}: {left:?}");
                assert_eq!(calls.load(Ordering::SeqCst), 0, "{leaves:?}");
            }
        }

        let (cancel, calls, comes_back) = counted_cancel();
        let mut back = Screen::of_a_record(cancel);
        let (left, _) = shown(&mut back, async |hands| {
            hands.shows_a_run_in_flight().await;
            hands.press(KeyCode::Char(CANCEL_KEY));
            hands.sees("Tell this run to stop?").await;
            assert_eq!(calls.load(Ordering::SeqCst), 0, "the key asks first");
            hands.press(KeyCode::Char('y'));
            hands.sees("sending the cancel").await;
            assert_eq!(calls.load(Ordering::SeqCst), 1, "a yes sends the cancel");

            // Once it is written, a second yes has no ask to answer.
            comes_back.send(Ok(())).unwrap();
            hands.sees("told to stop").await;
            hands.press(KeyCode::Char(CANCEL_KEY));
            hands.press(KeyCode::Char('y'));
            hands.press(KeyCode::Char('q'));
        })
        .await;
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// A key's release is an event of its own on Windows, where every key
    /// sends one after its press. It does nothing on the screen: the key
    /// that asks to cancel opens no ask, a yes sends nothing, Esc keeps
    /// the ask up, and `q` and Ctrl-C leave nothing. Each press acts.
    #[tokio::test]
    async fn a_key_s_release_does_nothing_on_the_screen_and_its_press_acts() {
        let released = |code: KeyCode, modifiers: KeyModifiers| {
            Event::Key(KeyEvent::new_with_kind(
                code,
                modifiers,
                KeyEventKind::Release,
            ))
        };
        let plain = |code: KeyCode| released(code, KeyModifiers::NONE);
        let (cancel, calls, comes_back) = counted_cancel();
        let mut back = Screen::of_a_record(cancel);
        let (left, _) = shown(&mut back, async |hands| {
            hands.shows_a_run_in_flight().await;

            // A release of either leaves no screen: the keys after it are
            // read.
            hands.send(plain(KeyCode::Char('q')));
            hands.send(released(KeyCode::Char('c'), KeyModifiers::CONTROL));
            // A release of the key that asks opens no ask, so the yes
            // pressed after it answers none and sends nothing.
            hands.send(plain(KeyCode::Char(CANCEL_KEY)));
            hands.press(KeyCode::Char('y'));
            hands.press(KeyCode::Char(CANCEL_KEY));
            hands.sees("Tell this run to stop?").await;
            assert_eq!(calls.load(Ordering::SeqCst), 0, "no ask was up at the yes");

            // A release of the yes sends nothing, and the Esc pressed
            // after it takes the ask down with no cancel sent.
            hands.send(plain(KeyCode::Char('y')));
            hands.press(KeyCode::Esc);
            hands.sees_no_more("Tell this run to stop?").await;
            assert_eq!(
                calls.load(Ordering::SeqCst),
                0,
                "a yes's release sent a cancel"
            );

            // A release of Esc keeps the ask up, so the yes pressed after
            // it answers it.
            hands.press(KeyCode::Char(CANCEL_KEY));
            hands.sees("Tell this run to stop?").await;
            hands.send(plain(KeyCode::Esc));
            hands.press(KeyCode::Char('y'));
            hands.sees("sending the cancel").await;
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            comes_back.send(Ok(())).unwrap();
            hands.sees("told to stop").await;
            hands.press(KeyCode::Char('q'));
        })
        .await;
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// The screen of a run a person's command started, whose Ctrl-C tells
    /// the run to stop by `cancel`.
    fn started_by_a_person(cancel: Canceler) -> Screen {
        let mut screen = Screen::new();
        screen.whose_ctrl_c_stops_its_run(cancel);
        screen
    }

    fn ctrl_c() -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
    }

    /// Ctrl-C is a person's stop. The screen asks nothing before it sends,
    /// and stays up. The second Ctrl-C leaves the run, which `lusid` exits
    /// 6 for, and sends no second cancel.
    #[tokio::test]
    async fn the_first_ctrl_c_on_the_screen_of_a_run_a_person_started_sends_the_cancel_with_no_ask_and_a_second_leaves_the_run_with_exit_6()
     {
        let (cancel, calls, comes_back) = counted_cancel();
        let mut screen = started_by_a_person(cancel);
        let (left, _) = shown(&mut screen, async |hands| {
            hands.shows_a_run_in_flight().await;
            let seen = hands.sees("Ctrl-C stop the run").await;
            assert!(!seen.text.contains("x cancel"), "no key:\n{}", seen.text);

            hands.send(ctrl_c());
            let seen = hands.sees("sending the cancel").await;
            assert_eq!(calls.load(Ordering::SeqCst), 1, "Ctrl-C sends the cancel");
            assert!(!seen.text.contains("Tell this run to stop?"), "no ask");
            assert!(!seen.text.contains("Ctrl-C stop the run"), "{}", seen.text);

            comes_back.send(Ok(())).unwrap();
            hands.sees("told to stop").await;
            hands.send(ctrl_c());
        })
        .await;
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the second sends nothing");

        let watched = crate::leave::Watched::of("web");
        watched.started(None);
        let left = crate::left_or(left.map_err(AppError::Tui), &watched);
        let error = left.expect_err("the run was left");
        assert_eq!(error.exit_code(), 6);
    }

    /// A second Ctrl-C leaves while the cancel is still on its way too: a
    /// cancel waits on what the run has out, which may be long.
    #[tokio::test]
    async fn a_second_ctrl_c_while_the_cancel_is_on_its_way_leaves_the_run() {
        let (cancel, calls, comes_back) = counted_cancel();
        let mut screen = started_by_a_person(cancel);
        let (left, _) = shown(&mut screen, async |hands| {
            hands.shows_a_run_in_flight().await;
            hands.send(ctrl_c());
            hands.sees("sending the cancel").await;
            hands.send(ctrl_c());
            hands.sees_the_terminal_given_back().await;
            comes_back.send(Ok(())).unwrap();
        })
        .await;
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// A Ctrl-C while a left screen waits on its cancel is a real `SIGINT`,
    /// since the terminal is given back. It is a second Ctrl-C all the
    /// same: it waits on that cancel, sends none of its own, and leaves the
    /// run with exit 6.
    #[tokio::test]
    async fn a_sigint_while_a_left_screen_waits_on_its_cancel_leaves_the_run_with_exit_6_and_starts_no_second_cancel()
     {
        let watched = crate::leave::Watched::of("web");
        watched.started(None);
        watched.said_its_name("20261206-023643-123-apply".parse().unwrap());
        let _watching = crate::leave::watch(watched);

        // The person's stop, which tells every run by one counted cancel.
        let (cancel, calls, comes_back) = counted_cancel();
        let cancel = std::sync::Mutex::new(cancel);
        let stop: crate::leave::Stop = Box::new(move |_run| (cancel.lock().unwrap())());
        let stop: &'static crate::leave::Stop = Box::leak(Box::new(stop));
        let (signals, sent) = unbounded_channel();
        let leaving = tokio::spawn(crate::leave::left_on_signals_sent(sent, stop));

        let mut screen = started_by_a_person(Box::new(move || crate::leave::stop_watched_by(stop)));
        let (left, _) = shown(&mut screen, async |hands| {
            hands.shows_a_run_in_flight().await;
            hands.send(ctrl_c());
            hands.sees("sending the cancel").await;
            hands.send(ctrl_c());
            hands.sees_the_terminal_given_back().await;

            signals.send(crate::leave::interrupt()).unwrap();
            while !crate::leave::is_leaving() {
                tokio::task::yield_now().await;
            }
            assert!(!leaving.is_finished(), "it waits on the cancel");
            comes_back.send(Ok(())).unwrap();
        })
        .await;

        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        let code = tokio::time::timeout(LOOP_BUDGET, leaving)
            .await
            .expect("lusid leaves once the cancel has come back")
            .expect("the signal's task ends");
        assert_eq!(code, 6);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "no second cancel");
    }

    /// `q` is a front end that goes away, on every screen: the run goes
    /// on, and nothing is sent.
    #[tokio::test]
    async fn q_on_the_screen_of_a_run_a_person_started_leaves_the_run_and_sends_no_cancel() {
        let (cancel, calls, _comes_back) = counted_cancel();
        let mut screen = started_by_a_person(cancel);
        let (left, _) = shown(&mut screen, async |hands| {
            hands.shows_a_run_in_flight().await;
            hands.press(KeyCode::Char('q'));
        })
        .await;
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    /// Ctrl-C stops a run wherever the screen stands, as in the filter's
    /// prompt, and only a run that goes on without `lusid` and is in
    /// flight: it ends the screen of a run that ends with `lusid`, of a
    /// run that has ended, and of a run `lusid` came back to.
    #[test]
    fn ctrl_c_stops_only_a_run_in_flight_that_a_person_started_and_that_goes_on_without_lusid() {
        let lines = web_record();
        let (in_flight, last) = lines.split_at(lines.len() - 1);
        let started = || {
            let mut screen = started_by_a_person(Box::new(|| Box::pin(async { Ok(()) })));
            screen.app.can_stop = true;
            read(&mut screen, "apply web", in_flight);
            screen
        };
        let ctrl_c = |screen: &mut Screen| screen.app.handle_event(ctrl_c()).unwrap();

        let mut screen = started();
        assert!(!ctrl_c(&mut screen), "the screen stays up");
        assert!(screen.app.take_cancel(), "a cancel is to be sent");

        let mut in_the_filter = started();
        in_the_filter.app.tree.filter_editing = true;
        assert!(!ctrl_c(&mut in_the_filter));
        assert!(in_the_filter.app.take_cancel(), "in the filter's prompt");

        let mut ends_with_lusid = started();
        ends_with_lusid.of_a_run_that_ends_with_lusid();
        assert!(ctrl_c(&mut ends_with_lusid), "Ctrl-C ends that run's UI");
        assert!(!ends_with_lusid.app.take_cancel());

        let mut ended = started();
        read(&mut ended, "apply web", last);
        assert!(ctrl_c(&mut ended), "the run has ended");
        assert!(!ended.app.take_cancel());

        let mut back = came_back();
        back.app.can_stop = true;
        read(&mut back, "runs web", in_flight);
        assert!(ctrl_c(&mut back), "Ctrl-C leaves a run lusid came back to");
        assert!(!back.app.take_cancel());

        // With no way to tell the run, as on a screen no person's command
        // set up, Ctrl-C leaves.
        let mut no_way = Screen::new();
        read(&mut no_way, "apply web", in_flight);
        assert!(ctrl_c(&mut no_way));
    }

    /// A cancel that was not sent says why, and the next Ctrl-C tries
    /// again, where `q` leaves.
    #[tokio::test]
    async fn a_ctrl_c_whose_cancel_was_not_sent_shows_why_and_the_next_ctrl_c_sends_one_again() {
        let (cancel, calls, comes_back) = counted_cancel();
        let mut screen = started_by_a_person(cancel);
        let (left, _) = shown(&mut screen, async |hands| {
            hands.shows_a_run_in_flight().await;
            hands.send(ctrl_c());
            hands.sees("sending the cancel").await;
            comes_back.send(Err(AppError::NotApproved)).unwrap();
            let seen = hands.sees(CANCEL_NOT_SENT).await;
            let why = AppError::NotApproved.to_string();
            assert!(seen.text.contains(&why), "why:\n{}", seen.text);
            assert!(seen.text.contains("Ctrl-C stop the run"), "{}", seen.text);

            hands.send(ctrl_c());
            hands.sees("sending the cancel").await;
            comes_back.send(Ok(())).unwrap();
            hands.sees("told to stop").await;
            hands.press(KeyCode::Char('q'));
        })
        .await;
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_cancel_that_is_refused_shows_why_and_leaves_the_key_offered_and_one_that_is_written_says_the_run_was_told_to_stop()
     {
        let (cancel, calls, comes_back) = counted_cancel();
        let mut back = Screen::of_a_record(cancel);
        let (left, _) = shown(&mut back, async |hands| {
            hands.shows_a_run_in_flight().await;
            hands.says_yes_to_a_cancel().await;
            let cleared = hands.seen.borrow().cleared;

            comes_back.send(Err(AppError::NotApproved)).unwrap();
            let seen = hands.sees(CANCEL_NOT_SENT).await;
            let why = AppError::NotApproved.to_string();
            assert!(seen.text.contains(&why), "why:\n{}", seen.text);
            assert!(seen.text.contains("x cancel"), "the key:\n{}", seen.text);
            // What the cancel's worker wrote on the terminal is drawn
            // over: the whole screen, once.
            assert_eq!(seen.cleared, cleared + 1);

            hands.says_yes_to_a_cancel().await;
            comes_back.send(Ok(())).unwrap();
            let seen = hands.sees("told to stop").await;
            assert!(!seen.text.contains("x cancel"), "no key:\n{}", seen.text);
            assert!(!seen.text.contains(CANCEL_NOT_SENT), "{}", seen.text);
            assert_eq!(seen.cleared, cleared + 2);
            hands.press(KeyCode::Char('q'));
        })
        .await;
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one cancel to each yes");
    }

    /// The pane that says a cancel was not sent stands only while the
    /// cancel key is offered. Once the run is told to stop by another, or
    /// ends, a cancel would change nothing, and the pane goes.
    #[test]
    fn the_pane_of_a_cancel_that_was_not_sent_goes_once_no_cancel_is_offered() {
        let endings = [
            AppUpdate::RunToldToStop { by: ToldBy::Signal },
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: true }),
        ];
        for last in endings {
            let case = format!("{last:?}");
            let mut events = web_apply_begins();
            events.extend(probed("/b", None));
            events.push(last);
            let lines = stream_of(events);
            let (in_flight, rest) = lines.split_at(lines.len() - 1);
            let mut back = came_back();
            read(&mut back, "runs web", in_flight);

            press(&mut back, KeyCode::Char(CANCEL_KEY));
            press(&mut back, KeyCode::Char('y'));
            assert!(back.app.take_cancel(), "{case}");
            back.app.cancel_came_to(Err(AppError::NotApproved));
            let shown = draw_screen(&mut back.app);
            assert!(shown.contains(CANCEL_NOT_SENT), "{case}:\n{shown}");

            read(&mut back, "runs web", rest);
            assert!(!back.app.offers_cancel(), "{case}");
            let shown = draw_screen(&mut back.app);
            assert!(!shown.contains(CANCEL_NOT_SENT), "{case}:\n{shown}");
        }
    }

    #[tokio::test]
    async fn a_screen_left_while_a_cancel_is_on_its_way_returns_only_once_the_cancel_has_come_back()
    {
        let (cancel, calls, comes_back) = counted_cancel();
        let mut back = Screen::of_a_record(cancel);
        let (left, _) = shown(&mut back, async |hands| {
            hands.shows_a_run_in_flight().await;
            hands.says_yes_to_a_cancel().await;
            hands.press(KeyCode::Char('q'));

            // The terminal is the operator's again while the cancel is
            // waited on.
            hands.sees_the_terminal_given_back().await;
            assert!(
                !hands.returned.load(Ordering::SeqCst),
                "the screen returned with its cancel on its way"
            );
            comes_back.send(Ok(())).unwrap();
        })
        .await;
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// On the screen of a run `lusid` started, and on that of one it came
    /// back to, whose worker passes the line on to the run. A no is
    /// written the same way.
    #[tokio::test]
    async fn a_yes_at_a_run_s_ask_writes_one_ask_answer_line_on_the_worker_s_stdin() {
        let screens = [Screen::new(), came_back(), came_back()];
        let answers = [
            (KeyCode::Char('y'), AckAction::Apply),
            (KeyCode::Char('y'), AckAction::Apply),
            (KeyCode::Esc, AckAction::Abort),
        ];
        for (mut screen, (key, action)) in screens.into_iter().zip(answers) {
            let mut events = web_apply_begins();
            events.extend(probed("/b", Some(write_of("/b"))));
            events.push(AppUpdate::EpochReady {
                resource_epoch: 1,
                token: token_of(1),
                summary: summary_of(1),
            });
            let (left, stdin) = shown(&mut screen, async |hands| {
                hands.writes(&stream_of(events)).await;
                hands.sees("apply this epoch?").await;
                // The second press has no ask to answer.
                hands.press(key);
                hands.press(key);
                hands.press(KeyCode::Char('q'));
            })
            .await;
            assert!(matches!(left, Err(TuiError::Left)), "{left:?}");

            let answer = AskAnswer {
                token: token_of(1),
                action,
            };
            let line = serde_json::to_string(&answer).unwrap();
            assert_eq!(stdin, format!("{line}\n"));
        }
    }

    /// The password's ask that holds [`token_of`] `byte`.
    fn sudo_asks(byte: u8, after_wrong_password: bool) -> AppUpdate {
        AppUpdate::SudoAsks {
            token: token_of(byte),
            prompt: "[sudo] password for me:".into(),
            after_wrong_password,
        }
    }

    /// The line that gives `password` to the ask [`token_of`] `byte`, as
    /// it is written.
    fn password_line(byte: u8, password: &str) -> String {
        let line = SudoPassword::line(&token_of(byte), password).unwrap();
        line.as_str().to_owned()
    }

    /// A password none of whose characters a screen draws for any other
    /// reason.
    const TYPED: &str = "Ωλ§жΩλ§ж";

    /// The stream of an apply of the web plan that asks for the password
    /// as it starts, in the ask [`token_of`] `byte`, as far as that ask.
    fn web_apply_asks_for_the_password(byte: u8) -> Vec<String> {
        let mut events = run_begins(RunKind::Apply, web_selection(), web_tree(), WEB_EPOCHS);
        events.push(sudo_asks(byte, false));
        stream_of(events)
    }

    /// On `screen`: the box comes up at the password's ask, draws no
    /// character typed into it, and Enter writes one line that holds the
    /// ask's token and the password.
    async fn shows_the_box_and_writes_the_password(mut screen: Screen) {
        let (left, stdin) = shown(&mut screen, async |hands| {
            hands.writes(&web_apply_asks_for_the_password(7)).await;
            let seen = hands.sees(SUDO_BOX_TITLE).await;
            assert!(
                seen.text.contains("[sudo] password for me:"),
                "the prompt:\n{}",
                seen.text
            );
            assert!(
                seen.text.contains("awaiting the sudo password"),
                "the header:\n{}",
                seen.text
            );
            assert!(!seen.text.contains(TYPED_MARK), "no mark:\n{}", seen.text);
            assert!(!seen.text.contains(WRONG_PASSWORD), "{}", seen.text);

            hands.type_in(TYPED);
            let marks = TYPED_MARK.repeat(TYPED.chars().count());
            let seen = hands.sees(&marks).await;
            for typed in TYPED.chars() {
                assert!(
                    !seen.text.contains(typed),
                    "a character that was typed is drawn:\n{}",
                    seen.text
                );
            }

            hands.press(KeyCode::Enter);
            let seen = hands.sees_no_more(SUDO_BOX_TITLE).await;
            assert!(!seen.text.contains(TYPED_MARK), "no mark:\n{}", seen.text);
            // With the box down, `q` is the key that leaves again.
            hands.press(KeyCode::Char('q'));
        })
        .await;
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(stdin, password_line(7, TYPED), "one line");
        assert!(screen.app.kept_password.is_none(), "this screen keeps none");
        for typed in TYPED.chars() {
            assert!(!screen.app.stderr_buffer.contains(typed), "the stderr page");
        }
    }

    /// The screen of a run `lusid` started shows a box where the stream
    /// holds the password's ask. What is typed is drawn as marks alone,
    /// and Enter writes one line that holds the ask's token and the
    /// password.
    #[tokio::test]
    async fn a_screen_shows_a_box_at_the_password_s_ask_draws_no_character_typed_into_it_and_enter_writes_one_line_with_the_ask_s_token_and_the_password()
     {
        shows_the_box_and_writes_the_password(Screen::new()).await;
    }

    /// The screen of a run `lusid` came back to reads the ask from the
    /// run's record, and writes on the worker that follows the run, which
    /// passes the line on into the run's road.
    #[tokio::test]
    async fn the_screen_of_a_run_lusid_came_back_to_shows_the_box_and_writes_the_password_s_line() {
        shows_the_box_and_writes_the_password(came_back()).await;
    }

    /// While the box is up no key of a password does what it does
    /// elsewhere: `q` does not leave, `x` asks about no cancel, `?` opens
    /// no help, `y` answers nothing and `e` turns no page.
    #[tokio::test]
    async fn escape_in_the_box_writes_the_refusal_and_a_letter_that_is_a_key_elsewhere_is_typed_into_it()
     {
        for mut screen in [Screen::new(), came_back()] {
            let elsewhere = ['q', CANCEL_KEY, '?', 'y', 'e', '2', '/', 'f'];
            let (left, stdin) = shown(&mut screen, async |hands| {
                hands.writes(&web_apply_asks_for_the_password(7)).await;
                hands.sees(SUDO_BOX_TITLE).await;
                for key in elsewhere {
                    hands.press(KeyCode::Char(key));
                }
                let seen = hands.sees(&TYPED_MARK.repeat(elsewhere.len())).await;
                assert!(seen.text.contains(SUDO_BOX_TITLE), "{}", seen.text);
                assert!(!seen.text.contains("Help"), "no help:\n{}", seen.text);
                assert!(!seen.text.contains("Tell this run to stop?"), "no cancel");
                assert!(
                    !hands.returned.load(Ordering::SeqCst),
                    "a q typed in the box left the screen"
                );

                hands.press(KeyCode::Esc);
                hands.sees_no_more(SUDO_BOX_TITLE).await;
                hands.press(KeyCode::Char('q'));
            })
            .await;
            assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
            assert!(screen.app.page == UiPage::Tree, "no page was turned");
            assert!(!screen.app.tree.filter_editing, "no filter was opened");

            let refusal = AskAnswer {
                token: token_of(7),
                action: AckAction::Abort,
            };
            let line = serde_json::to_string(&refusal).unwrap();
            assert_eq!(stdin, format!("{line}\n"));
        }
    }

    /// `sudo` asks again after a wrong password, in an ask of its own
    /// token: the box comes back empty, says that the last one was wrong,
    /// and its answer holds the new token.
    #[tokio::test]
    async fn an_ask_that_follows_a_wrong_password_shows_the_box_again_with_a_line_that_says_so() {
        let mut screen = Screen::new();
        let mut events = run_begins(RunKind::Apply, web_selection(), web_tree(), WEB_EPOCHS);
        events.push(sudo_asks(7, false));
        events.push(sudo_asks(8, true));
        let lines = stream_of(events);
        let (first, again) = lines.split_at(lines.len() - 1);
        let (left, stdin) = shown(&mut screen, async |hands| {
            hands.writes(first).await;
            let seen = hands.sees(SUDO_BOX_TITLE).await;
            assert!(!seen.text.contains(WRONG_PASSWORD), "{}", seen.text);
            hands.type_in("wrong");
            hands.press(KeyCode::Enter);
            hands.sees_no_more(SUDO_BOX_TITLE).await;

            hands.writes(again).await;
            let seen = hands.sees(WRONG_PASSWORD).await;
            assert!(seen.text.contains(SUDO_BOX_TITLE), "{}", seen.text);
            assert!(!seen.text.contains(TYPED_MARK), "empty:\n{}", seen.text);
            hands.type_in(TYPED);
            hands.press(KeyCode::Enter);
            hands.sees_no_more(SUDO_BOX_TITLE).await;
            hands.press(KeyCode::Char('q'));
        })
        .await;
        assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
        assert_eq!(
            stdin,
            [password_line(7, "wrong"), password_line(8, TYPED)].concat()
        );
    }

    /// The box holds no character the run would read as no answer, and
    /// sends no line longer than a run reads: it says why, and starts
    /// empty again.
    #[test]
    fn the_box_takes_no_control_character_and_sends_no_password_too_long_for_a_line() {
        let mut screen = Screen::new();
        read(
            &mut screen,
            "apply web",
            &web_apply_asks_for_the_password(7),
        );
        for typed in ['a', '\n', '\r', '\0', '\t', 'b'] {
            assert!(!press(&mut screen, KeyCode::Char(typed)));
        }
        assert!(!press(&mut screen, KeyCode::Char('c')));
        assert!(!press(&mut screen, KeyCode::Backspace));
        assert!(!press(&mut screen, KeyCode::Enter));
        let line = screen.app.pending_password.take().expect("a line to write");
        assert_eq!(line.as_str(), password_line(7, "ab"));
        assert!(screen.app.sudo_box.is_none(), "the box is down");

        // Ctrl-C leaves while the box is up, and the help gives way to it.
        let mut screen = Screen::new();
        assert!(!press(&mut screen, KeyCode::Char('?')));
        assert!(screen.app.show_help, "the help is open");
        let asks = web_apply_asks_for_the_password(7);
        read(&mut screen, "apply web", &asks);
        assert!(!screen.app.show_help, "the keys are the box's");
        let ctrl_c = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        // Any other key held with Ctrl is dropped, and types nothing.
        let ctrl_a = Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert!(!screen.app.handle_event(ctrl_a).unwrap());
        assert!(screen.app.sudo_box.as_ref().unwrap().typed.is_empty());
        assert!(screen.app.handle_event(ctrl_c).unwrap(), "Ctrl-C leaves");

        let mut screen = Screen::new();
        read(&mut screen, "apply web", &asks);
        for _ in 0..LINE_MAX + 1 {
            assert!(!press(&mut screen, KeyCode::Char('a')));
        }
        let typed = |screen: &Screen| screen.app.sudo_box.as_ref().unwrap().typed.len();
        assert_eq!(typed(&screen), LINE_MAX, "no more than a line holds");
        assert!(!press(&mut screen, KeyCode::Enter));
        assert!(screen.app.pending_password.is_none(), "nothing is sent");
        assert_eq!(typed(&screen), 0, "the box is empty again");
        let shown = draw_screen(&mut screen.app);
        let most = format!("a line to a run holds {LINE_MAX} at most");
        assert!(shown.contains(&most), "{shown}");
    }

    /// The removal of the file `/etc/old`, which `web/old` declared, as a
    /// preview's change set holds it.
    fn removed_old() -> RemovedChange {
        let change =
            lusid_resource::ResourceChange::File(lusid_resource::file::FileChange::Remove {
                path: FilePath::new("/etc/old"),
                sudo: false,
            });
        let paths = vec!["web/old".parse().expect("a path")];
        RemovedChange::new("file:/etc/old".parse().expect("a key"), paths, change)
    }

    /// `lusid apply` on a terminal, where the preview's change set holds
    /// a `removed` change: the change set's pane names the thing, in the
    /// words of [`Found::words`], the header and the counts count it, and
    /// the screen asks. A yes starts the apply held to that change set.
    /// So it is where the removal is all there is to do, which a preview
    /// that found no atom to change would else end with no ask.
    #[tokio::test]
    async fn an_apply_on_a_terminal_whose_preview_holds_a_removed_change_shows_it_and_a_yes_starts_the_apply_held_to_it()
     {
        assert_eq!(
            Found::Removed(&removed_old()).words(),
            "would be removed, as lusid made it: removed"
        );
        for change in [None, Some(write_of("/a"))] {
            let follows = change.is_some();
            let b = AtomAnswer::new(&atom_of("/b"), follows, None);
            let change_set = web_change_set(change, b).with_removals(vec![removed_old()]);
            let digest = change_set.digest().to_string();
            let mut started = Vec::new();
            let mut screens = Vec::new();
            let run = async |mode: Mode, screen: &mut Screen| {
                if let Mode::Preview { .. } = mode {
                    read(screen, "preview web", &web_preview(&change_set));
                    worker_ends(screen);
                    screens.push(draw_screen(&mut screen.app));
                    assert!(press(screen, KeyCode::Char('y')), "a yes leaves the screen");
                } else {
                    let mut events =
                        run_begins(RunKind::Apply, web_selection(), web_tree(), WEB_EPOCHS);
                    events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
                        had_changes: true,
                    }));
                    read(screen, "apply web", &stream_of(events));
                    worker_ends(screen);
                }
                started.push(mode);
                Ok(())
            };

            preview_then_apply(web_selection(), run)
                .await
                .expect("the apply succeeded");

            let [_, apply] = &started[..] else {
                panic!("a preview, then an apply: {started:?}");
            };
            assert!(is_held_to(apply, &digest), "{apply:?}");
            let shown = &screens[0];
            for said in [
                "file:/etc/old (web/old): would be removed, as lusid made it: removed",
                "1 thing(s) lusid made would be removed",
                "would change, 1 to remove",
                "Apply this change set? · ↵/y apply  Esc abort",
            ] {
                assert!(shown.contains(said), "{said:?}:\n{shown}");
            }
        }
    }

    /// The screen of a preview whose apply would remove the file at each
    /// of `paths`: its set holds each as a thing to remove, under
    /// `unnamed`, and its change set each removal.
    fn preview_that_removes(paths: &[String], unnamed: lusid_apply_stdio::Unnamed) -> TuiApp {
        let removed: Vec<RemovedChange> = paths
            .iter()
            .map(|path| {
                let change = lusid_resource::ResourceChange::File(
                    lusid_resource::file::FileChange::Remove {
                        path: FilePath::new(path),
                        sudo: false,
                    },
                );
                let key = format!("file:{path}").parse().expect("a key");
                RemovedChange::new(key, vec!["web/old".parse().expect("a path")], change)
            })
            .collect();
        let removing = removed.iter().map(|removed| lusid_apply_stdio::UnnamedKey {
            key: removed.key.clone(),
            paths: removed.paths.clone(),
        });
        let unnamed = lusid_apply_stdio::Unnamed {
            removing: removing.collect(),
            ..unnamed
        };
        let b = AtomAnswer::new(&atom_of("/b"), false, None);
        let change_set = web_change_set(None, b).with_removals(removed);

        let mut events = preview_begins(web_selection(), web_tree(), WEB_EPOCHS);
        events.push(AppUpdate::SetHoldsUnnamed(unnamed));
        events.push(AppUpdate::ResourceStatesNodeStart { atom: key("/a") });
        events.push(AppUpdate::ResourceStatesNodeStart { atom: key("/b") });
        events.extend(preview_ends(change_set));
        app_after_run("preview web", events)
    }

    /// Eight paths, the last `/etc/{stem}-8`.
    fn eight_paths(stem: &str) -> Vec<String> {
        (1..=8).map(|n| format!("/etc/{stem}-{n}")).collect()
    }

    /// The rows inside the pane `title` of the whole screen, drawn on a
    /// terminal of `size`, and that screen.
    fn pane_at(size: (u16, u16), app: &mut TuiApp, title: &str) -> (Vec<String>, String) {
        let screen = drawn(size, app, |frame, _, app| {
            draw_ui(frame, app, Some(&Ok(())))
        });
        let top = format!("┌{title}─");
        let rows = screen.lines().skip_while(|row| !row.starts_with(&top));
        let rows = rows.skip(1).take_while(|row| !row.starts_with('└'));
        let rows = rows.map(|row| row.trim_matches(['│', ' ']).to_owned());
        (rows.collect(), screen)
    }

    /// How many of `paths` `rows` name whole, each with its item.
    fn named_in(rows: &[String], paths: &[String]) -> usize {
        let text = flat(&rows.join(" "));
        let named = |path: &&String| text.contains(&format!("file:{path} (web/old)"));
        paths.iter().filter(named).count()
    }

    /// The pane `title` at 80 by 24 names some of the eight `paths` and
    /// its last row counts the rest. At 80 by 80 it names each, and no
    /// pane counts any.
    fn counts_what_it_does_not_name(app: &mut TuiApp, title: &str, paths: &[String]) {
        let (rows, screen) = pane_at((80, 24), app, title);
        let named = named_in(&rows, paths);
        assert!((1..8).contains(&named), "{named} named:\n{screen}");
        assert_eq!(rows.last(), Some(&count_of(8 - named)), "\n{screen}");

        let (rows, screen) = pane_at((80, 80), app, title);
        assert_eq!(named_in(&rows, paths), 8, "\n{screen}");
        assert!(!screen.contains("not named here"), "{screen}");
    }

    /// The row that says `rest` removals are not named.
    fn count_of(rest: usize) -> String {
        format!("and {rest} more removal(s) not named here")
    }

    /// On a terminal of 24 rows the change set's pane has no room for
    /// eight removals, each of which a yes approves: it names as many as
    /// fit, and its last row counts the rest. Where all eight fit, it
    /// names each and counts none.
    #[test]
    fn the_change_set_s_pane_counts_the_removals_it_has_no_rows_for() {
        let paths = eight_paths("old");
        let mut app = preview_that_removes(&paths, Default::default());
        counts_what_it_does_not_name(&mut app, "change set", &paths);
    }

    /// The `set` pane does the same with the one line that names each
    /// thing an apply removes, whose names take several rows. What came
    /// of a removal stands under them all, and never above the count.
    #[test]
    fn the_set_s_pane_counts_the_removals_it_has_no_rows_for() {
        let paths = eight_paths("a-directory-with-a-long-name/a-file-with-a-long-name");
        let mut app = preview_that_removes(&paths, Default::default());
        counts_what_it_does_not_name(&mut app, SET_PANE, &paths);

        let of_the_set = app.app_view.set_holds_unnamed.as_ref().expect("the set");
        let removed = |thing: &lusid_apply_stdio::UnnamedKey| lusid_apply_stdio::Removal {
            key: thing.key.clone(),
            paths: thing.paths.clone(),
            came: lusid_apply_stdio::RemovalCame::Removed {},
        };
        app.app_view.removals = of_the_set.removing.iter().map(removed).collect();
        for height in 15..=40 {
            let (rows, screen) = pane_at((80, height), &mut app, SET_PANE);
            let named = named_in(&rows, &paths);
            if named < 8 {
                assert_eq!(rows.last(), Some(&count_of(8 - named)), "\n{screen}");
                assert!(
                    !rows.iter().any(|row| row.starts_with("removed ")),
                    "{screen}"
                );
            }
        }
    }

    /// On a terminal of 15 rows or more the count is never the row that
    /// is cut: it is there where what stands above the removals takes
    /// every row, and where the panes together are too tall for the
    /// screen, so that each gets fewer rows than it may take. A shorter
    /// terminal may leave a pane no row inside its borders.
    #[test]
    fn the_count_of_the_removals_a_pane_does_not_name_is_not_cut_on_15_rows_or_more() {
        let paths = eight_paths("old");
        let forgotten = (1..=9).map(|n| lusid_apply_stdio::UnnamedKey {
            key: format!("file:/etc/found-{n}").parse().expect("a key"),
            paths: vec!["web/found".parse().expect("a path")],
        });
        let unnamed = lusid_apply_stdio::Unnamed {
            forgotten: forgotten.collect(),
            ..Default::default()
        };
        let mut app = preview_that_removes(&paths, unnamed);
        let (rows, screen) = pane_at((80, 24), &mut app, SET_PANE);
        assert_eq!(named_in(&rows, &paths), 0, "\n{screen}");
        assert_eq!(rows.last(), Some(&count_of(8)), "\n{screen}");

        // What the run carried in as owed has a pane of its own, so the
        // panes ask for more rows than there are.
        app.app_view.owed = (1..=9)
            .map(|n| format!("web-{n}").parse().expect("a path"))
            .collect();
        for height in 15..=40 {
            for title in [SET_PANE, "change set"] {
                let (rows, screen) = pane_at((80, height), &mut app, title);
                let named = named_in(&rows, &paths);
                let counted = rows.last() == Some(&count_of(8 - named));
                assert!(named == 8 || counted, "{title}, {named}:\n{screen}");
            }
        }
    }

    /// The pane of an upgrade that stopped names each package that is
    /// not as approved on a line of its own under the difference, with
    /// the versions found and the versions approved. Where they do not
    /// all fit, it names as many as fit and counts the rest.
    #[test]
    fn a_stop_s_pane_names_each_package_of_an_upgrade_that_is_not_as_approved_with_the_versions_approved_and_found()
     {
        let step = |from: &str, to: &str| VersionStep {
            from: Some(from.to_owned()),
            to: to.to_owned(),
            left: false,
        };
        let upgrade = |packages| Unapproved {
            atom: AtomKey::new("apt-upgrade", "packages"),
            difference: Difference::OtherUpgrade {
                predicted: false,
                packages,
            },
        };
        let differences = [upgrade(vec![
            PackageDifference {
                package: "curl:amd64".to_owned(),
                approved: Some(step("8.14.1-1", "8.14.1-2")),
                found: Some(step("8.14.1-1", "8.14.1-3")),
            },
            PackageDifference {
                package: "jq:amd64".to_owned(),
                approved: None,
                found: Some(step("1.7", "1.8")),
            },
        ])];
        let stop = Stop::NotAsApproved {
            resource_epoch: 0,
            differences: &differences,
        };

        let text = stop.text(Some(1), 200, 10).to_string();

        assert_eq!(
            text,
            "epoch 1 of 1 is not as approved, and no operation of it was run:\n  \
             • apt-upgrade:packages would upgrade other than was approved\n      \
             no prediction: the machine or the plan has changed since the preview\n      \
             curl:amd64 8.14.1-1 -> 8.14.1-3 (approved: 8.14.1-1 -> 8.14.1-2)\n      \
             jq:amd64 1.7 -> 1.8 (not approved)"
        );

        // Forty packages and another atom's difference after them, in
        // a pane of ten rows: the line that names the epoch, the other
        // atom's, the upgrade's two, five packages, and the count. The
        // other atom's stands ahead of the upgrade's, so the packages
        // do not crowd it out.
        let many = (0..40).map(|n| PackageDifference {
            package: format!("p{n:02}:all"),
            approved: None,
            found: Some(step("1", "2")),
        });
        let other = unapproved("/etc/motd", Difference::WasUnknown {});
        let differences = [upgrade(many.collect()), other];
        let stop = Stop::NotAsApproved {
            resource_epoch: 0,
            differences: &differences,
        };
        let text = stop.text(Some(1), 200, 10).to_string();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[1],
            "  • file:/etc/motd would change, which the preview could not know"
        );
        assert_eq!(text.matches("(not approved)").count(), 5, "{text}");
        assert!(text.contains("p04:all 1 -> 2 (not approved)"), "{text}");
        assert!(text.ends_with("  and 35 more"), "{text}");
    }

    /// An apply held to a change set that stopped at its removals says
    /// so, and names no epoch: the removals are ahead of the first.
    #[test]
    fn a_stop_at_the_removals_names_each_difference_and_no_epoch() {
        let differences = [
            unapproved("/etc/old", Difference::Removal {}),
            unapproved("/etc/older", Difference::NoRemoval {}),
        ];
        let stop = Stop::NotAsApproved {
            resource_epoch: 0,
            differences: &differences,
        };
        let text = stop.text(Some(2), 200, 10).to_string();
        for said in [
            "what the run would remove is not as approved, and nothing was removed:",
            "file:/etc/old would be removed, where no removal was approved",
            "file:/etc/older would not be removed, where its removal was approved",
        ] {
            assert!(text.contains(said), "{said:?}:\n{text}");
        }
        assert!(!text.contains("epoch"), "{text}");
    }

    /// A stand-in for the two workers of [`preview_then_apply`], each
    /// shown by [`show_on`]: a preview of the web plan that finds one
    /// change, then its apply. Each asks for the password as it starts
    /// where its entry of `asks` holds a token's byte, and the apply asks
    /// again after a wrong one where `apply_asks_again` holds one.
    /// `script` plays the operator at one run's password, and is called
    /// with whether the run is the preview and with the lines the worker
    /// has still to write once the operator has answered. Returns what
    /// each screen wrote on its worker's stdin.
    async fn previewed_then_applied<Script>(
        asks: [Option<u8>; 2],
        apply_asks_again: Option<u8>,
        script: Script,
    ) -> Vec<String>
    where
        Script: AsyncFn(&mut Hands, bool),
    {
        let b = AtomAnswer::new(&atom_of("/b"), true, None);
        let change_set = web_change_set(Some(write_of("/a")), b);
        let mut written = Vec::new();
        let run = async |mode: Mode, screen: &mut Screen| {
            // Each run's stand-in terminal has keys of its own.
            screen.keys = None;
            let previews = matches!(mode, Mode::Preview { .. });
            let (kind, ask) = match previews {
                true => (RunKind::Preview, asks[0]),
                false => (RunKind::Apply, asks[1]),
            };
            let mut events = run_begins(kind, web_selection(), web_tree(), WEB_EPOCHS);
            events.extend(ask.map(|byte| sudo_asks(byte, false)));
            if !previews {
                events.extend(apply_asks_again.map(|byte| sudo_asks(byte, true)));
            }
            let asked = events.len() + 1;
            if previews {
                events.push(AppUpdate::ResourceStatesNodeStart { atom: key("/a") });
                events.push(AppUpdate::ResourceStatesNodeStart { atom: key("/b") });
                events.extend(preview_ends(change_set.clone()));
            } else {
                events.extend(probed("/a", None));
                events.extend(probed("/b", None));
                events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
                    had_changes: false,
                }));
            }
            let lines = stream_of(events);
            let (asking, rest) = lines.split_at(asked);
            let (left, stdin) = shown(screen, async |hands| {
                hands.writes(asking).await;
                script(hands, previews).await;
                // A run goes on only once its ask is answered.
                hands.sees_no_more(SUDO_BOX_TITLE).await;
                hands.writes(rest).await;
                hands.stream_ends();
                hands.worker_ends(Ok(()));
                if previews {
                    hands.sees("Apply this change set?").await;
                    hands.press(KeyCode::Char('y'));
                } else {
                    hands.sees("no changes").await;
                    hands.press(KeyCode::Char('q'));
                }
            })
            .await;
            written.push(stdin);
            left.map_err(AppError::Tui)
        };
        preview_then_apply(web_selection(), run)
            .await
            .expect("the apply succeeded");
        written
    }

    /// One typing serves a preview and its apply: the apply's screen
    /// answers the apply's ask itself, with what was typed in the
    /// preview's box. The apply's stdin holds that one line, and no second
    /// box was up.
    #[tokio::test]
    async fn apply_on_a_terminal_answers_the_apply_s_ask_for_the_password_with_what_was_typed_at_the_preview_s_and_shows_no_second_box()
     {
        let written = previewed_then_applied([Some(7), Some(9)], None, async |hands, previews| {
            if previews {
                let seen = hands.sees(SUDO_BOX_TITLE).await;
                assert!(
                    seen.text.contains("once more for the apply"),
                    "the box says what is kept:\n{}",
                    seen.text
                );
                hands.type_in(TYPED);
                hands.press(KeyCode::Enter);
            }
        })
        .await;
        assert_eq!(written, [password_line(7, TYPED), password_line(9, TYPED),]);
    }

    /// A preview with no privileged probe asks nothing, so nothing is
    /// kept, and the box comes up at the apply's ask, after the yes.
    #[tokio::test]
    async fn apply_on_a_terminal_shows_the_box_at_the_apply_s_ask_where_the_preview_asked_nothing()
    {
        let written = previewed_then_applied([None, Some(9)], None, async |hands, previews| {
            if !previews {
                let seen = hands.sees(SUDO_BOX_TITLE).await;
                assert!(
                    !seen.text.contains("once more for the apply"),
                    "nothing is kept past this run:\n{}",
                    seen.text
                );
                hands.type_in(TYPED);
                hands.press(KeyCode::Enter);
            }
        })
        .await;
        assert_eq!(written, [String::new(), password_line(9, TYPED),]);
    }

    /// Where what was typed at the preview is wrong for the apply, the
    /// apply's next ask is the operator's: the box comes up and says so,
    /// and the kept password answers no second ask.
    #[tokio::test]
    async fn apply_on_a_terminal_shows_the_box_where_the_password_kept_from_the_preview_is_wrong_for_the_apply()
     {
        let asks = [Some(7), Some(9)];
        let written = previewed_then_applied(asks, Some(10), async |hands, previews| {
            if previews {
                hands.sees(SUDO_BOX_TITLE).await;
                hands.type_in("stale");
            } else {
                hands.sees(WRONG_PASSWORD).await;
                hands.type_in(TYPED);
            }
            hands.press(KeyCode::Enter);
        })
        .await;
        assert_eq!(
            written,
            [
                password_line(7, "stale"),
                [password_line(9, "stale"), password_line(10, TYPED)].concat(),
            ]
        );
    }

    /// The stream of a run of [`web_apply_begins`] as far as its ask
    /// about epoch 1, which holds [`token_of`] 1.
    fn web_asks() -> Vec<String> {
        let mut events = web_apply_begins();
        events.extend(probed("/b", Some(write_of("/b"))));
        events.push(AppUpdate::EpochReady {
            resource_epoch: 1,
            token: token_of(1),
            summary: summary_of(1),
        });
        stream_of(events)
    }

    /// A screen that shows an ask writes its run nothing until the
    /// operator answers, however long that is, on the screen of a run
    /// `lusid` started and on that of one it came back to: the clock is
    /// set minutes on and the loop made to turn, and the one line the
    /// worker's stdin holds at the end is the yes.
    #[tokio::test]
    async fn a_front_end_sends_nothing_between_a_question_and_its_answer() {
        for mut screen in [Screen::new(), came_back()] {
            let (left, stdin) = shown(&mut screen, async |hands| {
                hands.writes(&web_asks()).await;
                hands.sees("apply this epoch?").await;
                for minute in 1..=9 {
                    hands.advance_to(Duration::from_secs(60 * minute));
                    hands
                        .sees(&format!("gives up in {}m 00s", 10 - minute))
                        .await;
                    hands.turns_the_loop().await;
                }
                hands.press(KeyCode::Char('y'));
                hands.sees_no_more("apply this epoch?").await;
                hands.press(KeyCode::Char('q'));
            })
            .await;
            assert!(matches!(left, Err(TuiError::Left)), "{left:?}");
            let yes = AskAnswer {
                token: token_of(1),
                action: AckAction::Apply,
            };
            let yes = serde_json::to_string(&yes).unwrap();
            assert_eq!(stdin, format!("{yes}\n"));
        }
    }

    /// The screen shows the time an ask has left beside it, an epoch's
    /// and the password's alike: ten minutes from when the ask's line was
    /// written, counted down as the screen's clock goes, and nothing once
    /// they have passed but that it gives up now. A screen that comes to
    /// the ask four minutes after it was written shows the six that are
    /// left. The line goes with the ask.
    #[tokio::test]
    async fn the_screen_shows_the_time_a_question_has_left() {
        let password_s = {
            let mut events = run_begins(RunKind::Apply, web_selection(), web_tree(), WEB_EPOCHS);
            events.push(sudo_asks(7, false));
            stream_of(events)
        };
        for (lines, ask) in [
            (web_asks(), "apply this epoch?"),
            (password_s, SUDO_BOX_TITLE),
        ] {
            let mut screen = Screen::new();
            let (left, _) = shown(&mut screen, async |hands| {
                hands.writes(&lines).await;
                let seen = hands.sees("gives up in 10m 00s").await;
                assert!(seen.text.contains(ask), "{}", seen.text);
                hands.advance_to(Duration::from_secs(1));
                hands.sees("gives up in 9m 59s").await;
                hands.advance_to(ASK_LIMIT - Duration::from_millis(1));
                hands.sees("gives up in 0m 01s").await;
                hands.advance_to(ASK_LIMIT * 2);
                hands.sees("gives up in 0m 00s").await;
                hands.stream_ends();
                hands.sees_no_more("gives up in").await;
                hands.press(KeyCode::Char('q'));
            })
            .await;
            left.expect_err("the stream had no final event");

            let mut back = came_back();
            shown(&mut back, async |hands| {
                hands.advance_to(Duration::from_secs(240));
                hands.writes(&lines).await;
                let seen = hands.sees("gives up in 6m 00s").await;
                assert!(seen.text.contains(ask), "{}", seen.text);
                // A `q` would be typed into the password's box.
                hands.stream_ends();
                hands.sees_no_more("gives up in").await;
                hands.press(KeyCode::Char('q'));
            })
            .await
            .0
            .expect_err("the stream had no final event");
        }
    }

    /// A screen that shows no ask shows no time: before any ask, once the
    /// ask it read is answered, and for an ask folded with no line of the
    /// stream, whose time is unknown.
    #[test]
    fn a_screen_that_shows_no_ask_of_the_stream_shows_no_time_left() {
        let mut app = TuiApp::new("test".into());
        app.now = Some(stream_written());
        assert_eq!(app.ask_left(), None, "no ask is shown");

        let mut folded = TuiApp::new("test".into());
        folded.now = Some(stream_written());
        folded.pending_epoch = Some((1, token_of(1), summary_of(1)));
        assert_eq!(folded.ask_left(), None, "no line of the stream held it");

        for line in web_asks() {
            app.read_line(&line).unwrap();
        }
        assert_eq!(app.ask_left(), Some(ASK_LIMIT));

        app.handle_event(key_event(KeyCode::Char('y'))).unwrap();
        assert!(app.pending_answer.is_some());
        assert_eq!(app.ask_left(), None, "answered");
    }

    /// A front end of one build answers no run of another: the screen
    /// refuses the stream at its first line, before it shows the ask the
    /// stream goes on to hold, so it writes no line a worker of that
    /// version would misread.
    #[tokio::test]
    async fn a_screen_over_a_stream_of_another_version_writes_nothing_on_its_stdin() {
        for other in [STREAM_VERSION - 1, STREAM_VERSION + 1] {
            let mut lines = web_asks();
            lines[0] = version_line(other);
            let mut screen = Screen::new();
            let (left, stdin) = shown(&mut screen, async |hands| {
                hands.writes(&lines).await;
            })
            .await;
            assert!(
                matches!(
                    left,
                    Err(TuiError::Stream(StreamError::UnknownVersion { read, .. })) if read == other
                ),
                "{left:?}"
            );
            assert_eq!(stdin, "");
        }
    }

    /// A stdin that takes no write, as that of a worker that has closed
    /// it.
    struct Closed;

    impl AsyncWrite for Closed {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            _: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            std::task::Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// An answer that cannot be written is the screen's error: the
    /// operator said yes, and the run was not told.
    #[tokio::test]
    async fn an_answer_the_screen_cannot_write_is_its_error() {
        let mut screen = Screen::new();
        let left = shown_writing_on(Closed, &mut screen, async |hands| {
            hands.writes(&web_asks()).await;
            hands.sees("apply this epoch?").await;
            hands.press(KeyCode::Char('y'));
        })
        .await;
        assert!(matches!(left, Err(TuiError::WriteAck(_))), "{left:?}");
    }

    /// The session to a run's machine is cut at the run's ask, and closes
    /// with no word of the worker's end, as one the client gives up does.
    /// The run may have written its final event to its record meanwhile,
    /// with nothing of it come through. At no draw from the stream's end on
    /// does the screen say that the run goes on or that it failed, and the
    /// ask goes with the stream.
    #[tokio::test]
    async fn a_session_that_closes_with_no_word_of_the_worker_s_end_has_the_screen_say_neither_that_the_run_goes_on_nor_that_it_failed()
     {
        let mut events = web_apply_begins();
        events.extend(probed("/b", Some(write_of("/b"))));
        events.push(AppUpdate::EpochReady {
            resource_epoch: 1,
            token: token_of(1),
            summary: summary_of(1),
        });
        let mut screen = Screen::new();
        let mut drawn = Vec::new();
        let (left, stdin) = shown(&mut screen, async |hands| {
            hands.writes(&stream_of(events)).await;
            hands.sees("apply this epoch?").await;
            hands.stream_ends();
            drawn.push(hands.sees(STREAM_ENDED).await.text);
            hands.worker_ends(Err(WorkerFailure::NoStatus.into()));
            drawn.push(hands.sees(SESSION_CLOSED).await.text);
            // Neither key answers an ask that went.
            hands.press(KeyCode::Char('y'));
            hands.press(KeyCode::Char('q'));
        })
        .await;

        assert!(
            matches!(left, Err(TuiError::Worker(WorkerFailure::NoStatus))),
            "{left:?}"
        );
        assert_eq!(stdin, "", "no answer");
        let [ended, closed] = &drawn[..] else {
            panic!("two draws: {drawn:?}");
        };
        assert!(!ended.contains("failed"), "{ended}");
        assert!(!ended.contains("apply this epoch?"), "{ended}");
        assert!(closed.contains("not known here"), "{closed}");
        assert!(!closed.contains("goes on"), "{closed}");
        assert!(!closed.contains("failed"), "{closed}");
    }

    #[tokio::test]
    async fn a_read_that_was_refused_leaves_the_screen_with_the_worker_s_failure_and_no_key_pressed()
     {
        let mut back = came_back();
        let (left, _) = shown(&mut back, async |hands| {
            hands.stream_ends();
            hands.worker_ends(Err(WorkerFailure::Exited { code: 1 }.into()));
        })
        .await;
        let failure = match left {
            Err(TuiError::Worker(failure)) => failure,
            left => panic!("{left:?}"),
        };
        assert!(matches!(failure, WorkerFailure::Exited { code: 1 }));
    }

    /// A run canceled between a change and the handler the change fires
    /// leaves the handler owed, and the screen of its record names the
    /// handler so, read from the fold alone. The screen its live run ended
    /// on does too.
    #[tokio::test]
    async fn the_screen_of_a_record_whose_run_stopped_between_a_change_and_its_handler_names_the_handler_as_owed()
     {
        let ending = canceled_before_the_second_epoch();
        let lines = stream_of(web_stopped_before_its_handler(Some(ending)));
        for mut screen in [came_back(), Screen::new()] {
            let (_, _) = shown(&mut screen, async |hands| {
                hands.writes(&lines).await;
                hands.stream_ends();
                hands.worker_ends(Ok(()));
                let seen = hands.sees(LEFT_OWED).await;
                assert!(seen.text.contains("aborted at epoch 2"), "{}", seen.text);
                assert!(
                    seen.text
                        .contains("the run leaves the on_change of these items owed:"),
                    "{}",
                    seen.text
                );
                assert!(seen.text.contains("  • web"), "{}", seen.text);
                hands.press(KeyCode::Char('q'));
            })
            .await;
            let owed: Vec<String> = screen
                .app
                .app_view
                .owed
                .iter()
                .map(|item| item.to_string())
                .collect();
            assert_eq!(owed, ["web"]);
        }
    }

    /// A stream that ended with no final event fails the run `lusid`
    /// started, whose worker exited 0, and is no failed read of a run it
    /// came back to. Neither is said before the worker is seen to end.
    #[tokio::test]
    async fn a_screen_left_after_its_worker_ended_comes_to_what_the_worker_and_the_stream_s_end_say()
     {
        for (mut screen, says, did_not_end) in [
            (Screen::new(), "failed: ", false),
            (came_back(), plain::NOT_ENDED_LINE, true),
        ] {
            let (left, _) = shown(&mut screen, async |hands| {
                hands.shows_a_run_in_flight().await;
                hands.stream_ends();
                let ended = hands.sees(STREAM_ENDED).await;
                assert!(!ended.text.contains(says), "{}", ended.text);
                hands.worker_ends(Ok(()));
                hands.sees(says).await;
                hands.sees("q quit").await;
                hands.press(KeyCode::Char('q'));
            })
            .await;
            match left {
                Ok(()) => assert!(did_not_end, "the stream holds no final event"),
                Err(TuiError::Stream(StreamError::NoFinalEvent)) => assert!(!did_not_end),
                Err(error) => panic!("{error:?}"),
            }
        }
    }

    /// A page whose content has not come waits for it while the run goes
    /// on. Once the stream ended with no final event and the worker was
    /// seen to end, the page says why it will not come: a run `lusid` came
    /// back to did not end, and one it started failed.
    #[test]
    fn a_page_whose_content_has_not_come_waits_while_the_run_goes_on_and_then_says_why_it_will_not()
    {
        const WAITING: &str = "Waiting for resources tree...";
        let failed = StreamError::NoFinalEvent.to_string();
        let lines = stream_of(Vec::new());

        for mut screen in [Screen::new(), came_back()] {
            read(&mut screen, "apply web", &lines);
            let shown = draw_screen(&mut screen.app);
            assert!(shown.contains(WAITING), "in flight:\n{shown}");
            assert!(!shown.contains(&failed), "in flight:\n{shown}");
        }

        for (mut screen, title, says, never) in [
            (
                Screen::new(),
                "┌failed",
                failed.as_str(),
                plain::NOT_ENDED_LINE,
            ),
            (
                came_back(),
                "┌did not end",
                plain::NOT_ENDED_LINE,
                failed.as_str(),
            ),
        ] {
            read(&mut screen, "apply web", &lines);
            let _ = screen.app.end_stream();
            screen.app.child_exited = true;
            let shown = draw_screen(&mut screen.app);
            assert!(!shown.contains(WAITING), "{title}:\n{shown}");
            assert!(shown.contains(title), "{title}:\n{shown}");
            assert!(shown.contains(says), "{title}:\n{shown}");
            assert!(!shown.contains(never), "{title}:\n{shown}");
        }
    }

    /// A `lusid` that started a run reads it through the worker that
    /// follows the run's record, and answers on the stdin of the run's own
    /// worker (`followed_through_its_record`). The run's own worker writes
    /// the two lines that name the run and no more, so the ask the screen
    /// shows came from the reading worker.
    #[tokio::test]
    async fn a_lusid_on_a_terminal_answers_an_ask_of_the_run_it_started_on_the_stdin_of_the_run_s_own_worker_and_the_run_goes_on()
     {
        use crate::reach::Worker;
        use crate::worker::WorkerEnd;

        let mut events = web_apply_begins();
        events.extend(probed("/b", Some(write_of("/b"))));
        events.push(AppUpdate::EpochReady {
            resource_epoch: 1,
            token: token_of(1),
            summary: summary_of(1),
        });
        // The lines as far as the ask: the version, then each event.
        let asked = events.len() + 1;
        events.push(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true,
        }));
        let lines = stream_of(events);

        let (answers, answered) = tokio::io::duplex(1024);
        let (ends, ended) = oneshot::channel::<()>();
        let named = format!("{}\n{}\n", lines[0], lines[1]);
        let run = Worker {
            stdin: Box::pin(answers),
            stdout: Box::pin(io::Cursor::new(named.into_bytes())),
            stderr: Box::pin(tokio::io::empty()),
            ended: Box::pin(async move {
                let _ = ended.await;
                Ok(WorkerEnd::Channel(Some(0)))
            }),
            process: None,
        };
        let (mut record, followed) = tokio::io::duplex(1 << 20);
        let watched = crate::leave::Watched::of("web");
        let follow = async |_: &lusid_apply_stdio::RunName| {
            Ok(Worker {
                stdin: Box::pin(tokio::io::sink()),
                stdout: Box::pin(followed),
                stderr: Box::pin(tokio::io::empty()),
                ended: Box::pin(async { Ok(WorkerEnd::Channel(Some(0))) }),
                process: None,
            })
        };
        let worker = crate::followed_through_its_record(run, &watched, follow).await;
        let Worker {
            stdin,
            stdout,
            stderr,
            ended,
            ..
        } = worker.expect("the reading worker starts");
        assert!(watched.named().is_some(), "the run said its name");
        let wait = Box::pin(async move {
            WorkerFailure::from_end(ended.await?)?;
            Ok::<_, TuiError>(())
        });

        let (keys, read) = unbounded_channel();
        let (seen, mut sees) = watch::channel(Seen::default());
        let backend = Watched {
            inner: TestBackend::new(160, 50),
            seen,
        };
        let terminal = Box::new(ratatui::Terminal::new(backend).unwrap());
        let mut screen = Screen::new();
        let show = show_on(
            move || terminal,
            move || read,
            &mut screen,
            stdin,
            stdout,
            stderr,
            wait,
        );
        let script = async {
            let mut shows = async |text: &str| {
                let shown = sees.wait_for(|seen| seen.text.contains(text)).await;
                shown.map(|_| ()).expect("the screen is up");
            };
            for line in &lines[..asked] {
                record
                    .write_all(format!("{line}\n").as_bytes())
                    .await
                    .unwrap();
            }
            shows("apply this epoch?").await;
            keys.send(key_event(KeyCode::Char('y'))).unwrap();
            let mut answered = BufReader::new(answered);
            let mut answer = String::new();
            answered.read_line(&mut answer).await.unwrap();

            // The run goes on to its end, which the reading worker writes.
            let last = format!("{}\n", lines[asked]);
            record.write_all(last.as_bytes()).await.unwrap();
            drop(record);
            ends.send(()).unwrap();
            shows("q quit").await;
            keys.send(key_event(KeyCode::Char('q'))).unwrap();
            answer
        };
        let both = async { tokio::join!(show, script) };
        let (left, answer) = tokio::time::timeout(LOOP_BUDGET, both)
            .await
            .expect("the screen is left, and the script ends");

        assert!(left.is_ok(), "{left:?}");
        let yes = AskAnswer {
            token: token_of(1),
            action: AckAction::Apply,
        };
        assert_eq!(
            answer,
            format!("{}\n", serde_json::to_string(&yes).unwrap())
        );
    }
}
