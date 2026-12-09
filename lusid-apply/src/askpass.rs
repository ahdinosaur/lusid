//! The worker as the helper `sudo` asks for a password, and how a run
//! authenticates to `sudo` through it.
//!
//! Every command the worker wraps in `sudo` is `sudo -A`, with the
//! worker's own binary named as `SUDO_ASKPASS`, by the link the system
//! keeps to a running process's program ([`helper`]), and
//! [`ASKPASS_MARK`](lusid_cmd::ASKPASS_MARK) set beside it
//! (`lusid_cmd::Command::sudo`). `sudo` runs the helper only where it wants
//! a password, with the prompt as its one argument and the environment
//! `sudo` itself was started with, and reads the password from the
//! helper's stdout (`sudo(8)`, `-A`). So the worker's binary is two
//! programs, and the mark says which: with it, `sudo` asks.
//!
//! **The helper asks the run through the `sudo` that started it.** `sudo`
//! starts its helper with its own stdin and stderr, so the two are pipes
//! the run holds, and nothing else can reach either. Where the mark says
//! the password is on its stdin ([`ASKPASS_ON_STDIN`]), the helper writes
//! one line on stderr that says `sudo` asks ([`ASKS`]), reads one line
//! from its stdin and prints it for `sudo`. Where its stdin ends with no
//! line, it prints nothing and exits 1. So the password is on no command
//! line, in no environment and in no file, and the one process that can
//! ask a run for it is a `sudo` that run started.
//!
//! **A run authenticates once, as it starts** ([`Authenticating`]): it
//! starts `sudo -A true` with that mark, and reads its stderr. `sudo` that
//! wants no password runs `true` and no helper, and the run has asked
//! nobody. `sudo` that wants one runs the helper, the run asks its front
//! end, and writes the answer on the stdin. Where the password is wrong,
//! `sudo` runs the helper again, as often as its `passwd_tries` allows,
//! three times unless the machine's sudoers says otherwise: each helper
//! reads one line of the one stdin, so the run asks again for each, and
//! holds no number for how often `sudo` may. `sudo` keeps what it granted
//! for the process that started it, which has no terminal: seen with sudo
//! 1.9.16p2, a second `sudo -A` of the same parent runs no helper, and one
//! started by a child of that parent does. The command is `true` and not
//! `sudo -v`: `-v` asks wherever one rule of the user asks, as the rule of
//! Debian's `sudo` group does beside a `NOPASSWD` rule that grants
//! everything.
//!
//! **A run that was asked holds the password `sudo` took until it ends**
//! ([`HeldPassword`]), and answers the helper of each later `sudo` from
//! memory. What `sudo` granted runs out: after `timestamp_timeout`, 15
//! minutes as Debian builds it and 5 as Arch does, counted from the last
//! `sudo` of the one parent, so a command that runs longer leaves the
//! next `sudo` asking. And a `sudo` that a program of the run starts
//! itself, as `paru` does, has another parent and asks at once. Each was
//! run, with sudo 1.9.16p2 and 1.9.17p2. So every later `sudo` has the
//! mark [`ASKPASS_OF_THE_RUN`] and the place the run answers at, a socket
//! with no file, whose name is made up for the run. Its helper connects,
//! and the run writes the password there, once for each `sudo`: a `sudo`
//! whose helper asks a second time did not take it, and is given nothing.
//! The run asks nobody again.
//!
//! **A run that holds no password** gives every other `sudo` the mark
//! [`ASKPASS_NOTHING`](lusid_cmd::ASKPASS_NOTHING): one whose `sudo` asked
//! nothing as it started, and any run once it has ended. There the helper
//! answers nothing: it writes no password, says so on stderr and exits 1.
//! It reads no stdin and no terminal, and never waits. `sudo` then runs
//! nothing, runs the helper no second time, writes `sudo: no password was
//! provided` and `sudo: a password is required`, and exits with 1. An
//! empty line would read as a wrong password, which `sudo` asks for three
//! times and logs as three failed attempts.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::{
    SocketAddr, UnixListener as StdUnixListener, UnixStream as StdUnixStream,
};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, PoisonError};

