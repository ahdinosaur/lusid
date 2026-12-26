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
//! the run holds, which no other program is handed. Where the mark says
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
//! made for the run: a file in a directory of the run's user alone, under
//! the runtime directory on Linux and under the directory for temporary
//! files on macOS ([`Listening`]). Its helper connects, and the run
//! writes the password there where the helper is one the run itself
//! started ([`Own`]), once for each `sudo`: a `sudo` whose helper asks a
//! second time did not take it, and is given nothing. The run asks nobody
//! again.
//!
//! **What differs by system** is four things, each a function with a case
//! for each system, built and tested on every system where its calls are
//! there: the road's FIFO (`make_fifo` in `answers.rs`), the helper's path
//! ([`helper_on`]), where the socket lies ([`base_on`], [`Listening::on`])
//! and who a peer is ([`pin_on`], [`process_on`]). [`OsKind::BUILT_FOR`]
//! picks the case.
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

#[cfg(any(unix, test))]
use std::collections::HashSet;
use std::ffi::OsString;
#[cfg(unix)]
use std::io::Read;
use std::io::Write;
#[cfg(unix)]
use std::os::fd::{AsFd, OwnedFd};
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
use nix::errno::Errno;
#[cfg(unix)]
use nix::fcntl::{AtFlags, OFlag};
#[cfg(unix)]
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
#[cfg(unix)]
use nix::sys::resource::{Resource, getrlimit, setrlimit};
#[cfg(unix)]
use nix::sys::stat::fstatat;
#[cfg(unix)]
use nix::unistd::{Pid, UnlinkatFlags, unlinkat};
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

