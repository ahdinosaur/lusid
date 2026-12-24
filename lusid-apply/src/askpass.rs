//! The worker as the helper `sudo` asks for a password, and how a run
//! authenticates to `sudo` through it.
//!
//! Every command the worker wraps in `sudo` is `sudo -A`, with the
//! worker's own binary named as `SUDO_ASKPASS` ([`helper`]: on Linux by
//! the link the system keeps to a running process's program, on macOS by
//! the path it was started from), and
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
//! made for the run: on Linux one with a name and no file, on macOS a
//! file in a directory of the run's user alone ([`Listening`]). Its
//! helper connects, and the run writes the password there, once for each
//! `sudo`: a `sudo` whose helper asks a second time did not take it, and
//! is given nothing. The run asks nobody again.
//!
//! **What differs by system** is four things, each a function with a case
//! for each system, built and tested on every system where its calls are
//! there: the road's FIFO (`make_fifo` in `answers.rs`), the helper's path
//! ([`helper_on`]), the socket ([`Listening::on`], [`address_on`]) and who
//! a peer is ([`process_on`]). [`OsKind::BUILT_FOR`] picks the case.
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

#[cfg(unix)]
use std::collections::HashSet;
use std::ffi::OsString;
#[cfg(unix)]
use std::io::Read;
use std::io::Write;
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
#[cfg(unix)]
use std::os::unix::net::{
    SocketAddr, UnixListener as StdUnixListener, UnixStream as StdUnixStream,
};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
#[cfg(unix)]
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use nix::fcntl::{AtFlags, OFlag};
#[cfg(unix)]
use nix::sys::resource::{Resource, getrlimit, setrlimit};
#[cfg(unix)]
use nix::sys::stat::fstatat;
#[cfg(unix)]
use nix::unistd::{UnlinkatFlags, unlinkat};
use secrecy::zeroize::Zeroizing;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{ChildStderr, ChildStdin};
#[cfg(unix)]
use tracing::{debug, info, warn};

use lusid_apply_stdio::LINE_MAX;
use lusid_cmd::{ASKPASS_MARK, Command, CommandError, CommandOutput};
#[cfg(unix)]
use lusid_cmd::{ASKPASS_OF_THE_RUN, ASKPASS_ON_STDIN};
use lusid_system::{NoWindowsCase, OsKind};

/// What the helper's line on stderr opens with, where it asks the run for
/// the password. `sudo`'s prompt follows, to the line's end.
const ASKS: &str = "lusid-apply: sudo asks: ";

/// The worker cannot name its own binary to `sudo`, so it has no helper.
#[derive(Debug, Error)]
pub enum NoHelperError {
    /// What the system gives as the worker's binary is not there, as the
    /// link is not on a Linux machine with no `/proc`. Mount `/proc`, or
    /// on macOS start the worker again from a path that is still there.
    #[error(
        "the worker cannot reach its own binary at `{path}`, which it names to `sudo` as the helper `sudo` asks for a password: {source}",
        path = path.display()
    )]
    Unreached {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The system does not say what path the worker was started from.
    /// The message holds the system's own reason. Start the worker again.
    #[error(
        "the worker cannot learn the path it was started from, which it names to `sudo` as the helper `sudo` asks for a password: {0}"
    )]
    NoPath(#[source] std::io::Error),

    /// The worker was built for Windows, where lusid starts no `sudo` and
    /// so names no helper to one.
    #[error("lusid has no Windows case of the helper a worker names to `sudo`")]
    NotOnWindows,
}

/// Name this binary to every `sudo` the process starts from here on.
/// Refused where the binary cannot be named or is not there, as on a
/// Linux machine with no `/proc`. A worker built for a system with no
/// `sudo` names none, and is refused nothing.
pub fn name_helper() -> Result<(), NoHelperError> {
    if starts_sudo(OsKind::BUILT_FOR) {
        lusid_cmd::sudo_asks_through(helper()?);
    }
    Ok(())
}

/// Whether a worker built for `os` starts a `sudo`, and so names its
/// helper to one and authenticates its run to one. On Windows it starts
/// none: a run there applies what the rights it was started with allow.
pub(crate) fn starts_sudo(os: OsKind) -> bool {
    match os {
        OsKind::Linux | OsKind::Macos => true,
        OsKind::Windows => false,
    }
}

/// This worker's own binary, as a start of it under `sudo` names it: the
/// helper `sudo` asks, and the starts that keep a set and say a set's
/// secrets as root.
pub(crate) fn helper() -> Result<PathBuf, NoHelperError> {
    helper_on(OsKind::BUILT_FOR)
}

/// The binary of this process, as a worker built for `os` names it, held
/// to be there.
fn helper_on(os: OsKind) -> Result<PathBuf, NoHelperError> {
    let path = match os {
        OsKind::Linux => linked(std::process::id()),
        OsKind::Macos => started_from().map_err(NoHelperError::NoPath)?,
        OsKind::Windows => return Err(NoHelperError::NotOnWindows),
    };
    reach(&path)?;
    Ok(path)
}