use nix::sys::resource::{Resource, getrlimit, setrlimit};
use secrecy::zeroize::Zeroizing;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{ChildStderr, ChildStdin};
use tracing::{debug, info, warn};

use lusid_apply_stdio::LINE_MAX;
use lusid_cmd::{
    ASKPASS_MARK, ASKPASS_OF_THE_RUN, ASKPASS_ON_STDIN, Command, CommandError, CommandOutput,
};

/// What the helper's line on stderr opens with, where it asks the run for
/// the password. `sudo`'s prompt follows, to the line's end.
const ASKS: &str = "lusid-apply: sudo asks: ";

/// The worker cannot reach its own binary, so it has no helper to name to
/// `sudo`.
#[derive(Debug, Error)]
#[error(
    "the worker cannot reach its own binary at `{path}`, which it names to `sudo` as the helper `sudo` asks for a password: {source}",
    path = path.display()
)]
pub struct NoHelperError {
    path: PathBuf,
    #[source]
    source: std::io::Error,
}

/// Name this binary to every `sudo` the process starts from here on.
/// Refused where the link to it is not there, as on a machine with no
/// `/proc`.
pub fn name_helper() -> Result<(), NoHelperError> {
    let path = helper(std::process::id());
    reach(&path)?;
    lusid_cmd::sudo_asks_through(path);
    Ok(())
}

/// The binary of the running process `pid`, as the system links to it.
///
/// Not the path the binary was started from, which `current_exe` gives:
/// a later start renames a newer worker over that path while this run is
/// in flight, and `sudo` would then run another version's helper, or none.
/// The link leads to the program this process runs for as long as it
/// lives, whatever its path holds by then (`proc_pid_exe(5)`).
pub(crate) fn helper(pid: u32) -> PathBuf {
    PathBuf::from(format!("/proc/{pid}/exe"))
}