#[cfg(unix)]
use crate::session::made_its_session;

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
/// from the `place` its mark names: the socket's path. A worker built for
/// Windows answers at none, and is refused by name.
#[cfg(unix)]
fn address_on(os: OsKind, place: &str) -> std::io::Result<SocketAddr> {
    match os {
        OsKind::Linux | OsKind::Macos => SocketAddr::from_pathname(place),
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

    /// The place the helper asks the run at could not be made. The
    /// message names the path. On Linux the place is under the runtime
    /// directory, which a login session makes and names in
    /// `XDG_RUNTIME_DIR`: start the run from a login session, or name a
    /// directory of the user's own there, of a path short enough for a
    /// socket's address.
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
    pub(crate) fn hold(_runtime: &Path, _password: &str) -> Result<Self, HoldError> {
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
/// the system's randomness gives, a file in a directory only the run's
/// user can enter ([`Listening`]), of which nothing is left once the hold
/// ends. The place is no secret: who is answered is held by who the peer
/// is.
///
/// **Who is answered**: a peer that runs as the worker's own user and
/// is the run's own, so what the run itself started, an AUR build among
/// it, and no other program of the user ([`Own`], [`sudo_of`]). Each
/// `sudo` is answered once. The `sudo` is the parent of the process that
/// connects, and is known by its process id and when it started. `sudo`
/// runs its helper a second time only where it did not take the password,
/// so the second helper of one `sudo` is given nothing, and `sudo` fails
/// by its own words.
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
    /// starts from here on. `runtime` is lusid's runtime directory
    /// (`Paths::runtime_dir`), which Linux's case makes its socket under.
    ///
    /// It holds a copy of its own, so that the end of the hold zeroes it
    /// whatever else holds the text, as the run's redactor does.
    pub(crate) fn hold(runtime: &Path, password: &str) -> Result<Self, HoldError> {
        let os = OsKind::BUILT_FOR;
        let base = base_on(os, runtime).map_err(HoldError::NoPlace)?;
        Self::hold_on(os, &base, Own::of_this_process(), password, PS_LIMIT)
    }

    /// As [`HeldPassword::hold`], at the place a worker built for `os`
    /// answers at, in a directory made under `base`, for the helpers
    /// that are `own`. `ps_limit` is how long a `ps` may take to say who a
    /// helper is.
    fn hold_on(
        os: OsKind,
        base: &Path,
        own: Own,
        password: &str,
        ps_limit: Duration,
    ) -> Result<Self, HoldError> {
        let mut random = [0; 8];
        getrandom::fill(&mut random).map_err(HoldError::NoName)?;
        let letters: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let Listening { listener, place } =
            Listening::on(os, base, &letters).map_err(HoldError::NoPlace)?;
        let password = Arc::new(Mutex::new(Some(Zeroizing::new(password.to_owned()))));
        let answering = tokio::spawn(answer(os, listener, own, Arc::clone(&password), ps_limit));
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
    /// What the run's mark names to the helper ([`address_on`]): the
    /// socket's path.
    name: String,

    /// The directory made for the socket, which holds that socket and
    /// nothing else.
    dir: PathBuf,

    /// That directory, held open since it was made and checked.
    held: std::fs::File,
}

#[cfg(unix)]
impl Drop for Place {
    fn drop(&mut self) {
        // Through the directory this run made, so that nothing is taken
        // out of another that stands at its path by now. The socket may
        // not be there: a bind that failed made none.
        let _ = unlinkat(&self.held, SOCKET, UnlinkatFlags::NoRemoveDir);
        // By the path, which removes a directory with nothing in it and
        // no file or link.
        if let Err(error) = std::fs::remove_dir(&self.dir) {
            debug!(dir = %self.dir.display(), %error, "the directory of the socket sudo's helper asks at was not removed");
        }
    }
}

/// The directory a worker built for `os` makes the directory of its
/// socket under, where `runtime` is lusid's runtime directory.
///
/// - **Linux**: `runtime`, which lies in the directory a login session
///   makes for its user alone, outside the home (`XDG_RUNTIME_DIR`, or
///   `/run/user/<uid>`). A sandboxed app or a container that is handed
///   the home, the directory for temporary files or the host's network
///   is not handed it.
/// - **macOS**, which has no such directory: the one for temporary
///   files, which is the user's own there.
///
/// A worker built for Windows makes no socket, and is refused by name.
#[cfg(unix)]
fn base_on(os: OsKind, runtime: &Path) -> std::io::Result<PathBuf> {
    match os {
        OsKind::Linux => Ok(runtime.to_owned()),
        OsKind::Macos => Ok(std::env::temp_dir()),
        OsKind::Windows => Err(no_place_on_windows()),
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
    /// Make the socket of a run, as a worker built for `os` does: a file
    /// named [`SOCKET`], in a directory made for it under `base`
    /// ([`base_on`]) with mode `0700`, so only the run's user, and root,
    /// can reach the socket at all. `letters` is 16 letters the system's
    /// randomness gave, which name the directory: few enough for the
    /// path to fit a socket's address.
    ///
    /// The directory is made by one `mkdir`, which refuses a name that is
    /// taken, and is held open from then on. Both are removed as the hold
    /// ends, the socket through the held directory. A worker that is
    /// killed leaves them, and nothing of lusid's removes them: they hold
    /// no password, nothing answers there, and no later run takes their
    /// name. On Linux they go with the runtime directory: as the user's
    /// last session ends, or at the machine's next start where the user's
    /// processes outlast their sessions.
    ///
    /// - **Linux** makes `base` first where it is not there, and what is
    ///   missing above it, each for the run's user alone. Where that
    ///   cannot be made, as with no login session, so no directory for
    ///   one, the run is refused its hold by the path.
    /// - **macOS** names the directory `lusid-` and the letters: the
    ///   directory for temporary files holds other programs' files.
    ///
    /// The bind goes by the path. So that guard rests on `base`: the
    /// user's own, as the runtime directory and macOS's directory for
    /// temporary files are, or one where a user renames only what is
    /// theirs, as `/tmp` is. Elsewhere another user can put a socket of
    /// their own at the path, and a helper then asks them. They are given
    /// no password all the same: a helper writes nothing to the socket.
    /// What they write reaches `sudo` as a password it refuses, and that
    /// step fails.
    fn on(os: OsKind, base: &Path, letters: &str) -> std::io::Result<Self> {
        let (listener, place) = match os {
            OsKind::Linux => {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(base)
                    .map_err(|error| {
                        std::io::Error::new(
                            error.kind(),
                            format!(
                                "{}: the runtime directory, which a login session makes and names in XDG_RUNTIME_DIR, could not be made: {error}",
                                base.display()
                            ),
                        )
                    })?;
                in_a_directory_of_its_own(base.join(letters))?
            }
            OsKind::Macos => in_a_directory_of_its_own(base.join(format!("lusid-{letters}")))?,
            OsKind::Windows => return Err(no_place_on_windows()),
        };
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener: UnixListener::from_std(listener)?,
            place,
        })
    }
}

/// What gives an error of `path` that path's name before its own words.
#[cfg(unix)]
fn named(path: &Path) -> impl Fn(std::io::Error) -> std::io::Error {
    let path = path.display().to_string();
    move |error| std::io::Error::new(error.kind(), format!("{path}: {error}"))
}

/// Make the directory `dir` for this user alone, and the socket of a
/// run in it. An error names the path it is of.
#[cfg(unix)]
fn in_a_directory_of_its_own(dir: PathBuf) -> std::io::Result<(StdUnixListener, Place)> {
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
    let place = Place { name, dir, held };
    Ok((bound?, place))
}

/// Bind the socket at `socket`, in the directory `dir` that `held` is
/// the open of, once `held` is seen to be a directory of this user's
/// alone. The socket is then held to be in `held`.
#[cfg(unix)]
fn bind_in(held: &std::fs::File, dir: &Path, socket: &Path) -> std::io::Result<StdUnixListener> {
    let found = held.metadata().map_err(named(dir))?;
    let uid = nix::unistd::geteuid().as_raw();
    if !found.is_dir() || found.uid() != uid || found.mode() & 0o7777 != 0o700 {
        return Err(std::io::Error::other(format!(
            "{}: what the run made for its socket is no directory of this user's (uid {uid}) with mode 700: its owner is uid {} and its mode is {:o}",
            dir.display(),
            found.uid(),
            found.mode() & 0o7777
        )));
    }
    // A path a socket's address has no room for is refused here, before
    // any bind (`unix(7)`, `sun_path`).
    let at = SocketAddr::from_pathname(socket).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!(
                "{}: no socket's address holds this path, of {} bytes: {error}",
                socket.display(),
                socket.as_os_str().len()
            ),
        )
    })?;
    let listener = StdUnixListener::bind_addr(&at).map_err(named(socket))?;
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