/// Linux's case: the binary of the running process `pid`, as the system
/// links to it.
///
/// Not the path the binary was started from: a later start renames a
/// newer worker over that path while this run is in flight, and `sudo`
/// would then run another version's helper, or none. The link leads to
/// the program this process runs for as long as it lives, whatever its
/// path holds by then (`proc_pid_exe(5)`).
fn linked(pid: u32) -> PathBuf {
    PathBuf::from(format!("/proc/{pid}/exe"))
}

/// macOS's case: the path this process was started from, made whole
/// against the directory the process is in, which a worker never leaves
/// before it names its helper.
///
/// macOS keeps no link to a running program that outlasts its path, so
/// what Linux's case holds is held here by where `lusid` puts a worker
/// (`lusid/src/embedded.rs`): the path names lusid's version, and each
/// start of that version renames the same worker over it. A `sudo`
/// started after such a rename runs that same worker as its helper. Two
/// builds of one version number, as from a working tree, are the gap:
/// there the helper is the newer build's.
fn started_from() -> std::io::Result<PathBuf> {
    std::path::absolute(std::env::current_exe()?)
}

fn reach(path: &Path) -> Result<(), NoHelperError> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(()),
        Err(source) => Err(NoHelperError::Unreached {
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
#[cfg(unix)]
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
        let (given, why) = match ask_the_run(OsKind::BUILT_FOR, place) {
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
#[cfg(unix)]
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
#[cfg(unix)]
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
#[cfg(unix)]
fn ask_the_run(os: OsKind, place: &str) -> std::io::Result<StdUnixStream> {
    StdUnixStream::connect_addr(&address_on(os, place)?)
}

/// The address of the socket a run of a worker built for `os` answers at,
/// from the `place` its mark names: a name with no file on Linux, and the
/// socket's path on macOS. A worker built for Windows answers at none,
/// and is refused by name.
#[cfg(unix)]
fn address_on(os: OsKind, place: &str) -> std::io::Result<SocketAddr> {
    match os {
        OsKind::Linux => nameless(place),
        OsKind::Macos => SocketAddr::from_pathname(place),
        OsKind::Windows => Err(no_place_on_windows()),
    }
}

/// The refusal of a place a helper asks its run at, for a worker built
/// for Windows: lusid starts no `sudo` there.
#[cfg(unix)]
fn no_place_on_windows() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "lusid has no Windows case of the place a helper of `sudo` asks its run at",
    )
}

/// The address of the socket named `place` that has no file, which Linux
/// alone has (`unix(7)`, "abstract").
#[cfg(target_os = "linux")]
fn nameless(place: &str) -> std::io::Result<SocketAddr> {
    use std::os::linux::net::SocketAddrExt;

    SocketAddr::from_abstract_name(place)
}

/// No other system has such a socket, and no worker built for one takes
/// Linux's case.
#[cfg(all(unix, not(target_os = "linux")))]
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
    #[cfg(unix)]
    NoCoreLimit(#[source] nix::Error),

    #[error(transparent)]
    NoWindowsCase(#[from] NoWindowsCase),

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
#[cfg(unix)]
pub(crate) fn no_core_dump() -> Result<(), HoldError> {
    let (_, hard) = getrlimit(Resource::RLIMIT_CORE).map_err(HoldError::NoCoreLimit)?;
    setrlimit(Resource::RLIMIT_CORE, 0, hard).map_err(HoldError::NoCoreLimit)
}

/// Windows's case: lusid starts no `sudo` there, so nothing starts the
/// worker as its helper. A mark that is set all the same is refused, by
/// name.
#[cfg(windows)]
pub fn asked_by_sudo(mark: Option<OsString>, _args: &[OsString]) -> Option<i32> {
    mark?;
    let refused = NoWindowsCase {
        piece: "a helper of `sudo`",
    };
    let _ = writeln!(
        std::io::stderr().lock(),
        "lusid-apply: `{ASKPASS_MARK}` is set, which says `sudo` started this as its askpass helper: {refused}. Take `{ASKPASS_MARK}` out of the environment to start a worker."
    );
    Some(2)
}

/// Windows's case: refused, by name.
#[cfg(windows)]
pub(crate) fn no_core_dump() -> Result<(), HoldError> {
    Err(NoWindowsCase {
        piece: "a password kept out of a core dump",
    }
    .into())
}

/// Windows's case of a password held for `sudo`: lusid holds none there.
/// The one way to hold one refuses by name, so no value of this is ever
/// made.
#[cfg(windows)]
pub(crate) enum HeldPassword {}

#[cfg(windows)]
impl HeldPassword {
    /// Refused, by name.
    pub(crate) fn hold(_password: &str) -> Result<Self, HoldError> {
        Err(NoWindowsCase {
            piece: "a password held for `sudo`",
        }
        .into())
    }
}

/// A run ends its hold by dropping it, on every system, so this type
/// drops as the others do. None is ever made here to drop.
#[cfg(windows)]
impl Drop for HeldPassword {
    fn drop(&mut self) {
        match *self {}
    }
}

/// The password `sudo` took as the run started, held until the run ends,
/// and given to the helper of each later `sudo` of the run that asks.
///
/// **Where a helper asks**: a socket made for the run and named with what
/// the system's randomness gives ([`Listening`]), of which nothing is
/// left once the hold ends. The place is no secret: the run answers a
/// peer only where the system says it runs as the worker's own user.
///
/// **Who is answered**: each `sudo` once. The `sudo` is the parent of the
/// process that connects, which the system names, and is known by its
/// process id and when it started. `sudo` runs its helper a second time
/// only where it did not take the password, so the second helper of one
/// `sudo` is given nothing, and `sudo` fails by its own words.
///
/// **Its end**: dropping this is the end of the hold. The password is
/// taken out and zeroed there, the place is closed and what it had on
/// disk removed, and every `sudo` started after is told there is nothing
/// to give. So it lives exactly as long as the value does: `run` holds it
/// over the run's effects, and every way out of those drops it.
#[cfg(unix)]
pub(crate) struct HeldPassword {
    password: Arc<Mutex<Option<Zeroizing<String>>>>,
    place: Place,
    answering: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl HeldPassword {
    /// Hold `password`, and answer the helpers of the `sudo`s this process
    /// starts from here on.
    ///
    /// It holds a copy of its own, so that the end of the hold zeroes it
    /// whatever else holds the text, as the run's redactor does.
    pub(crate) fn hold(password: &str) -> Result<Self, HoldError> {
        Self::hold_on(OsKind::BUILT_FOR, &std::env::temp_dir(), password, PS_LIMIT)
    }

    /// As [`HeldPassword::hold`], at the place a worker built for `os`
    /// answers at, with `temp` the directory for temporary files, and
    /// `ps_limit` how long a `ps` may take to say who a helper is.
    fn hold_on(
        os: OsKind,
        temp: &Path,
        password: &str,
        ps_limit: Duration,
    ) -> Result<Self, HoldError> {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(HoldError::NoName)?;
        let random: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let Listening { listener, place } =
            Listening::on(os, temp, &random).map_err(HoldError::NoPlace)?;
        let password = Arc::new(Mutex::new(Some(Zeroizing::new(password.to_owned()))));
        let answering = tokio::spawn(answer(os, listener, Arc::clone(&password), ps_limit));
        lusid_cmd::sudo_s_helper_asks_the_run_at(Some(place.name.clone()));
        Ok(Self {
            password,
            place,
            answering,
        })
    }

    /// Where a helper asks, as [`ASKPASS_OF_THE_RUN`] is followed by.
    #[cfg(test)]
    fn place(&self) -> &str {
        &self.place.name
    }
}

#[cfg(unix)]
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
        debug!(place = %self.place.name, "the run holds the sudo password no longer");
    }
}

/// Where a helper asks a run, and what of it is on disk. Dropping it
/// removes that.
#[cfg(unix)]
struct Place {
    /// What the run's mark names to the helper ([`address_on`]).
    name: String,

    /// The directory made for a socket that is a file, which holds that
    /// socket and nothing else: its path, and the directory held open
    /// since it was made and checked.
    dir: Option<(PathBuf, std::fs::File)>,
}

#[cfg(unix)]
impl Drop for Place {
    fn drop(&mut self) {
        let Some((path, held)) = &self.dir else {
            return;
        };
        // Through the directory this run made, so that nothing is taken
        // out of another that stands at its path by now. The socket may
        // not be there: a bind that failed made none.
        let _ = unlinkat(held, SOCKET, UnlinkatFlags::NoRemoveDir);
        // By the path, which removes a directory with nothing in it and
        // no file or link.
        if let Err(error) = std::fs::remove_dir(path) {
            debug!(dir = %path.display(), %error, "the directory of the socket sudo's helper asks at was not removed");
        }
    }
}

/// The name of the socket in the directory made for it. One letter: the
/// socket's whole path has 104 bytes at most on macOS (`unix(4)`).
#[cfg(unix)]
const SOCKET: &str = "s";

/// The socket a run answers the helpers of its `sudo`s at.
#[cfg(unix)]
struct Listening {
    listener: UnixListener,
    place: Place,
}

#[cfg(unix)]
impl Listening {
    /// Make the socket of a run, as a worker built for `os` does. `random`
    /// is 32 letters the system's randomness gave, and `temp` is the
    /// directory for temporary files, which macOS's case alone reads.
    ///
    /// - **Linux**: a socket with a name and no file (`unix(7)`,
    ///   "abstract"), which goes when the worker's process does. Any user
    ///   can connect to it, and a peer of another user is given nothing.
    /// - **macOS**, which has no such socket: a socket that is a file, in
    ///   a directory made for it under `temp` with mode `0700`, so only
    ///   the run's user, and root, can reach the socket at all. The
    ///   directory is made by one `mkdir`, which refuses a name that is
    ///   taken, and is held open from then on. Both are removed as the
    ///   hold ends, the socket through the held directory. A worker that
    ///   is killed leaves them: they hold no password, and nothing answers
    ///   there.
    ///
    ///   The bind goes by the path. So that guard rests on `temp`: the
    ///   user's own, as macOS's is, or one where a user renames only what
    ///   is theirs, as `/tmp` is. Elsewhere another user can put a socket
    ///   of their own at the path, and a helper then asks them. They are
    ///   given no password all the same: a helper writes nothing to the
    ///   socket. What they write reaches `sudo` as a password it refuses,
    ///   and that step fails.
    fn on(os: OsKind, temp: &Path, random: &str) -> std::io::Result<Self> {
        let (listener, place) = match os {
            OsKind::Linux => {
                let name = format!("lusid-apply-{}-{random}", std::process::id());
                let listener = StdUnixListener::bind_addr(&nameless(&name)?)?;
                (listener, Place { name, dir: None })
            }
            OsKind::Macos => in_a_directory_of_its_own(temp, random)?,
            OsKind::Windows => return Err(no_place_on_windows()),
        };
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener: UnixListener::from_std(listener)?,
            place,
        })
    }
}