fn reach(path: &Path) -> Result<(), NoHelperError> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(()),
        Err(source) => Err(NoHelperError {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Whether `sudo` started this process as its helper, and then the code
/// to exit with once this returns: `main` asks before it reads a single
/// argument, and a helper is no run.
///
/// `mark` is the value of [`ASKPASS_MARK`] in the environment, and `args`
/// the arguments after the program's name. With no mark this is a worker.
/// With it and one argument, the prompt, this is the helper. With it and
/// anything else, something other than `sudo` started the process with the
/// mark set: that is refused by name, so that no argument is read as a
/// flag of a run the mark says is none.
///
/// The helper takes the password from its stdin where the mark is
/// [`ASKPASS_ON_STDIN`], asks the run that holds one where the mark opens
/// with [`ASKPASS_OF_THE_RUN`], and answers nothing under any other.
pub fn asked_by_sudo(mark: Option<OsString>, args: &[OsString]) -> Option<i32> {
    let mark = mark?;
    // A stderr that has gone changes no exit: `eprintln!` would panic.
    let mut stderr = std::io::stderr().lock();
    let [prompt] = args else {
        let _ = writeln!(
            stderr,
            "lusid-apply: `{ASKPASS_MARK}` is set, which says `sudo` started this as its askpass helper, and `sudo` hands a helper its prompt as the one argument: {} were given. Take `{ASKPASS_MARK}` out of the environment to start a worker.",
            args.len()
        );
        return Some(2);
    };
    let prompt = prompt.to_string_lossy();
    if let Some(place) = mark
        .to_str()
        .and_then(|mark| mark.strip_prefix(ASKPASS_OF_THE_RUN))
    {
        let (given, why) = match ask_the_run(place) {
            Ok(run) => (
                hand_over(run, std::io::stdout().lock()),
                "it wrote no password".to_owned(),
            ),
            Err(error) => (1, format!("it could not be reached: {error}")),
        };
        if given != 0 {
            let _ = writeln!(
                stderr,
                "lusid-apply: sudo asked for a password, and the run of lusid that started it gave none: {why}. A run gives the password it holds once to each sudo, and none once it has ended (sudo's prompt: `{}`)",
                prompt.trim_end()
            );
        }
        return Some(given);
    }
    if mark != ASKPASS_ON_STDIN {
        let _ = writeln!(
            stderr,
            "lusid-apply: sudo asked for a password, and a run of lusid has none to give (sudo's prompt: `{}`)",
            prompt.trim_end()
        );
        return Some(1);
    }
    // One line, whatever the prompt holds: the run reads this by the line.
    let _ = writeln!(stderr, "{ASKS}{}", one_line(&prompt));
    let _ = stderr.flush();
    drop(stderr);
    // The descriptor itself, and not the process's buffered stdin, which
    // would read past the line and keep what it read.
    let Ok(stdin) = std::io::stdin().as_fd().try_clone_to_owned() else {
        return Some(1);
    };
    Some(hand_over(
        std::fs::File::from(stdin),
        std::io::stdout().lock(),
    ))
}

/// `text` with each line end as a space, and none at its end.
fn one_line(text: &str) -> String {
    text.trim_end().replace(['\n', '\r'], " ")
}

/// Read the password from `from`, one line, and write it for `sudo` on
/// `to`. Returns the helper's exit code: 0 once the line is written, and 1,
/// with nothing written, where `from` ends with no whole line: the run
/// gives no password, and an empty line would read as a wrong one.
///
/// A byte at a time from a reader that keeps nothing, so that this process
/// reads no byte past the line, and at most [`LINE_MAX`] bytes: a longer line is no password
/// a run was given.
fn hand_over(mut from: impl Read, mut to: impl Write) -> i32 {
    let mut line = Zeroizing::new(Vec::with_capacity(LINE_MAX));
    let mut byte = Zeroizing::new([0]);
    while line.len() < LINE_MAX {
        match from.read(byte.as_mut_slice()) {
            Ok(1) => line.push(byte[0]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(_) | Err(_) => return 1,
        }
        if byte[0] == b'\n' {
            return match to.write_all(&line).and_then(|()| to.flush()) {
                Ok(()) => 0,
                Err(_) => 1,
            };
        }
    }
    1
}

/// Connect to the run that answers at `place`, as the helper of a `sudo`
/// that run started. The run writes one line there, the password, or
/// closes with none.
fn ask_the_run(place: &str) -> std::io::Result<StdUnixStream> {
    StdUnixStream::connect_addr(&nameless(place)?)
}

/// The address of the socket named `place` that has no file, which Linux
/// alone has (`unix(7)`, "abstract").
#[cfg(target_os = "linux")]
fn nameless(place: &str) -> std::io::Result<SocketAddr> {
    use std::os::linux::net::SocketAddrExt;

    SocketAddr::from_abstract_name(place)
}

/// No other system has such a socket, and no worker runs on one: a run
/// there that `sudo` asks for a password is refused by name.
#[cfg(not(target_os = "linux"))]
fn nameless(_place: &str) -> std::io::Result<SocketAddr> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "a socket with a name and no file is Linux's alone",
    ))
}

/// The run cannot hold the password it was given for its later `sudo`s.
#[derive(Debug, Error)]
pub enum HoldError {
    /// The limit that keeps the worker's memory out of a core dump could
    /// not be set.
    #[error(
        "the worker could not set its core dump limit to 0, which keeps the password out of a core dump: {0}"
    )]
    NoCoreLimit(#[source] nix::Error),

    /// The system gave no randomness to name the place the helper asks
    /// the run at.
    #[error(
        "the worker could not name the socket at which sudo's helper asks it for the password: {0}"
    )]
    NoName(#[source] getrandom::Error),

    /// The place the helper asks the run at could not be made.
    #[error(
        "the worker could not make the socket at which sudo's helper asks it for the password: {0}"
    )]
    NoPlace(#[source] std::io::Error),
}