/// Answer each helper that connects to `listener` and is `own`, for as
/// long as `password` holds one, as [`HeldPassword`] says. `os` is the
/// system the worker was built for, which says how a peer is known, and
/// `ps_limit` is [`process_on`]'s.
#[cfg(unix)]
async fn answer(
    os: OsKind,
    listener: UnixListener,
    own: Own,
    password: Arc<Mutex<Option<Zeroizing<String>>>>,
    ps_limit: Duration,
) {
    let mut answered = Vec::new();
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
        let sudo = match sudo_of(os, &helper, own, ps_limit).await {
            Ok(sudo) => sudo,
            Err(why) => {
                warn!(%why, "a peer that is no helper of a sudo this run started asked for the password: given nothing");
                continue;
            }
        };
        let pid = sudo.pid;
        if was_answered(&answered, &sudo) {
            warn!(
                sudo = pid,
                "sudo asks again for the password the run holds, so it did not take it: given nothing"
            );
            continue;
        }
        answered.push(sudo);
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
/// id. `None` where the system does not say when: it shows no process of
/// another user, as under Linux's `hidepid`, or a `ps` gave none.
#[cfg(any(unix, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sudo {
    pid: i32,
    started: Option<String>,
}

/// Whether `sudo` is one of `answered`: one of its process id, unless
/// the system said of both when they started, and said two things. So a
/// `sudo` whose start the system said at one ask and not at the next is
/// one `sudo`, and is answered once.
#[cfg(any(unix, test))]
fn was_answered(answered: &[Sudo], sudo: &Sudo) -> bool {
    answered.iter().any(|before| {
        before.pid == sudo.pid
            && match (&before.started, &sudo.started) {
                (Some(before), Some(now)) => before == now,
                _ => true,
            }
    })
}

/// How a run tells a process it started from any other program of its
/// user.
///
/// - **By its session**, where the worker made one for itself, as
///   `--carry-on` has it do (`own_session` in `session.rs`): a worker
///   `lusid` starts on its own machine does. That session held the
///   worker alone as it was made, and a process is in a session only by
///   being made in it: it takes its parent's, and can leave for a new
///   one of its own, and join none (`credentials(7)`, `setsid(2)`). So
///   every other process of it is one the run started. One the run
///   started that left for a session of its own is taken for none of the
///   run's.
/// - **By its parents**, where the worker made no session: one a person
///   starts by hand, and one that led a session already as it started,
///   as the command an SSH session's shell becomes does, so a worker in
///   a dev VM may. The session such a worker is in was there before it,
///   and may hold other programs. The peer's parents are read up to the
///   worker ([`sudo_above`]). That takes a process whose parent has
///   ended for none of the run's, and every helper where the system
///   hides another user's processes, as `sudo` under Linux's `hidepid`.
///   And it takes two kinds of program for the run's own that the run
///   did not start, which the notes under this say.
//
// TODO(cc): by its parents, two kinds of program of the user that the
// run did not start read as the run's. By its session neither does.
//
// - One that the worker's process started before it became the worker:
//   a shell that starts a program and then becomes the worker leaves
//   that program a child of the worker. Held off by a child of the
//   worker's that started before the hold was made being no way up.
// - One that a first process of a namespace takes in once its own parent
//   has ended, where that first process descends from the worker: it
//   entered a process namespace the run made, or the worker is itself
//   the first process of one. The first of these is held off by a peer
//   kept to the worker's own process namespace (`/proc/<pid>/ns/pid`),
//   once a helper that a real `sudo` starts is seen to be read there.
//
// Both go where a worker that leads a session it did not make starts
// itself once more, as a child that can make one.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Own {
    /// The processes of the session this process made, whose id is this
    /// process's own.
    Session(i32),

    /// The processes whose parents lead up to this one.
    Below(i32),
}

#[cfg(unix)]
impl Own {
    /// How this process tells its own: by its session where it made one
    /// for itself, and else by its parents.
    fn of_this_process() -> Self {
        let own = std::process::id() as i32;
        if made_its_session() {
            Self::Session(own)
        } else {
            Self::Below(own)
        }
    }
}

/// The `sudo` whose helper `helper` is: the parent of the process at the
/// other end, where that process runs as the worker's own user and is
/// `own`. Else why the peer is given nothing, as a line of the log has
/// it. `os` and `ps_limit` say how the system is asked ([`pin_on`],
/// [`process_on`]).
///
/// The peer is the process that connected, as the system kept it for the
/// socket (`unix(7)`, `SO_PEERCRED`). Where the system pins it
/// ([`pin_on`]), the pin is read after everything else is read of the
/// peer, so every read by its process id was of that process.
///
/// Where it pins nothing, on a Mac and on Linux before 6.5, one gap is
/// left. A program that connects and ends is taken for a process or a
/// thread of the run that has its id by the time the run reads it, which
/// is as long after as the helpers ahead of it take.
#[cfg(unix)]
async fn sudo_of(
    os: OsKind,
    helper: &UnixStream,
    own: Own,
    ps_limit: Duration,
) -> Result<Sudo, String> {
    let peer = helper
        .peer_cred()
        .map_err(|error| format!("the system does not say who it is: {error}"))?;
    let user = nix::unistd::Uid::effective().as_raw();
    if peer.uid() != user {
        return Err(format!(
            "it runs as uid {}, and the worker as uid {user}",
            peer.uid()
        ));
    }
    // A peer in no process namespace of the worker's has the id 0, which
    // names the caller itself to the system where it names a process.
    let Some(pid) = peer.pid().filter(|pid| *pid > 0) else {
        return Err("the system does not say which process it is".to_owned());
    };
    let pin = pin_on(os, helper)
        .map_err(|error| format!("the system does not pin its process {pid}: {error}"))?;
    let sudo = match own {
        Own::Session(session) => {
            let found = nix::unistd::getsid(Some(Pid::from_raw(pid))).map(Pid::as_raw);
            if found != Ok(session) {
                return Err(format!(
                    "its process {pid} is not in the worker's session {session}: {}",
                    match found {
                        Ok(other) => format!("it is in session {other}"),
                        Err(errno) => format!("the system does not say its session ({errno})"),
                    }
                ));
            }
            let Some(peer) = process_on(os, pid, ps_limit).await else {
                return Err(format!("the system shows nothing of its process {pid}"));
            };
            let started = process_on(os, peer.parent, ps_limit).await;
            Sudo {
                pid: peer.parent,
                started: started.map(|sudo| sudo.started),
            }
        }
        Own::Below(worker) => sudo_above(|pid| process_on(os, pid, ps_limit), pid, worker)
            .await
            .map_err(|stray| format!("of its process {pid}, {stray}"))?,
    };
    if pin.as_ref().is_some_and(has_ended) {
        return Err(format!("its process {pid} ended before it was answered"));
    }
    debug!(
        helper = pid,
        sudo = sudo.pid,
        pinned = pin.is_some(),
        "a helper that asks for the password is the run's own"
    );
    Ok(sudo)
}