/// macOS's case of [`Listening::on`]. An error names the path it is of.
#[cfg(unix)]
fn in_a_directory_of_its_own(
    temp: &Path,
    random: &str,
) -> std::io::Result<(StdUnixListener, Place)> {
    let named = |path: &Path| {
        let path = path.display().to_string();
        move |error: std::io::Error| std::io::Error::new(error.kind(), format!("{path}: {error}"))
    };
    // Half of the letters: the path has to fit a socket's address.
    let dir = temp.join(format!("lusid-{}", &random[..random.len() / 2]));
    let socket = dir.join(SOCKET);
    let Some(name) = socket.to_str().map(str::to_owned) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{}: the path is not UTF-8, and the helper is told it in `sudo`'s environment",
                socket.display()
            ),
        ));
    };
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(named(&dir))?;
    // Held from here on, and checked as it was opened: the directory this
    // run made, and no link or directory put at its path since.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC).bits())
        .open(&dir)
        .inspect_err(|_| {
            let _ = std::fs::remove_dir(&dir);
        })
        .map_err(named(&dir))?;
    let bound = bind_in(&held, &dir, &socket);
    // Made whether or not the bind went well: its drop removes the
    // directory, and the socket where one was made.
    let place = Place {
        name,
        dir: Some((dir, held)),
    };
    Ok((bound?, place))
}