/// Keep the worker's memory out of a core dump from here on: its soft
/// limit on a core's size becomes 0. A run calls it before it asks for a
/// password, so before one is in its memory.
///
/// The limit is inherited, so a command the run starts after this leaves
/// no core either, unless it raises its own limit again, which the hard
/// limit, left as it was, allows.
pub(crate) fn no_core_dump() -> Result<(), HoldError> {
    let (_, hard) = getrlimit(Resource::RLIMIT_CORE).map_err(HoldError::NoCoreLimit)?;
    setrlimit(Resource::RLIMIT_CORE, 0, hard).map_err(HoldError::NoCoreLimit)
}

/// The password `sudo` took as the run started, held until the run ends,
/// and given to the helper of each later `sudo` of the run that asks.
///
/// **Where a helper asks**: a socket with a name and no file (`unix(7)`,
/// "abstract"), named with what the system's randomness gives, which goes
/// when the worker's process does. The name is no secret: the run answers
/// a peer only where the system says it runs as the worker's own user.
///
/// **Who is answered**: each `sudo` once. The `sudo` is the parent of the
/// process that connects, which the system names, and is known by its
/// process id and when it started. `sudo` runs its helper a second time
/// only where it did not take the password, so the second helper of one
/// `sudo` is given nothing, and `sudo` fails by its own words.
///
/// **Its end**: dropping this is the end of the hold. The password is
/// taken out and zeroed there, the place is closed, and every `sudo`
/// started after is told there is nothing to give. So it lives exactly as
/// long as the value does: `run` holds it over the run's effects, and
/// every way out of those drops it.
pub(crate) struct HeldPassword {
    password: Arc<Mutex<Option<Zeroizing<String>>>>,
    place: String,
    answering: tokio::task::JoinHandle<()>,
}

impl HeldPassword {
    /// Hold `password`, and answer the helpers of the `sudo`s this process
    /// starts from here on.
    ///
    /// It holds a copy of its own, so that the end of the hold zeroes it
    /// whatever else holds the text, as the run's redactor does.
    pub(crate) fn hold(password: &str) -> Result<Self, HoldError> {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(HoldError::NoName)?;
        let random: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let place = format!("lusid-apply-{}-{random}", std::process::id());
        let listener = listen_at(&place).map_err(HoldError::NoPlace)?;
        let password = Arc::new(Mutex::new(Some(Zeroizing::new(password.to_owned()))));
        let answering = tokio::spawn(answer(listener, Arc::clone(&password)));
        lusid_cmd::sudo_s_helper_asks_the_run_at(Some(place.clone()));
        Ok(Self {
            password,
            place,
            answering,
        })
    }

    /// Where a helper asks, as [`ASKPASS_OF_THE_RUN`] is followed by.
    #[cfg(test)]
    fn place(&self) -> &str {
        &self.place
    }
}

impl Drop for HeldPassword {
    fn drop(&mut self) {
        lusid_cmd::sudo_s_helper_asks_the_run_at(None);
        // Taken out here, and zeroed as it is dropped: the task that
        // answers may live a moment past its abort, and gives nothing.
        self.password
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.answering.abort();
        debug!(place = %self.place, "the run holds the sudo password no longer");
    }
}

fn listen_at(place: &str) -> std::io::Result<UnixListener> {
    let listener = StdUnixListener::bind_addr(&nameless(place)?)?;
    listener.set_nonblocking(true)?;
    UnixListener::from_std(listener)
}

/// How long the run waits before it takes the next helper, after the
/// system refused it one.
const ACCEPT_AGAIN: std::time::Duration = std::time::Duration::from_millis(100);