/// What holds the peer of `helper` to being one process while a worker
/// built for `os` reads who it is. `None` where the system has nothing
/// that does: a Mac, and Linux before 6.5.
///
/// Linux's is a descriptor of the peer's process (`SO_PEERPIDFD`, in
/// Linux from 6.5), which names that process for as long as it is held,
/// whatever process has its id by then.
///
/// A worker built for Windows listens at no place ([`Listening::on`]),
/// so it has no peer, and is refused by name.
#[cfg(unix)]
fn pin_on(os: OsKind, helper: &UnixStream) -> std::io::Result<Option<OwnedFd>> {
    match os {
        OsKind::Linux => Ok(pin_where_there_is_one(peer_s_process(helper))?),
        OsKind::Macos => Ok(None),
        OsKind::Windows => Err(no_place_on_windows()),
    }
}

/// What the system gave for a pin, where having none to give is no
/// refusal: a kernel that does not know the option says `ENOPROTOOPT`
/// (`getsockopt(2)`). Any other error is of this peer, as one that has
/// gone already, and that peer is given nothing.
#[cfg(unix)]
fn pin_where_there_is_one<T>(asked: Result<T, Errno>) -> Result<Option<T>, Errno> {
    match asked {
        Ok(pin) => Ok(Some(pin)),
        Err(Errno::ENOPROTOOPT) => Ok(None),
        Err(errno) => Err(errno),
    }
}

/// A descriptor of the process at the other end of `helper`.
#[cfg(target_os = "linux")]
fn peer_s_process(helper: &UnixStream) -> Result<OwnedFd, Errno> {
    nix::sys::socket::getsockopt(helper, nix::sys::socket::sockopt::PeerPidfd)
}

/// No other system has the option, and no worker built for one takes
/// Linux's case.
#[cfg(all(unix, not(target_os = "linux")))]
fn peer_s_process(_helper: &UnixStream) -> Result<OwnedFd, Errno> {
    Err(Errno::ENOPROTOOPT)
}

/// Whether the process `pin` is of has ended: such a descriptor reads as
/// ready once its process has (`pidfd_open(2)`). A poll that fails
/// counts as an end, so that peer is given nothing.
#[cfg(unix)]
fn has_ended(pin: &OwnedFd) -> bool {
    let mut pinned = [PollFd::new(pin.as_fd(), PollFlags::POLLIN)];
    loop {
        match poll(&mut pinned, PollTimeout::ZERO) {
            Ok(0) => return false,
            Err(Errno::EINTR) => {}
            Ok(_) | Err(_) => return true,
        }
    }
}

/// Why a process is taken for none of a run's own.
#[cfg(any(unix, test))]
#[derive(Debug, Clone, PartialEq, Eq, Error)]
enum Stray {
    /// The system shows nothing of a process on the way up: it has ended,
    /// or it is another user's on a machine that hides those, as `sudo`
    /// is under Linux's `hidepid`.
    #[error(
        "the system shows nothing of process {0} on the way up to the worker: it has ended, or this machine hides another user's processes, as under hidepid"
    )]
    NotShown(i32),

    /// Its parents lead to the first process, and to no worker.
    #[error("it does not descend from the worker")]
    NotOfTheRun,

    /// A process on the way up read otherwise the second time, so it
    /// ended between the two and its id is another's.
    #[error("process {0} on the way up to the worker was another process at a second read")]
    Changed(i32),

    /// It is the worker's own process, which is the helper of no `sudo`.
    #[error("it is the worker itself")]
    TheWorker,
}