/// Bind the socket at `socket`, in the directory `dir` that `held` is
/// the open of, once `held` is seen to be a directory of this user's
/// alone. The socket is then held to be in `held`.
#[cfg(unix)]
fn bind_in(held: &std::fs::File, dir: &Path, socket: &Path) -> std::io::Result<StdUnixListener> {
    let found = held.metadata().map_err(|error| {
        std::io::Error::new(error.kind(), format!("{}: {error}", dir.display()))
    })?;
    let uid = nix::unistd::geteuid().as_raw();
    if !found.is_dir() || found.uid() != uid || found.mode() & 0o7777 != 0o700 {
        return Err(std::io::Error::other(format!(
            "{}: what the run made for its socket is no directory of this user's (uid {uid}) with mode 700: its owner is uid {} and its mode is {:o}",
            dir.display(),
            found.uid(),
            found.mode() & 0o7777
        )));
    }
    let listener = StdUnixListener::bind(socket).map_err(|error| {
        std::io::Error::new(error.kind(), format!("{}: {error}", socket.display()))
    })?;
    // The socket is in the directory the run holds, or another directory
    // stands at the path by now.
    if let Err(error) = fstatat(held, SOCKET, AtFlags::AT_SYMLINK_NOFOLLOW) {
        return Err(std::io::Error::other(format!(
            "{}: the socket is not in the directory this run made for it, so another stands at that path now: {error}",
            socket.display()
        )));
    }
    Ok(listener)
}

/// How long the run waits before it takes the next helper, after the
/// system refused it one.
#[cfg(unix)]
const ACCEPT_AGAIN: Duration = Duration::from_millis(100);