/// Answer each helper that connects to `listener` for as long as
/// `password` holds one, as [`HeldPassword`] says.
async fn answer(listener: UnixListener, password: Arc<Mutex<Option<Zeroizing<String>>>>) {
    let mut answered = HashSet::new();
    loop {
        let mut helper = match listener.accept().await {
            Ok((helper, _)) => helper,
            // One helper is lost, and its `sudo` fails by its own words.
            // The wait keeps an error that stays from spinning.
            Err(error) => {
                warn!(%error, "the run could not take a helper of sudo's that asked it for the password");
                tokio::time::sleep(ACCEPT_AGAIN).await;
                continue;
            }
        };
        let Some(sudo) = sudo_of(&helper) else {
            debug!(
                "a peer that is no helper of this user's sudo asked for the password: given nothing"
            );
            continue;
        };
        if !answered.insert(sudo) {
            warn!(
                sudo = sudo.pid,
                "sudo asks again for the password the run holds, so it did not take it: given nothing"
            );
            continue;
        }
        let line = {
            let held = password.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(held) = held.as_ref() else { return };
            let mut line = Zeroizing::new(Vec::with_capacity(held.len() + 1));
            line.extend_from_slice(held.as_bytes());
            line.push(b'\n');
            line
        };
        info!(
            sudo = sudo.pid,
            "sudo asks for a password after the run's start: given the one the run holds"
        );
        let _ = helper.write_all(&line).await;
        let _ = helper.shutdown().await;
    }
}

/// A `sudo` that runs a helper: its process id, and when it started in
/// the system's clock ticks, which tells it from a later process of the
/// same id. `None` where the system does not show another user's
/// process, as under `hidepid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Sudo {
    pid: i32,
    started: Option<u64>,
}

/// The `sudo` whose helper `helper` is: the parent of the process at the
/// other end. `None` for a peer of another user, and where the system
/// does not say who the peer is.
fn sudo_of(helper: &UnixStream) -> Option<Sudo> {
    let peer = helper.peer_cred().ok()?;
    if peer.uid() != nix::unistd::Uid::effective().as_raw() {
        return None;
    }
    let pid = stat_field(&stat_of(peer.pid()?)?, PPID)?.parse().ok()?;
    let started = stat_of(pid).and_then(|stat| stat_field(&stat, STARTTIME)?.parse().ok());
    Some(Sudo { pid, started })
}

fn stat_of(pid: i32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()
}

/// The fields of `/proc/<pid>/stat` read here, numbered as
/// `proc_pid_stat(5)` numbers them.
const PPID: usize = 4;
const STARTTIME: usize = 22;

/// Field `number` of a process's `stat`, for a field after the second:
/// the second is the program's name in brackets, which may hold a space
/// or a bracket, so the fields are counted from its last bracket.
fn stat_field(stat: &str, number: usize) -> Option<&str> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name
        .split_ascii_whitespace()
        .nth(number.checked_sub(3)?)
}

/// What a run that authenticates reads next of its `sudo`.
#[derive(Debug)]
pub(crate) enum Step {
    /// `sudo` wants a password: its helper asks the run, with `sudo`'s
    /// prompt. It comes again where `sudo` asks again, which it does after
    /// a password it did not take: `sudo` says nothing to its helper, so a
    /// second helper of the one `sudo` is how a run tells that the
    /// password it handed over was wrong.
    Asks { prompt: String },

    /// `sudo` has ended. `granted` is whether it ran the command, and
    /// `said` is what it wrote on stderr, less the helper's own lines.
    Ended { granted: bool, said: String },
}

/// The most of what `sudo` wrote on stderr that an error holds.
const SAID_MAX: usize = 8 * 1024;

/// The one `sudo` a run authenticates with, in flight: `sudo -A true`,
/// whose helper takes the password from the stdin the run holds.
///
/// The run reads it with [`next`](Self::next) to its end, and at each
/// [`Step::Asks`] either [`gives`](Self::give) a password or
/// [`gives nothing`](Self::give_nothing). The stdin stays open after a
/// password, for the helper `sudo` runs where that one was wrong, and is
/// closed by giving nothing, so a helper `sudo` runs after that is given
/// nothing either.
pub(crate) struct Authenticating {
    stdin: Option<ChildStdin>,
    stderr: ChildStderr,
    status: std::pin::Pin<Box<dyn Future<Output = Result<ExitStatus, CommandError>> + Send>>,
    /// What was read of stderr and is not yet a whole line.
    pending: Vec<u8>,
    said: String,
}

