//! lusid's own log, and what becomes of a line of it while the terminal UI
//! holds the terminal.
//!
//! The log writes on stderr, which on a terminal is the terminal the screen
//! draws on. A line written there while a screen is up lands wherever the
//! cursor is, over the screen. So while a screen is up the log holds its
//! lines ([`hold`]), and writes them once the terminal is given back, in
//! the order they were logged. Before and after a screen, and in every mode
//! that draws none, each line is written as it is logged.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tracing::{Level, Metadata};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, fmt};

/// How many bytes of lines a screen holds. Past it the oldest line below
/// `error` goes, or where every line held is at `error`, the oldest of
/// those, and the log says how many went once the terminal is given back.
/// So a line at `error` goes only where those alone pass the bound. The
/// error that ends `lusid` is logged once the terminal is given back, and
/// is never held.
pub(crate) const HELD_MAX: usize = 1 << 20;

/// Install the log, which writes to stderr: stdout is the terminal UI's,
/// or under `--json` the worker's stream and nothing else.
///
/// A line stderr does not take is dropped, with no word of it. The
/// builder's default reports a failed write through `eprintln!`, which
/// panics where stderr is gone, as after a terminal has closed: `lusid`
/// would then end with a panic's code, and never with its own
/// (tracing-subscriber 0.3.23, `SubscriberBuilder::default` in
/// `src/fmt/mod.rs` and `on_event` in `src/fmt/fmt_layer.rs`).
pub fn install(level: &str) {
    subscriber(level, Log::new(io::stderr())).init();
}

/// The log at `level`, written through `log`.
pub(crate) fn subscriber(
    level: &str,
    log: Log,
) -> impl tracing::Subscriber + Send + Sync + 'static {
    let filter = EnvFilter::try_new(level).unwrap_or_else(|_| EnvFilter::new("info"));
    fmt()
        .log_internal_errors(false)
        .with_writer(log)
        .with_env_filter(filter)
        .with_target(true)
        .with_level(true)
        .with_ansi(true)
        .finish()
}

/// Hold the lines of `lusid`'s log until the [`Holding`] is dropped, which
/// writes them. The log is the one this thread writes to: in `lusid` the
/// one [`install`] made, which every thread writes to. Nothing is held
/// where that log is no [`Log`], as in a test that installs none.
pub(crate) fn hold() -> Option<Holding> {
    tracing::dispatcher::get_default(|dispatch| dispatch.downcast_ref::<Log>().map(Log::hold))
}

/// Write what the log holds, and hold no more: for a `lusid` that ends
/// with a screen up, once it has given the terminal back.
pub(crate) fn give_back() {
    tracing::dispatcher::get_default(|dispatch| {
        if let Some(log) = dispatch.downcast_ref::<Log>() {
            log.give_back();
        }
    });
}

/// Where the log's lines are written: its sink, or while a screen is up,
/// held for it.
#[derive(Clone)]
pub(crate) struct Log {
    state: Arc<Mutex<State>>,
}

struct State {
    /// Stderr, or a test's stand-in for it.
    sink: Box<dyn Write + Send>,

    /// Whether a screen is up, so that a line is held.
    holding: bool,

    /// The lines held, oldest first.
    held: VecDeque<Held>,

    /// The bytes of the held lines, which [`HELD_MAX`] bounds.
    held_bytes: usize,

    /// How many held lines went to keep [`HELD_MAX`].
    dropped: usize,
}

struct Held {
    bytes: Vec<u8>,
    error: bool,
}

impl Log {
    pub(crate) fn new(sink: impl Write + Send + 'static) -> Self {
        let state = State {
            sink: Box::new(sink),
            holding: false,
            held: VecDeque::new(),
            held_bytes: 0,
            dropped: 0,
        };
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    // A thread that panicked while it held the lock leaves the state as
    // it was between two whole writes, which is sound to go on with.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hold(&self) -> Holding {
        let mut state = self.lock();
        debug_assert!(!state.holding, "one screen holds the terminal at a time");
        state.holding = true;
        Holding { log: self.clone() }
    }

    fn give_back(&self) {
        let mut state = self.lock();
        state.holding = false;
        let held = mem::take(&mut state.held);
        let dropped = mem::take(&mut state.dropped);
        state.held_bytes = 0;
        // Nothing can be said of a write to a stderr that is gone.
        if dropped > 0 {
            let _ = writeln!(
                state.sink,
                "lusid: {dropped} line(s) of its log, written while the terminal UI was up, were dropped: it holds {HELD_MAX} bytes of them at most"
            );
        }
        for line in held {
            let _ = state.sink.write_all(&line.bytes);
        }
        let _ = state.sink.flush();
    }
}