/// Answer each helper that connects to `listener` for as long as
/// `password` holds one, as [`HeldPassword`] says. `os` is the system the
/// worker was built for, which says how a peer is known, and `ps_limit`
/// is [`process_on`]'s.
#[cfg(unix)]
async fn answer(
    os: OsKind,
    listener: UnixListener,
    password: Arc<Mutex<Option<Zeroizing<String>>>>,
    ps_limit: Duration,
) {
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
        let Some(sudo) = sudo_of(os, &helper, ps_limit).await else {
            debug!(
                "a peer that is no helper of this user's sudo asked for the password: given nothing"
            );
            continue;
        };
        let pid = sudo.pid;
        if !answered.insert(sudo) {
            warn!(
                sudo = pid,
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
            sudo = pid,
            "sudo asks for a password after the run's start: given the one the run holds"
        );
        let _ = helper.write_all(&line).await;
        let _ = helper.shutdown().await;
    }
}

/// A `sudo` that runs a helper: its process id, and when it started as
/// the system writes it, which tells it from a later process of the same
/// id. `None` where the system does not show another user's process, as
/// under Linux's `hidepid`.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Sudo {
    pid: i32,
    started: Option<String>,
}

/// The `sudo` whose helper `helper` is: the parent of the process at the
/// other end. `None` for a peer of another user, and where the system
/// does not say who the peer is. `os` and `ps_limit` say how the system
/// is asked ([`process_on`]).
#[cfg(unix)]
async fn sudo_of(os: OsKind, helper: &UnixStream, ps_limit: Duration) -> Option<Sudo> {
    let peer = helper.peer_cred().ok()?;
    if peer.uid() != nix::unistd::Uid::effective().as_raw() {
        return None;
    }
    let pid = process_on(os, peer.pid()?, ps_limit).await?.parent;
    let started = process_on(os, pid, ps_limit).await.map(|sudo| sudo.started);
    Some(Sudo { pid, started })
}

/// What the system says of a process that tells whose helper it is: its
/// parent, and when it started. The start is text that is the same at
/// each read of one process, and is compared and never read.
#[cfg(any(unix, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct Process {
    parent: i32,
    started: String,
}

/// The process `pid`, as a worker built for `os` asks the system:
/// `/proc/<pid>/stat` on Linux, and `ps` on macOS, which has no `/proc`.
/// `None` where the system shows no such process, and where `ps` has not
/// ended after `ps_limit`, which Linux's case never reads.
///
/// A worker built for Windows listens at no place ([`Listening::on`]),
/// so no helper reaches this for one.
#[cfg(unix)]
async fn process_on(os: OsKind, pid: i32, ps_limit: Duration) -> Option<Process> {
    match os {
        OsKind::Linux => read_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?),
        OsKind::Macos => by_ps(pid, ps_limit).await,
        // No case yet, so the process is not known, and its helper is
        // given no password.
        OsKind::Windows => None,
    }
}

/// The fields of `/proc/<pid>/stat` read here, numbered as
/// `proc_pid_stat(5)` numbers them. The start is in the system's clock
/// ticks since it booted.
#[cfg(any(unix, test))]
const PPID: usize = 4;
#[cfg(any(unix, test))]
const STARTTIME: usize = 22;

/// Linux's case of [`process_on`], from the text of a process's `stat`.
#[cfg(any(unix, test))]
fn read_stat(stat: &str) -> Option<Process> {
    let started: u64 = stat_field(stat, STARTTIME)?.parse().ok()?;
    Some(Process {
        parent: stat_field(stat, PPID)?.parse().ok()?,
        started: started.to_string(),
    })
}

/// Field `number` of a process's `stat`, for a field after the second:
/// the second is the program's name in brackets, which may hold a space
/// or a bracket, so the fields are counted from its last bracket.
#[cfg(any(unix, test))]
fn stat_field(stat: &str, number: usize) -> Option<&str> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name
        .split_ascii_whitespace()
        .nth(number.checked_sub(3)?)
}

/// The system's `ps`, by its whole path, so that no `PATH` picks it.
#[cfg(unix)]
const PS: &str = "/bin/ps";

/// How long a run lets `ps` take to say one process. It reads the one and
/// ends, so what meets this is a `ps` that hangs, or a machine so busy
/// that it starves one. The peer is given nothing, the helpers that asked
/// meanwhile have waited behind it, and the `ps` is left to end by itself.
#[cfg(unix)]
const PS_LIMIT: Duration = Duration::from_secs(10);

/// macOS's case of [`process_on`]: `ps -o ppid= -o lstart= -p <pid>`,
/// which prints the parent's id and the instant the process started, to
/// the second, with no header (`ps(1)`: `-o`, `-p`, and the keywords
/// `ppid` and `lstart`). It shows a process of any user, so `sudo`'s own
/// too. The locale and the time zone are fixed, so one process reads the
/// same each time.
///
/// A `ps` that says nothing of the process is logged with why: its peer
/// is given no password, and the step under that `sudo` fails.
#[cfg(unix)]
async fn by_ps(pid: i32, limit: Duration) -> Option<Process> {
    let mut ps = Command::new(PS);
    ps.args(["-o", "ppid=", "-o", "lstart=", "-p"])
        .arg(pid.to_string())
        .env("LC_ALL", "C")
        .env("TZ", "UTC");
    said_within(limit, ps)
        .await
        .inspect_err(|why| {
            warn!(pid, %why, "`{PS}` did not say the parent and the start of a process, so the run cannot tell whose helper asks");
        })
        .ok()
}