impl Authenticating {
    /// Start the `sudo`.
    pub(crate) async fn start() -> Result<Self, CommandError> {
        let CommandOutput {
            id: _,
            stdout,
            stderr,
            stdin,
            status,
        } = Command::new("true")
            .sudo_given_its_password()
            .output()
            .await?;
        // `true` prints nothing. Whatever comes is read, so that nothing
        // waits on the pipe, and kept nowhere.
        tokio::spawn(async move {
            let mut stdout = stdout;
            let _ = tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await;
        });
        Ok(Self {
            stdin: Some(stdin),
            stderr,
            status,
            pending: Vec::new(),
            said: String::new(),
        })
    }

    /// Whether the run can still answer: it has not given nothing, and
    /// `sudo` has not ended.
    pub(crate) fn can_be_answered(&self) -> bool {
        self.stdin.is_some()
    }

    /// Read on until `sudo` asks or has ended.
    pub(crate) async fn next(&mut self) -> Result<Step, CommandError> {
        loop {
            while let Some(line) = self.take_line() {
                match line.strip_prefix(ASKS) {
                    Some(prompt) => {
                        return Ok(Step::Asks {
                            prompt: prompt.to_owned(),
                        });
                    }
                    None => self.say(&line),
                }
            }
            let mut chunk = [0; 1024];
            let read = self
                .stderr
                .read(&mut chunk)
                .await
                .map_err(CommandError::ReadStderr)?;
            if read == 0 {
                let rest = String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned();
                self.say(&rest);
                // Nothing more is asked, so nothing more is given.
                self.stdin = None;
                let status = (&mut self.status).await?;
                return Ok(Step::Ended {
                    granted: status.success(),
                    said: std::mem::take(&mut self.said).trim_end().to_owned(),
                });
            }
            self.pending.extend_from_slice(&chunk[..read]);
        }
    }

    /// The next whole line of stderr, without its line end. A line that
    /// grows past [`LINE_MAX`] with no end is taken as it stands.
    fn take_line(&mut self) -> Option<String> {
        let end = match self.pending.iter().position(|byte| *byte == b'\n') {
            Some(newline) => newline + 1,
            None if self.pending.len() >= LINE_MAX => self.pending.len(),
            None => return None,
        };
        let line: Vec<u8> = self.pending.drain(..end).collect();
        Some(String::from_utf8_lossy(&line).trim_end().to_owned())
    }

    /// Keep `line` as a word of `sudo`'s own, as far as [`SAID_MAX`].
    fn say(&mut self, line: &str) {
        let room = SAID_MAX.saturating_sub(self.said.len());
        if line.is_empty() || room == 0 {
            return;
        }
        let mut end = line.len().min(room);
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        self.said.push_str(&line[..end]);
        self.said.push('\n');
    }

    /// Hand `password` to the helper that asked, as one line, which is
    /// all that helper reads. The stdin stays open: `sudo` runs a helper
    /// again where this password is wrong, and that one reads the line the
    /// run gives next. So `password` holds no line end, which the run's
    /// listener holds: what came after one would answer the next helper,
    /// whose ask nobody has answered. It holds no carriage return and no
    /// NUL either, at which `sudo` would cut it. The line is zeroed once
    /// it is written. A write that fails is a `sudo` that has gone, which its
    /// end says.
    pub(crate) async fn give(&mut self, password: &str) {
        debug_assert!(
            !password.contains(['\n', '\r', '\0']),
            "a password `sudo` would take a part of was not refused as it was read"
        );
        let Some(stdin) = self.stdin.as_mut() else {
            return;
        };
        let mut line = Zeroizing::new(Vec::with_capacity(password.len() + 1));
        line.extend_from_slice(password.as_bytes());
        line.push(b'\n');
        let _ = stdin.write_all(&line).await;
        let _ = stdin.flush().await;
    }