impl State {
    fn hold(&mut self, bytes: &[u8], error: bool) {
        self.held_bytes += bytes.len();
        self.held.push_back(Held {
            bytes: bytes.to_vec(),
            error,
        });
        while self.held_bytes > HELD_MAX {
            let oldest = self.held.iter().position(|line| !line.error).unwrap_or(0);
            let Some(line) = self.held.remove(oldest) else {
                break;
            };
            self.held_bytes -= line.bytes.len();
            self.dropped += 1;
        }
    }
}

/// While it lives, the log holds its lines. Dropped, it writes them.
pub(crate) struct Holding {
    log: Log,
}

impl Drop for Holding {
    fn drop(&mut self) {
        self.log.give_back();
    }
}

/// The writer of one line of the log.
pub(crate) struct Line<'a> {
    log: &'a Log,
    error: bool,
}

impl Write for Line<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.write_all(bytes).map(|()| bytes.len())
    }

    // One lock for the whole line, so no line of another thread is
    // written inside it.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut state = self.log.lock();
        if state.holding {
            state.hold(bytes, self.error);
            Ok(())
        } else {
            state.sink.write_all(bytes)
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut state = self.log.lock();
        if state.holding {
            Ok(())
        } else {
            state.sink.flush()
        }
    }
}

impl<'a> MakeWriter<'a> for Log {
    type Writer = Line<'a>;

    fn make_writer(&'a self) -> Line<'a> {
        Line {
            log: self,
            error: false,
        }
    }

    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Line<'a> {
        Line {
            log: self,
            error: *meta.level() == Level::ERROR,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sink a test reads back.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Sink {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn log_at_info(sink: &Sink) -> tracing::subscriber::DefaultGuard {
        tracing::subscriber::set_default(subscriber("info", Log::new(sink.clone())))
    }

    /// How a signal's exit writes what a screen still up holds.
    #[test]
    fn give_back_writes_what_is_held_while_the_holding_still_lives() {
        let sink = Sink::default();
        let _log = log_at_info(&sink);
        let held = hold().expect("the log is lusid's");
        tracing::info!("held line");
        give_back();
        assert!(sink.text().contains("held line"), "{}", sink.text());
        tracing::info!("not held");
        assert!(sink.text().contains("not held"), "{}", sink.text());
        drop(held);
        assert_eq!(sink.text().lines().count(), 2, "{}", sink.text());
    }

    /// The oldest lines below `error` go to keep the bound, and a line at
    /// `error` stays however many came after it.
    #[test]
    fn past_the_bound_the_oldest_lines_below_error_go_said_in_a_line_and_one_at_error_is_kept() {
        let sink = Sink::default();
        let _log = log_at_info(&sink);
        let padding = "x".repeat(1000);
        let held = hold().expect("the log is lusid's");
        tracing::info!("line 0 {padding}");
        tracing::error!("why it failed");
        // Each line is over 1000 bytes, so this is past the bound.
        let lines = HELD_MAX / 1000 + 100;
        for at in 1..=lines {
            tracing::info!("line {at} {padding}");
        }
        drop(held);

        let text = sink.text();
        let written: Vec<&str> = text.lines().collect();
        assert!(written[0].starts_with("lusid: "), "{}", written[0]);
        assert!(written[1].contains("why it failed"), "{}", written[1]);
        assert!(!text.contains("line 0 "), "the oldest went");
        assert!(
            text.contains(&format!("line {lines} ")),
            "the newest stayed"
        );
        let kept = written.len() - 2;
        let went = lines + 1 - kept;
        assert!(
            written[0].contains(&format!("{went} line(s)")),
            "{}",
            written[0]
        );
        let line_bytes = |line: &&str| line.len() + 1;
        let kept_bytes: usize = written[1..].iter().map(line_bytes).sum();
        let longest = written[1..].iter().map(line_bytes).max().unwrap();
        assert!(kept_bytes <= HELD_MAX, "{kept_bytes}");
        assert!(
            kept_bytes + longest > HELD_MAX,
            "more went than the bound asks: {kept_bytes}"
        );
    }

    /// Lines at `error` alone are bounded too: the oldest of them go.
    #[test]
    fn lines_at_error_alone_past_the_bound_go_oldest_first() {
        let sink = Sink::default();
        let _log = log_at_info(&sink);
        let padding = "x".repeat(1000);
        let held = hold().expect("the log is lusid's");
        let lines = HELD_MAX / 1000 + 100;
        for at in 0..lines {
            tracing::error!("error {at} {padding}");
        }
        drop(held);

        let text = sink.text();
        let written: Vec<&str> = text.lines().collect();
        assert!(written[0].starts_with("lusid: "), "{}", written[0]);
        assert!(!text.contains("error 0 "), "the oldest went");
        assert!(
            text.contains(&format!("error {} ", lines - 1)),
            "the newest stayed"
        );
        let kept_bytes: usize = written[1..].iter().map(|line| line.len() + 1).sum();
        assert!(kept_bytes <= HELD_MAX, "{kept_bytes}");
    }
}