/// The process `ps` says, or why it said none: it failed, it printed
/// something else, or it had not ended after `limit`.
#[cfg(unix)]
async fn said_within(limit: Duration, mut ps: Command) -> Result<Process, String> {
    match tokio::time::timeout(limit, ps.run()).await {
        Ok(Ok(said)) => read_ps(&String::from_utf8_lossy(&said))
            .ok_or_else(|| "what it printed is no parent's id and a start".to_owned()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err(format!("it did not end within {limit:?}")),
    }
}

/// What `ps` printed of one process: its parent's id, then when it
/// started. More than one line is no one process.
#[cfg(any(unix, test))]
fn read_ps(said: &str) -> Option<Process> {
    let (parent, started) = said.trim().split_once(char::is_whitespace)?;
    let started = started.trim_start();
    if started.is_empty() || started.contains('\n') {
        return None;
    }
    Some(Process {
        parent: parent.parse().ok()?,
        started: started.to_owned(),
    })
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
    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    use std::os::unix::fs::FileTypeExt;

    use super::*;

    #[test]
    fn a_worker_names_its_helper_where_its_system_has_a_sudo_and_none_on_windows() {
        assert!(starts_sudo(OsKind::Linux));
        assert!(starts_sudo(OsKind::Macos));
        assert!(!starts_sudo(OsKind::Windows));
        // What starts under `sudo` there still has no binary to name.
        assert!(matches!(
            helper_on(OsKind::Windows),
            Err(NoHelperError::NotOnWindows)
        ));
    }

    /// How long a test waits before it fails as hung, and what it gives a
    /// `ps` in place of [`PS_LIMIT`]. On a machine so starved that a `ps`
    /// took over ten seconds, the longest test here took under ninety.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    const BUDGET: Duration = Duration::from_secs(300);

    fn own_binary() -> PathBuf {
        std::fs::canonicalize(std::env::current_exe().expect("this program's path"))
            .expect("this program is there")
    }

    // Rests on `/proc`, which Linux alone has.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_helper_of_a_worker_for_linux_is_the_link_to_the_running_worker_s_binary_and_one_that_is_not_there_is_refused_by_its_path()
     {
        let own = helper_on(OsKind::Linux).expect("this process is running");
        assert_eq!(
            own,
            PathBuf::from(format!("/proc/{}/exe", std::process::id()))
        );
        assert_eq!(
            std::fs::canonicalize(&own).expect("the link is there"),
            own_binary()
        );

        let error = reach(Path::new("/lusid-test-no-such-dir/exe")).expect_err("nothing is there");
        assert!(
            error.to_string().contains("/lusid-test-no-such-dir/exe"),
            "{error}"
        );
    }

    #[test]
    fn the_helper_of_a_worker_for_macos_is_the_whole_path_the_worker_was_started_from() {
        let own = helper_on(OsKind::Macos).expect("this program was started from a path");
        assert!(own.is_absolute(), "{}", own.display());
        assert!(!own.starts_with("/proc"), "{}", own.display());
        assert_eq!(
            std::fs::canonicalize(&own).expect("this program is there"),
            own_binary()
        );
    }

    /// Ask the run at `place` as a helper of a worker built for `os` does:
    /// what it would print for `sudo`, and its exit code.
    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    async fn asked_at(os: OsKind, place: &str) -> (String, i32) {
        let place = place.to_owned();
        let asked = tokio::task::spawn_blocking(move || {
            let mut printed = Vec::new();
            let code = match ask_the_run(os, &place) {
                Ok(run) => hand_over(run, &mut printed),
                Err(_) => 1,
            };
            (String::from_utf8(printed).expect("UTF-8"), code)
        });
        tokio::time::timeout(BUDGET, asked)
            .await
            .expect("the run answers or closes at once")
            .expect("the helper's part ran")
    }

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    fn zeroes_as_it_is_dropped<T: secrecy::zeroize::ZeroizeOnDrop>(_: &T) {}

    /// Every helper here is this test's own process, so each is a helper
    /// of one `sudo`: this process's parent.
    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    async fn the_password_is_given_once_to_each_sudo_and_to_none_once_the_hold_is_dropped(
        os: OsKind,
    ) {
        let temp = tempfile::tempdir().expect("a scratch directory");
        let hold = |password: &str| HeldPassword::hold_on(os, temp.path(), password, BUDGET);

        let held = hold("hunter2").expect("hold it");
        assert_eq!(
            asked_at(os, held.place()).await,
            ("hunter2\n".to_owned(), 0)
        );
        // The same `sudo` asks again: it did not take the password.
        assert_eq!(asked_at(os, held.place()).await, (String::new(), 1));

        // The hold's end takes the password out of what the answering
        // task shares, and it is zeroed as that drops it.
        let password = Arc::clone(&held.password);
        zeroes_as_it_is_dropped(password.lock().unwrap().as_ref().expect("held"));
        let place = held.place().to_owned();
        drop(held);
        assert!(password.lock().unwrap().is_none());
        assert_eq!(asked_at(os, &place).await, (String::new(), 1));

        // A second hold answers that `sudo` anew, at a place of its own.
        let held = hold("hunter3").expect("hold it");
        assert_ne!(held.place(), place);
        assert_eq!(
            asked_at(os, held.place()).await,
            ("hunter3\n".to_owned(), 0)
        );

        // A hold that ended before any `sudo` asked gives that `sudo`
        // nothing either: nothing is there to reach.
        let held = hold("hunter4").expect("hold it");
        let place = held.place().to_owned();
        drop(held);
        assert_eq!(asked_at(os, &place).await, (String::new(), 1));
    }

    // Rests on a socket with no file and on `/proc`, which Linux alone has.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_password_a_run_for_linux_holds_is_given_once_to_each_sudo_at_a_socket_with_no_file_and_to_none_once_the_hold_is_dropped_which_takes_it_out_through_its_zeroizing_type()
     {
        the_password_is_given_once_to_each_sudo_and_to_none_once_the_hold_is_dropped(OsKind::Linux)
            .await;
    }

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_password_a_run_for_macos_holds_is_given_once_to_each_sudo_at_a_socket_in_a_directory_and_to_none_once_the_hold_is_dropped_which_takes_it_out_through_its_zeroizing_type()
     {
        the_password_is_given_once_to_each_sudo_and_to_none_once_the_hold_is_dropped(OsKind::Macos)
            .await;
    }

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    fn entries(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .expect("list it")
            .map(|entry| entry.expect("an entry").path())
            .collect()
    }

    /// What a test that runs as one user can read of who reaches the
    /// socket: it lies in a directory of this user's that no other user
    /// can enter.
    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_socket_of_a_run_for_macos_is_in_a_directory_only_the_run_s_user_can_enter_and_nothing_of_it_is_left_once_the_hold_is_dropped()
     {
        let temp = tempfile::tempdir().expect("a scratch directory");
        let held =
            HeldPassword::hold_on(OsKind::Macos, temp.path(), "hunter2", BUDGET).expect("hold it");

        let socket = PathBuf::from(held.place());
        let dir = socket.parent().expect("the socket is in a directory");
        assert_eq!(entries(temp.path()), [dir.to_owned()]);
        assert_eq!(entries(dir), std::slice::from_ref(&socket));
        let made = std::fs::symlink_metadata(dir).expect("the directory is there");
        assert!(made.file_type().is_dir());
        assert_eq!(made.mode() & 0o7777, 0o700);
        assert_eq!(made.uid(), nix::unistd::geteuid().as_raw());
        assert!(
            std::fs::symlink_metadata(&socket)
                .expect("the socket is there")
                .file_type()
                .is_socket()
        );
        // Nothing of the password is in the place's name.
        assert!(!held.place().contains("hunter2"));

        drop(held);
        assert_eq!(entries(temp.path()), Vec::<PathBuf>::new());
    }

    /// The hold's end takes its socket out of the directory the run made,
    /// and nothing out of one put at that path since.
    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_for_macos_whose_socket_s_directory_is_swapped_removes_its_own_socket_and_leaves_what_stands_at_the_path()
     {
        let temp = tempfile::tempdir().expect("a scratch directory");
        let held =
            HeldPassword::hold_on(OsKind::Macos, temp.path(), "hunter2", BUDGET).expect("hold it");
        let socket = PathBuf::from(held.place());
        let dir = socket.parent().expect("the socket is in a directory");
        let moved = temp.path().join("moved");
        std::fs::rename(dir, &moved).expect("move it away");
        std::fs::create_dir(dir).expect("put another there");
        std::fs::write(&socket, "theirs").expect("and a file under the socket's name");

        drop(held);
        assert_eq!(std::fs::read(&socket).expect("left as it was"), b"theirs");
        assert_eq!(entries(&moved), Vec::<PathBuf>::new());
    }

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_for_macos_whose_socket_s_path_is_too_long_or_taken_holds_no_password_names_the_path_and_leaves_nothing()
     {
        // Longer than a socket's address holds on either system.
        let temp = tempfile::tempdir().expect("a scratch directory");
        let long = temp.path().join("x".repeat(120));
        std::fs::create_dir(&long).expect("make it");
        let Err(error) = HeldPassword::hold_on(OsKind::Macos, &long, "hunter2", BUDGET) else {
            panic!("a socket was made at a path no address holds");
        };
        assert!(matches!(error, HoldError::NoPlace(_)), "{error}");
        assert!(error.to_string().contains(&"x".repeat(120)), "{error}");
        assert_eq!(entries(&long), Vec::<PathBuf>::new());

        // A directory's name that is taken is refused, and what was there
        // is left: the directory is made, never taken as found.
        let random = "0123456789abcdef0123456789abcdef";
        let taken = temp.path().join("lusid-0123456789abcdef");
        std::fs::create_dir(&taken).expect("make it");
        let Err(error) = Listening::on(OsKind::Macos, temp.path(), random) else {
            panic!("a directory that was there was taken for the socket's");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists, "{error}");
        assert!(
            error.to_string().contains("lusid-0123456789abcdef"),
            "{error}"
        );
        assert!(taken.is_dir());
    }

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[test]
    fn the_address_a_helper_asks_at_is_a_name_with_no_file_for_linux_and_the_socket_s_path_for_macos()
     {
        let at = address_on(OsKind::Macos, "/tmp/lusid-0123/s").expect("a path");
        assert_eq!(at.as_pathname(), Some(Path::new("/tmp/lusid-0123/s")));

        // Rests on a socket with no file, which Linux alone has.
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;

            let at = address_on(OsKind::Linux, "lusid-apply-1-00").expect("a name");
            assert_eq!(at.as_abstract_name(), Some(b"lusid-apply-1-00".as_slice()));
            assert_eq!(at.as_pathname(), None);
        }
    }

    // Rests on a process's limit on the core it leaves, `RLIMIT_CORE`,
    // which Unix alone has.
    #[cfg(unix)]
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
        assert_eq!(
            read_stat(stat),
            Some(Process {
                parent: 17,
                started: "987654".to_owned()
            })
        );
        assert_eq!(read_stat("4242 (a) S 17"), None);
    }

    #[test]
    fn what_ps_prints_of_one_process_is_its_parent_and_its_start_and_anything_else_is_no_process() {
        assert_eq!(
            read_ps("  501 Fri Dec 11 23:38:40 2026\n"),
            Some(Process {
                parent: 501,
                started: "Fri Dec 11 23:38:40 2026".to_owned()
            })
        );
        // No such process: `ps` prints nothing.
        assert_eq!(read_ps(""), None);
        assert_eq!(read_ps("\n"), None);
        assert_eq!(read_ps("501\n"), None);
        assert_eq!(read_ps("PPID STARTED\n"), None);
        assert_eq!(
            read_ps("1 Fri Dec 11 23:38:40 2026\n2 Fri Dec 11 23:38:41 2026\n"),
            None
        );
    }

    // Rests on a process read by its id from `/proc` or by `ps`, as the
    // tests that use it do.
    #[cfg(unix)]
    fn own_pid() -> i32 {
        std::process::id() as i32
    }

    // Rests on a process read by its id from `/proc` or by `ps`, as the
    // tests that use it do.
    #[cfg(unix)]
    fn own_parent() -> i32 {
        std::os::unix::process::parent_id() as i32
    }

    /// The largest process id Linux gives is under this (`proc(5)`,
    /// `pid_max`), and macOS's are smaller still.
    // Rests on a process read by its id from `/proc` or by `ps`, as the
    // tests that use it do.
    #[cfg(unix)]
    const NO_PROCESS: i32 = i32::MAX;

    // Rests on `/proc`, which Linux alone has.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_worker_for_linux_reads_a_process_s_parent_and_its_start_from_proc_the_same_each_time_and_nothing_of_a_process_that_is_not_there()
     {
        let own = process_on(OsKind::Linux, own_pid(), BUDGET)
            .await
            .expect("this process runs");
        assert_eq!(own.parent, own_parent());
        assert_eq!(
            process_on(OsKind::Linux, own_pid(), BUDGET).await,
            Some(own)
        );
        assert_eq!(process_on(OsKind::Linux, NO_PROCESS, BUDGET).await, None);
    }

    // Rests on `ps` and a process's parent read by its id, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_worker_for_macos_reads_a_process_s_parent_and_its_start_from_ps_the_same_each_time_and_nothing_of_a_process_that_is_not_there()
     {
        let own = process_on(OsKind::Macos, own_pid(), BUDGET)
            .await
            .expect("this process runs");
        assert_eq!(own.parent, own_parent());
        assert_eq!(
            process_on(OsKind::Macos, own_pid(), BUDGET).await,
            Some(own)
        );
        assert_eq!(process_on(OsKind::Macos, NO_PROCESS, BUDGET).await, None);
    }

    /// `cat` stands in for a `ps` that hangs: it reads the stdin the run
    /// holds open, so it ends only once the run has given it up.
    // Rests on `cat`, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_ps_that_hangs_is_given_up_at_its_limit_and_says_no_process() {
        let said = said_within(Duration::from_millis(1), Command::new("cat"));
        assert_eq!(
            tokio::time::timeout(BUDGET, said)
                .await
                .expect("it is given up"),
            Err("it did not end within 1ms".to_owned())
        );
    }
}