    /// Give the helper that asked no password: close the stdin, which the
    /// helper reads as nothing to give. `sudo` then ends by itself, having
    /// run nothing.
    pub(crate) fn give_nothing(&mut self) {
        self.stdin = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_is_the_link_to_the_running_worker_s_binary_and_one_that_is_not_there_is_refused_by_its_path()
     {
        let own = helper(std::process::id());
        assert_eq!(
            std::fs::canonicalize(&own).expect("the link is there"),
            std::fs::canonicalize(std::env::current_exe().expect("this program's path"))
                .expect("this program is there")
        );
        reach(&own).expect("this process is running");

        let error = reach(Path::new("/lusid-test-no-such-dir/exe")).expect_err("nothing is there");
        assert!(
            error.to_string().contains("/lusid-test-no-such-dir/exe"),
            "{error}"
        );
    }

    /// Ask the run at `place` as a helper does: what it would print for
    /// `sudo`, and its exit code.
    async fn asked_at(place: &str) -> (String, i32) {
        let place = place.to_owned();
        let asked = tokio::task::spawn_blocking(move || {
            let mut printed = Vec::new();
            let code = match ask_the_run(&place) {
                Ok(run) => hand_over(run, &mut printed),
                Err(_) => 1,
            };
            (String::from_utf8(printed).expect("UTF-8"), code)
        });
        tokio::time::timeout(std::time::Duration::from_secs(30), asked)
            .await
            .expect("the run answers or closes at once")
            .expect("the helper's part ran")
    }

    fn zeroes_as_it_is_dropped<T: secrecy::zeroize::ZeroizeOnDrop>(_: &T) {}

    /// Every helper here is this test's own process, so each is a helper
    /// of one `sudo`: this process's parent.
    #[tokio::test]
    async fn the_password_a_run_holds_is_given_once_to_each_sudo_and_to_none_once_the_hold_is_dropped_which_takes_it_out_through_its_zeroizing_type()
     {
        let held = HeldPassword::hold("hunter2").expect("hold it");
        assert_eq!(asked_at(held.place()).await, ("hunter2\n".to_owned(), 0));
        // The same `sudo` asks again: it did not take the password.
        assert_eq!(asked_at(held.place()).await, (String::new(), 1));

        // The hold's end takes the password out of what the answering
        // task shares, and it is zeroed as that drops it.
        let password = Arc::clone(&held.password);
        zeroes_as_it_is_dropped(password.lock().unwrap().as_ref().expect("held"));
        let place = held.place().to_owned();
        drop(held);
        assert!(password.lock().unwrap().is_none());
        assert_eq!(asked_at(&place).await, (String::new(), 1));

        // A second hold answers that `sudo` anew, at a place of its own.
        let held = HeldPassword::hold("hunter3").expect("hold it");
        assert_ne!(held.place(), place);
        assert_eq!(asked_at(held.place()).await, ("hunter3\n".to_owned(), 0));

        // A hold that ended before any `sudo` asked gives that `sudo`
        // nothing either: nothing is there to reach.
        let held = HeldPassword::hold("hunter4").expect("hold it");
        let place = held.place().to_owned();
        drop(held);
        assert_eq!(asked_at(&place).await, (String::new(), 1));
    }

    #[test]
    fn a_worker_that_may_come_to_hold_a_password_leaves_no_core_and_keeps_its_hard_limit() {
        let (_, hard) = getrlimit(Resource::RLIMIT_CORE).expect("read the limit");
        no_core_dump().expect("set the limit");
        assert_eq!(
            getrlimit(Resource::RLIMIT_CORE).expect("read the limit"),
            (0, hard)
        );
    }

    #[test]
    fn a_field_of_a_process_s_stat_is_counted_from_the_last_bracket_of_its_name() {
        let stat =
            "4242 (a) b (c) S 17 4242 4242 0 -1 4194560 1 2 3 4 5 6 7 8 20 0 1 0 987654 10 11";
        assert_eq!(stat_field(stat, PPID), Some("17"));
        assert_eq!(stat_field(stat, STARTTIME), Some("987654"));
        assert_eq!(stat_field(stat, 2), None);
        assert_eq!(stat_field("no brackets", PPID), None);
        // This process's own, as the system gives it.
        let own = stat_of(std::process::id() as i32).expect("this process runs");
        assert_eq!(
            stat_field(&own, PPID),
            Some(std::os::unix::process::parent_id().to_string().as_str())
        );
    }
}