/// The `sudo` whose helper the process `peer` is, which is its parent,
/// where `peer` descends from the process `worker`. `read` says what the
/// system shows of a process now.
///
/// It reads each process from the peer up to the worker, then each once
/// more from the worker down to the peer, and takes only a way on which
/// every process read the same twice.
///
/// **Why that way is true**, where the peer is one process from the
/// first read to the last, which the caller holds by a pin or cannot
/// hold. A process's parent lived before it: the one that made it, or
/// that one's parent (`clone(2)`, `CLONE_PARENT`), and once its parent
/// has ended a process that lived already, an ancestor that reaps or the
/// first process of its namespace (`PR_SET_CHILD_SUBREAPER(2const)`,
/// `pid_namespaces(7)`). So no process made later is ever its parent.
/// The peer's parent reads as one process id at the first read and at
/// the last, and both processes of that id lived before the peer, so
/// they are one process, alive from the one read to the other. Both
/// reads of that parent fall between them, so they are true of it, and
/// say its own parent the same way, up to the worker, whose id is this
/// process's own.
///
/// A process id met twice on the way up is no way up, so the walk ends,
/// however the reads fall.
#[cfg(any(unix, test))]
async fn sudo_above<Read>(read: impl Fn(i32) -> Read, peer: i32, worker: i32) -> Result<Sudo, Stray>
where
    Read: Future<Output = Option<Process>>,
{
    let mut way: Vec<(i32, Process)> = Vec::new();
    let mut met = HashSet::new();
    let mut pid = peer;
    loop {
        // The first process has no parent, which the system writes as 0.
        if pid <= 0 || !met.insert(pid) {
            return Err(Stray::NotOfTheRun);
        }
        let process = read(pid).await.ok_or(Stray::NotShown(pid))?;
        let parent = process.parent;
        way.push((pid, process));
        if pid == worker {
            break;
        }
        pid = parent;
    }
    for (pid, process) in way.iter().rev() {
        if read(*pid).await.as_ref() != Some(process) {
            return Err(Stray::Changed(*pid));
        }
    }
    match way.get(1) {
        Some((pid, sudo)) => Ok(Sudo {
            pid: *pid,
            started: Some(sudo.started.clone()),
        }),
        None => Err(Stray::TheWorker),
    }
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
/// that it starves one. The helpers that asked meanwhile have waited
/// behind it, and the `ps` is left to end by itself. What the peer is
/// then given is [`sudo_of`]'s to say.
#[cfg(unix)]
const PS_LIMIT: Duration = Duration::from_secs(10);

/// macOS's case of [`process_on`]: `ps -o ppid= -o lstart= -p <pid>`,
/// which prints the parent's id and the instant the process started, to
/// the second, with no header (`ps(1)`: `-o`, `-p`, and the keywords
/// `ppid` and `lstart`). It shows a process of any user, so `sudo`'s own
/// too. The locale and the time zone are fixed, so one process reads the
/// same each time.
///
/// A `ps` that says nothing of the process is logged with why. Where the
/// process is the helper, its peer is given no password, and the step
/// under that `sudo` fails. Where it is the helper's `sudo`, a run that
/// tells its own by its session knows that `sudo` by its process id
/// alone ([`was_answered`]).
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

    /// The session this test's process is in, which it does not lead: a
    /// test runner starts it in its own. Where a test hands it to a hold,
    /// it stands for a session the worker made.
    // Rests on a session, which Unix alone has.
    #[cfg(unix)]
    fn own_session() -> i32 {
        nix::unistd::getsid(None)
            .expect("this process is in a session")
            .as_raw()
    }

    /// The two ways a run tells its own, each as one that takes this
    /// test's own process for the run's: by the session the test is in,
    /// and by its parents up to its own parent.
    // Rests on a session and a process's parent, which Unix alone has.
    #[cfg(unix)]
    fn each_way_this_process_is_the_run_s_own() -> [Own; 2] {
        [Own::Session(own_session()), Own::Below(own_parent())]
    }

    /// Every helper here is this test's own process, so each is a helper
    /// of one `sudo`: this process's parent.
    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    async fn the_password_is_given_once_to_each_sudo_and_to_none_once_the_hold_is_dropped(
        os: OsKind,
        own: Own,
    ) {
        let temp = tempfile::tempdir().expect("a scratch directory");
        let hold = |password: &str| HeldPassword::hold_on(os, temp.path(), own, password, BUDGET);

        let held = hold("hunter2").expect("hold it");
        assert_eq!(
            asked_at(os, held.place()).await,
            ("hunter2\n".to_owned(), 0),
            "{own:?}"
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

    // Rests on `/proc`, which Linux alone has.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_password_a_run_for_linux_holds_is_given_once_to_each_sudo_of_its_own_by_its_session_and_by_its_parents_and_to_none_once_the_hold_is_dropped_which_takes_it_out_through_its_zeroizing_type()
     {
        for own in each_way_this_process_is_the_run_s_own() {
            the_password_is_given_once_to_each_sudo_and_to_none_once_the_hold_is_dropped(
                OsKind::Linux,
                own,
            )
            .await;
        }
    }

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_password_a_run_for_macos_holds_is_given_once_to_each_sudo_of_its_own_by_its_session_and_by_its_parents_and_to_none_once_the_hold_is_dropped_which_takes_it_out_through_its_zeroizing_type()
     {
        for own in each_way_this_process_is_the_run_s_own() {
            the_password_is_given_once_to_each_sudo_and_to_none_once_the_hold_is_dropped(
                OsKind::Macos,
                own,
            )
            .await;
        }
    }

    /// A process of this user's that is no parent of this test's, and
    /// leads no session: `cat`, which waits on the stdin the test holds.
    // Rests on `cat`, which Unix alone has.
    #[cfg(unix)]
    fn another_process() -> std::process::Child {
        std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("start cat")
    }

    /// The peer is this test's own process, which each run here takes for
    /// none of its own: one that leads a session the test is not in, one
    /// whose worker is no parent of the test's, and one whose worker the
    /// test itself is.
    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    async fn a_peer_that_is_not_the_run_s_own_is_given_nothing(os: OsKind) {
        let temp = tempfile::tempdir().expect("a scratch directory");
        let mut other = another_process();
        let other_s = other.id() as i32;
        // This process leads no session, so none has its id.
        assert_ne!(own_session(), own_pid());
        for own in [
            Own::Session(own_pid()),
            Own::Below(other_s),
            Own::Below(own_pid()),
        ] {
            let held =
                HeldPassword::hold_on(os, temp.path(), own, "hunter2", BUDGET).expect("hold it");
            assert_eq!(
                asked_at(os, held.place()).await,
                (String::new(), 1),
                "{own:?}"
            );
        }
        other.kill().expect("end cat");
        other.wait().expect("cat has ended");
    }

    // Rests on `/proc`, which Linux alone has.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_run_for_linux_gives_nothing_to_a_peer_of_its_user_that_is_in_another_session_than_the_one_it_leads_or_has_no_parent_that_is_the_worker_or_is_the_worker()
     {
        a_peer_that_is_not_the_run_s_own_is_given_nothing(OsKind::Linux).await;
    }

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_for_macos_gives_nothing_to_a_peer_of_its_user_that_is_in_another_session_than_the_one_it_leads_or_has_no_parent_that_is_the_worker_or_is_the_worker()
     {
        a_peer_that_is_not_the_run_s_own_is_given_nothing(OsKind::Macos).await;
    }

    // Rests on a session, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_process_that_made_no_session_for_itself_tells_its_own_by_its_parents() {
        // A test's process made no session.
        assert_eq!(Own::of_this_process(), Own::Below(own_pid()));
    }

    /// Both ends of the pair are this test's own process, which lives.
    // Rests on `SO_PEERPIDFD`, which Linux alone has, from 6.5: on an
    // older kernel this fails, and says so.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_worker_for_linux_pins_its_peer_to_a_process_that_has_not_ended_and_one_for_macos_pins_nothing()
     {
        let (helper, _run) = UnixStream::pair().expect("a pair of sockets");
        let pin = pin_on(OsKind::Linux, &helper)
            .expect("the system knows the option")
            .expect("this kernel pins a peer: it is Linux 6.5 or later");
        assert!(!has_ended(&pin));
        assert!(matches!(pin_on(OsKind::Macos, &helper), Ok(None)));
        let refused = pin_on(OsKind::Windows, &helper).expect_err("no peer");
        assert_eq!(refused.kind(), std::io::ErrorKind::Unsupported);
    }

    /// What a system shows of each process of `shown`, each as its id,
    /// its parent's and its start.
    fn showing(shown: &[(i32, i32, &str)]) -> impl Fn(i32) -> std::future::Ready<Option<Process>> {
        let shown: std::collections::HashMap<i32, Process> = shown
            .iter()
            .map(|(pid, parent, started)| {
                let process = Process {
                    parent: *parent,
                    started: (*started).to_owned(),
                };
                (*pid, process)
            })
            .collect();
        move |pid| std::future::ready(shown.get(&pid).cloned())
    }

    /// [`sudo_above`], over reads that are ready at once.
    fn above<Read>(read: impl Fn(i32) -> Read, peer: i32, worker: i32) -> Result<Sudo, Stray>
    where
        Read: Future<Output = Option<Process>>,
    {
        futures_util::FutureExt::now_or_never(sudo_above(read, peer, worker))
            .expect("every read is ready")
    }

    /// The first process, a shell under it, the worker under that, and
    /// below the worker a `sudo` of its own with its helper, and `paru`
    /// with its `sudo` and that one's helper.
    const A_RUN_S_PROCESSES: [(i32, i32, &str); 8] = [
        (1, 0, "1"),
        (5, 1, "50"),
        (10, 5, "100"),
        (20, 10, "200"),
        (30, 20, "300"),
        (40, 10, "400"),
        (50, 40, "500"),
        (60, 50, "600"),
    ];

    fn sudo_started(pid: i32, started: &str) -> Sudo {
        Sudo {
            pid,
            started: Some(started.to_owned()),
        }
    }

    #[test]
    fn a_process_whose_parents_lead_up_to_the_worker_is_the_helper_of_its_parent_and_one_whose_parents_do_not_is_no_helper_of_the_run_s()
     {
        let read = showing(&A_RUN_S_PROCESSES);
        // The worker's own `sudo`, and the one `paru` started.
        assert_eq!(above(&read, 30, 10), Ok(sudo_started(20, "200")));
        assert_eq!(above(&read, 60, 10), Ok(sudo_started(50, "500")));
        // What the worker started itself is the helper of the worker.
        assert_eq!(above(&read, 20, 10), Ok(sudo_started(10, "100")));

        // The worker's own parent, and the first process.
        assert_eq!(above(&read, 5, 10), Err(Stray::NotOfTheRun));
        assert_eq!(above(&read, 1, 10), Err(Stray::NotOfTheRun));
        assert_eq!(above(&read, 10, 10), Err(Stray::TheWorker));
        // A process the system shows nothing of, and one whose `sudo` it
        // shows nothing of, as under `hidepid`.
        assert_eq!(above(&read, 70, 10), Err(Stray::NotShown(70)));
        let hidden = showing(&[(10, 5, "100"), (30, 20, "300")]);
        assert_eq!(above(&hidden, 30, 10), Err(Stray::NotShown(20)));
    }

    #[test]
    fn parents_that_lead_back_to_a_process_already_met_lead_to_no_worker_and_the_walk_ends() {
        let read = showing(&[(30, 31, "300"), (31, 30, "310"), (10, 5, "100")]);
        assert_eq!(above(&read, 30, 10), Err(Stray::NotOfTheRun));
    }

    /// The program 70 is no process of the run. Its parent, 20, ends once
    /// the run has read 70, and a `sudo` the worker starts then takes
    /// the id 20: the system gives 70 another parent, and shows the new
    /// 20 under the worker.
    #[test]
    fn a_process_whose_parent_ended_and_whose_parent_s_id_a_process_of_the_run_took_is_no_helper_of_the_run_s()
     {
        let before = showing(&[(70, 20, "700"), (20, 5, "200"), (10, 5, "100")]);
        let after = showing(&[(70, 1, "700"), (20, 10, "900"), (10, 5, "100")]);
        let reads = std::cell::Cell::new(0);
        let read = |pid| {
            reads.set(reads.get() + 1);
            if reads.get() == 1 {
                before(pid)
            } else {
                after(pid)
            }
        };
        assert_eq!(above(read, 70, 10), Err(Stray::Changed(70)));
    }

    /// A process on the way up ends between its two reads, and another
    /// takes its id under the same parent: its start says so.
    #[test]
    fn a_parent_that_started_at_another_time_at_its_second_read_is_another_process_and_its_child_no_helper_of_the_run_s()
     {
        let before = showing(&[(30, 20, "300"), (20, 10, "200"), (10, 5, "100")]);
        let after = showing(&[(30, 20, "300"), (20, 10, "999"), (10, 5, "100")]);
        let reads = std::cell::Cell::new(0);
        // Three reads up, then the worker's again: the fifth is the
        // second of 20.
        let read = |pid| {
            reads.set(reads.get() + 1);
            if reads.get() < 5 {
                before(pid)
            } else {
                after(pid)
            }
        };
        assert_eq!(above(read, 30, 10), Err(Stray::Changed(20)));
    }

    #[test]
    fn a_sudo_is_answered_once_by_its_id_and_its_start_and_one_whose_start_the_system_said_at_one_ask_and_not_at_the_other_is_one_sudo()
     {
        let known = sudo_started(20, "200");
        let unknown = Sudo {
            pid: 20,
            started: None,
        };
        assert!(!was_answered(&[], &known));
        assert!(was_answered(std::slice::from_ref(&known), &known));
        // A later process of the same id is another `sudo`.
        assert!(!was_answered(
            std::slice::from_ref(&known),
            &sudo_started(20, "999")
        ));
        assert!(!was_answered(
            std::slice::from_ref(&known),
            &sudo_started(21, "200")
        ));
        // Where the system did not say a start, the id alone says who.
        assert!(was_answered(std::slice::from_ref(&known), &unknown));
        assert!(was_answered(std::slice::from_ref(&unknown), &known));
        assert!(was_answered(std::slice::from_ref(&unknown), &unknown));
    }

    // Rests on a socket's options and their errors, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_system_that_does_not_know_the_pin_s_option_pins_nothing_and_any_other_refusal_of_the_pin_is_one()
     {
        assert_eq!(pin_where_there_is_one(Ok(7)), Ok(Some(7)));
        assert_eq!(
            pin_where_there_is_one::<i32>(Err(Errno::ENOPROTOOPT)),
            Ok(None)
        );
        // The peer was gone before the run asked, as Linux 6.12 says it.
        assert_eq!(
            pin_where_there_is_one::<i32>(Err(Errno::EINVAL)),
            Err(Errno::EINVAL)
        );
    }

    /// A pipe's end stands for the pin: what a pin of a process reads as
    /// once that process has ended is the system's (`pidfd_open(2)`).
    // Rests on a descriptor that is polled, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_pin_that_reads_as_ready_is_of_a_process_that_has_ended_and_one_that_does_not_is_of_one_that_has_not()
     {
        let (reads, writes) = std::io::pipe().expect("make a pipe");
        let pin = OwnedFd::from(reads);
        assert!(!has_ended(&pin));
        drop(writes);
        assert!(has_ended(&pin));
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
    /// socket of a hold: it lies in a directory of this user's that no
    /// other user can enter, which is `dir` under `base`. Nothing of it is
    /// left once the hold is dropped.
    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    fn assert_in_a_directory_of_the_user_s_alone_and_gone_once_dropped(
        held: HeldPassword,
        base: &Path,
        dir_is_named: impl Fn(&str) -> bool,
    ) {
        let socket = PathBuf::from(held.place());
        let dir = socket.parent().expect("the socket is in a directory");
        assert_eq!(entries(base), [dir.to_owned()]);
        let name = dir.file_name().and_then(|name| name.to_str());
        assert!(name.is_some_and(dir_is_named), "{}", dir.display());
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
        assert_eq!(entries(base), Vec::<PathBuf>::new());
    }

    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn is_sixteen_letters(name: &str) -> bool {
        name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
    }

    /// The runtime directory is not there yet, nor the one above it, as
    /// where `XDG_RUNTIME_DIR` names a directory nobody made.
    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_socket_of_a_run_for_linux_is_in_a_directory_only_the_run_s_user_can_enter_under_the_runtime_directory_which_the_run_makes_for_its_user_alone_and_nothing_of_the_socket_is_left_once_the_hold_is_dropped()
     {
        let temp = tempfile::tempdir().expect("a scratch directory");
        let runtime = temp.path().join("runtime/lusid");
        let own = Own::Session(own_session());
        let held = HeldPassword::hold_on(OsKind::Linux, &runtime, own, "hunter2", BUDGET)
            .expect("hold it");

        for made in [&runtime, &temp.path().join("runtime")] {
            let made = std::fs::symlink_metadata(made).expect("the run made it");
            assert_eq!(made.mode() & 0o7777, 0o700);
        }
        assert_in_a_directory_of_the_user_s_alone_and_gone_once_dropped(
            held,
            &runtime,
            is_sixteen_letters,
        );
    }

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_socket_of_a_run_for_macos_is_in_a_directory_only_the_run_s_user_can_enter_and_nothing_of_it_is_left_once_the_hold_is_dropped()
     {
        let temp = tempfile::tempdir().expect("a scratch directory");
        let own = Own::Session(own_session());
        let held = HeldPassword::hold_on(OsKind::Macos, temp.path(), own, "hunter2", BUDGET)
            .expect("hold it");

        assert_in_a_directory_of_the_user_s_alone_and_gone_once_dropped(
            held,
            temp.path(),
            |name| name.strip_prefix("lusid-").is_some_and(is_sixteen_letters),
        );
    }

    /// The hold's end takes its socket out of the directory the run made,
    /// and nothing out of one put at that path since.
    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_whose_socket_s_directory_is_swapped_removes_its_own_socket_and_leaves_what_stands_at_the_path()
     {
        for os in [OsKind::Linux, OsKind::Macos] {
            let temp = tempfile::tempdir().expect("a scratch directory");
            let own = Own::Session(own_session());
            let held =
                HeldPassword::hold_on(os, temp.path(), own, "hunter2", BUDGET).expect("hold it");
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
    }

    /// Longer than a socket's address holds on either system.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    const TOO_LONG: usize = 120;

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_for_linux_whose_runtime_directory_s_path_is_too_long_for_a_socket_or_cannot_be_made_holds_no_password_names_the_path_and_leaves_nothing()
     {
        let temp = tempfile::tempdir().expect("a scratch directory");
        let own = Own::Session(own_session());
        let long = temp.path().join("x".repeat(TOO_LONG));
        let Err(error) = HeldPassword::hold_on(OsKind::Linux, &long, own, "hunter2", BUDGET) else {
            panic!("a socket was made at a path no address holds");
        };
        assert!(matches!(error, HoldError::NoPlace(_)), "{error}");
        assert!(error.to_string().contains(&"x".repeat(TOO_LONG)), "{error}");
        assert!(
            error
                .to_string()
                .contains("no socket's address holds this path"),
            "{error}"
        );
        assert_eq!(entries(&long), Vec::<PathBuf>::new());

        // A file stands where the directory above it would be made, as no
        // user can make one under `/run/user`.
        let file = temp.path().join("file");
        std::fs::write(&file, "").expect("write it");
        let under = file.join("lusid");
        let Err(error) = HeldPassword::hold_on(OsKind::Linux, &under, own, "hunter2", BUDGET)
        else {
            panic!("a runtime directory was made under a file");
        };
        assert!(matches!(error, HoldError::NoPlace(_)), "{error}");
        assert!(
            error.to_string().contains(&under.display().to_string()),
            "{error}"
        );
        assert!(error.to_string().contains("XDG_RUNTIME_DIR"), "{error}");
    }

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_for_macos_whose_socket_s_path_is_too_long_or_taken_holds_no_password_names_the_path_and_leaves_nothing()
     {
        let temp = tempfile::tempdir().expect("a scratch directory");
        let own = Own::Session(own_session());
        let long = temp.path().join("x".repeat(TOO_LONG));
        std::fs::create_dir(&long).expect("make it");
        let Err(error) = HeldPassword::hold_on(OsKind::Macos, &long, own, "hunter2", BUDGET) else {
            panic!("a socket was made at a path no address holds");
        };
        assert!(matches!(error, HoldError::NoPlace(_)), "{error}");
        assert!(error.to_string().contains(&"x".repeat(TOO_LONG)), "{error}");
        assert_eq!(entries(&long), Vec::<PathBuf>::new());

        // A directory's name that is taken is refused, and what was there
        // is left: the directory is made, never taken as found.
        let letters = "0123456789abcdef";
        let taken = temp.path().join("lusid-0123456789abcdef");
        std::fs::create_dir(&taken).expect("make it");
        let Err(error) = Listening::on(OsKind::Macos, temp.path(), letters) else {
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
    fn the_address_a_helper_asks_at_is_the_socket_s_path_for_linux_and_for_macos() {
        for os in [OsKind::Linux, OsKind::Macos] {
            let at = address_on(os, "/tmp/lusid-0123/s").expect("a path");
            assert_eq!(at.as_pathname(), Some(Path::new("/tmp/lusid-0123/s")));
        }
    }

    // Rests on `sudo`'s helper and the socket it asks at, which Unix alone
    // has.
    #[cfg(unix)]
    #[test]
    fn a_worker_for_linux_makes_its_socket_under_the_runtime_directory_and_one_for_macos_under_the_directory_for_temporary_files()
     {
        let runtime = Path::new("/run/user/1000/lusid");
        assert_eq!(base_on(OsKind::Linux, runtime).expect("a place"), runtime);
        assert_eq!(
            base_on(OsKind::Macos, runtime).expect("a place"),
            std::env::temp_dir()
        );
        let refused = base_on(OsKind::Windows, runtime).expect_err("no place");
        assert_eq!(refused.kind(), std::io::ErrorKind::Unsupported);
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
