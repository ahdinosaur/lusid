//! Thin wrapper around [`tokio::process::Command`] that lusid operations use to shell
//! out (apt, pacman, file ownership changes, user command resources, …).
//!
//! Why wrap it at all:
//! - Boolean `stdout` / `stderr` knobs that toggle between piped (captured) and
//!   inherited (streamed directly to the parent's stdio).
//! - A [`Command::sudo`] helper that rewraps the command under `sudo -A`, preserving
//!   explicitly-set env vars and the working directory. It is the one place a
//!   command is wrapped, and wraps nothing once the process is
//!   [told it is offline](told_offline). `sudo` is named the process's
//!   [askpass helper](sudo_asks_through), which it runs only where it wants a
//!   password. On Windows lusid starts no `sudo`: in a process that
//!   [holds an administrator's rights](holds_an_administrator_s_rights) the
//!   command is left as it is, and in any other it is never started, and
//!   the start is refused by name.
//! - Uniform `CommandError` variants for the common failure modes.
//! - [`Command::handle`] for commands where success and failure both produce the
//!   same value type (e.g. apt's `dpkg-query` check classifying a package as
//!   installed or not).
//! - [`Command::outcome`] for commands where the caller wants to branch on the
//!   exit status itself (e.g. `podman container exists` exiting 1 for no container).
//! - [`Command::ask_under_sudo`] for a probe under `sudo`, whose answer must not
//!   be `sudo`'s own failure or a program that is not there.
//! - [`Command::from_str`] parses shell-style argument strings via `shell-words`, so
//!   plan authors can write a single string instead of a vector.
//
// TODO(cc): `async-promise` is declared in `Cargo.toml` but not used anywhere in this
// crate - it's only used by `lusid-ssh`. Drop it from this manifest.
//
// TODO(cc): this crate uses `tokio::io::{AsyncReadExt, AsyncWriteExt}` but doesn't enable
// tokio's `io-util` feature locally. It currently compiles only because another workspace
// member (e.g. `lusid-http`) turns that feature on, and Cargo feature-unification leaks it
// here. `cargo check -p lusid-cmd` in isolation fails. Add `io-util` to the crate's own
// `tokio` feature list.

use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, PoisonError, RwLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command as BaseCommand};

#[cfg(unix)]
use nix::sys::signal::{SigSet, SigmaskHow, Signal};
use thiserror::Error;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP};

use lusid_system::{NoWindowsCase, OsKind};

/// Whether this process was told that its machine is not booted.
static OFFLINE: AtomicBool = AtomicBool::new(false);

/// Say that this process runs on a machine that is not booted: a root it
/// was started inside, as root. From here on [`Command::sudo`] wraps
/// nothing, in every command of the process.
///
/// The worker calls it once, as it starts, where its command line says
/// so. Nothing detects it, and nothing takes it back.
pub fn told_offline() {
    OFFLINE.store(true, Ordering::Relaxed);
}

/// Whether this process was [told it is offline](told_offline). A probe
/// that reads a running machine asks, and reads what a machine that is
/// not booted can answer instead.
pub fn is_told_offline() -> bool {
    OFFLINE.load(Ordering::Relaxed)
}

/// Whether this process holds an administrator's rights, on Windows.
static AN_ADMINISTRATOR_S: AtomicBool = AtomicBool::new(false);

/// Say that this process holds an administrator's rights, on Windows:
/// from here on [`Command::sudo`] leaves a command as it is, in every
/// command of the process. Such a process has the rights from its
/// start, so a command it starts needs nothing in front of it.
///
/// A worker built for Windows calls it once, where the rights it holds
/// are an administrator's. A worker for Linux or for a Mac never does:
/// its `sudo` is what gives a command root. Nothing takes it back.
pub fn holds_an_administrator_s_rights() {
    AN_ADMINISTRATOR_S.store(true, Ordering::Relaxed);
}

/// The program `sudo` runs for a password, where this process named one.
static ASKPASS: OnceLock<PathBuf> = OnceLock::new();

/// The variable [`Command::sudo`] sets beside `SUDO_ASKPASS`, for the
/// helper to find: `sudo` starts its helper with the environment it was
/// started with, and gives it no argument but the prompt. So a program
/// that is the helper in one mode knows by this that `sudo` started it.
///
/// `sudo` hands it on to no command it runs, unless the machine's sudoers
/// keeps the environment (`env_reset` off, or the name under `env_keep`).
///
/// Its value says what the helper has to give: [`ASKPASS_ON_STDIN`] under
/// [`Command::sudo_given_its_password`], and under [`Command::sudo`]
/// either [`ASKPASS_NOTHING`] or, while the process says that its run
/// [answers the helper](sudo_s_helper_asks_the_run_at),
/// [`ASKPASS_OF_THE_RUN`] and where.
pub const ASKPASS_MARK: &str = "LUSID_ASKPASS";

/// What [`ASKPASS_MARK`] holds where the helper has no password to give:
/// it answers nothing, and reads nothing.
pub const ASKPASS_NOTHING: &str = "1";

/// What [`ASKPASS_MARK`] holds where whoever started `sudo` hands the
/// helper the password on its stdin, which is the stdin `sudo` was started
/// with: `sudo` starts its helper with its own.
pub const ASKPASS_ON_STDIN: &str = "stdin";

/// What [`ASKPASS_MARK`] opens with where the helper asks the run that
/// started `sudo`: the rest of the value is where that run answers, which
/// the run names with [`sudo_s_helper_asks_the_run_at`].
pub const ASKPASS_OF_THE_RUN: &str = "run:";

/// Where the helper of a `sudo` started from here on asks the run, or
/// `None` where the run answers no helper.
static ASKS_THE_RUN_AT: RwLock<Option<String>> = RwLock::new(None);

/// Say where the helper of every `sudo` this process starts from here on
/// asks the run for the password: [`Command::sudo`] and
/// [`Command::starts_sudo_itself`] then set [`ASKPASS_MARK`] to
/// [`ASKPASS_OF_THE_RUN`] and `place`. With `None` the helper is told
/// again that there is nothing to give.
///
/// A run calls it once it holds a password `sudo` took, and again with
/// `None` as it ends.
pub fn sudo_s_helper_asks_the_run_at(place: Option<String>) {
    *ASKS_THE_RUN_AT
        .write()
        .unwrap_or_else(PoisonError::into_inner) = place;
}

/// What [`ASKPASS_MARK`] tells the helper of a `sudo` that is no
/// authentication of a run: where the run answers, or that nothing does.
fn helper_s_mark() -> String {
    match ASKS_THE_RUN_AT
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_deref()
    {
        Some(place) => format!("{ASKPASS_OF_THE_RUN}{place}"),
        None => ASKPASS_NOTHING.to_owned(),
    }
}

/// Name the program `sudo` runs where it wants a password: every command
/// this process wraps with [`Command::sudo`] from here on names it to
/// `sudo` as `SUDO_ASKPASS`, with [`ASKPASS_MARK`] set. `sudo` runs it with
/// the prompt as its one argument and reads the password from its stdout,
/// and runs it only where it wants a password (`sudo(8)`, `-A`).
///
/// The worker calls it once, as it starts, with its own binary. The first
/// call names the helper, and a later one changes nothing.
///
/// A process that names none still wraps with `sudo -A`, with no
/// `SUDO_ASKPASS` in the environment, so `sudo` runs no helper the
/// person's own environment names. Where `sudo` wants a password it then
/// refuses by name, unless the machine's `sudo.conf` names a helper of its
/// own (`Path askpass`, `sudo.conf(5)`), which `SUDO_ASKPASS` alone
/// overrides.
pub fn sudo_asks_through(helper: impl Into<PathBuf>) {
    let _ = ASKPASS.set(helper.into());
}

#[derive(Error, Debug)]
pub enum CommandError {
    #[error("failed to spawn command: {command}: {error}")]
    Spawn {
        command: String,
        #[source]
        error: tokio::io::Error,
    },

    #[error("failed to get command output: {command}: {error}")]
    Output {
        command: String,
        #[source]
        error: tokio::io::Error,
    },

    #[error("command failed: {command}\n{stderr}")]
    Failure { command: String, stderr: String },

    /// A command whose stdio streamed live exited unsuccessfully, so there is
    /// no captured stderr to attach, only the status.
    #[error("command failed: {command} ({status})")]
    Status { command: String, status: ExitStatus },

    /// `sudo` started and ran nothing: it refused, it wanted a password
    /// and was given none, its policy or its configuration is at fault, or
    /// it could not run `sh`. `stderr` holds which, for a person. The fix
    /// is on the machine: `sudo` grants the user `sh` with no password.
    #[error("sudo did not run the command: {command}\n{stderr}")]
    SudoRanNothing { command: String, stderr: String },

    /// `sudo` granted the command, and its program is not on the machine as
    /// the user `sudo` runs it as finds it. The fix is to install it, or to
    /// put it on the `PATH` that `sudo` gives.
    #[error("no such program under sudo: {command}")]
    NotThereUnderSudo { command: String },

    /// The command is one under `sudo`, built by a lusid for Windows,
    /// which starts no `sudo`, in a process that holds no
    /// administrator's rights: nothing was started. A run there takes
    /// the side its rights give, and no run of the user's side reaches
    /// a command that needs an administrator.
    #[error("the command was not started: {command}: {refused}")]
    NoWindowsCase {
        command: String,
        #[source]
        refused: NoWindowsCase,
    },

    #[error("unable to capture stdout")]
    NoStdout,

    #[error("failed to read stdout")]
    ReadStdout(#[source] tokio::io::Error),

    #[error("unable to capture stderr")]
    NoStderr,

    #[error("failed to read stderr")]
    ReadStderr(#[source] tokio::io::Error),

    #[error("unable to capture stdin")]
    NoStdin,

    /// The command ran to its end and succeeded, and what it was to
    /// read on its stdin was not all written there: it read another
    /// input than the one it was given.
    #[error("failed to write the stdin of the command: {command}: {error}")]
    WriteStdin {
        command: String,
        #[source]
        error: tokio::io::Error,
    },
}

impl CommandError {
    /// Whether the command was never started because its program is not on
    /// this machine: no file at its path, or none of its name on `PATH`.
    /// The answer is read from the error the system gave the spawn, and
    /// from no message. Two more starts fail the same way: a command told
    /// to start in a directory that is not there, and a script whose `#!`
    /// line names an interpreter that is not there.
    ///
    /// A command under [`Command::sudo`] starts `sudo`, so this says whether
    /// `sudo` is there, and nothing of the program `sudo` was to run. A
    /// command asked with [`Command::ask_under_sudo`] says it of that
    /// program too.
    pub fn program_not_found(&self) -> bool {
        match self {
            CommandError::Spawn { error, .. } => error.kind() == std::io::ErrorKind::NotFound,
            CommandError::NotThereUnderSudo { .. } => true,
            _ => false,
        }
    }
}

#[derive(Debug)]
pub struct Command {
    cmd: BaseCommand,
    stdout: bool,
    stderr: bool,

    /// Why this command is never started, for one that its system has
    /// no way to start: on Windows, a command under `sudo` in a process
    /// that holds no administrator's rights.
    never: Option<NoWindowsCase>,

    /// Whether the command is started with the interrupt blocked, as one
    /// in a group of its own is ([`Command::in_a_group_of_its_own`]).
    #[cfg(unix)]
    holds_off_the_interrupt: bool,

    /// The flags Windows is to start the command with, beside those a
    /// start always has. tokio keeps one set, so they are gathered here
    /// and handed over at the start.
    #[cfg(windows)]
    creation_flags: u32,
}

/// What a command under `sudo` is refused with on Windows. Windows 11 has
/// a program named `sudo` of its own, which asks a person at the screen
/// for consent: lusid never starts it.
const UNDER_SUDO: NoWindowsCase = NoWindowsCase {
    piece: "a command under sudo",
};

impl Display for Command {
    // Note(cc): `to_str().unwrap()` here will panic on non-UTF-8 program/args (rare on
    // modern Linux, impossible on strings that came in from Rimu, but still a sharp
    // edge). Switch to `to_string_lossy()` if this ever fires.
    // Quoted as a shell would need it, so an error names the command that ran:
    // `sh -c 'exit 1'`, not `sh -c exit 1`, which is another command.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cmd = self.cmd.as_std();
        let words = std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(|word| word.to_str().unwrap());
        write!(f, "{}", shell_words::join(words))
    }
}

impl Command {
    pub fn new<S: AsRef<OsStr>>(program: S) -> Self {
        Self {
            cmd: BaseCommand::new(program),
            stdout: false,
            stderr: false,
            never: None,
            #[cfg(unix)]
            holds_off_the_interrupt: false,
            #[cfg(windows)]
            creation_flags: 0,
        }
    }

    pub fn arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Self {
        self.cmd.arg(arg);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.cmd.args(args);
        self
    }

    pub fn env<K, V>(&mut self, key: K, value: V) -> &mut Self
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.cmd.env(key, value);
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.cmd.envs(vars);
        self
    }

    /// Start the command with none of this process's environment: it finds
    /// the variables [`env`](Self::env) and [`envs`](Self::envs) gave it,
    /// and no other.
    pub fn env_clear(&mut self) -> &mut Self {
        self.cmd.env_clear();
        self
    }

    /// Start the command without the variable `key`, whatever this
    /// process's environment holds for it.
    pub fn env_remove<K: AsRef<OsStr>>(&mut self, key: K) -> &mut Self {
        self.cmd.env_remove(key);
        self
    }

    pub fn current_dir<P: AsRef<Path>>(&mut self, dir: P) -> &mut Command {
        self.cmd.current_dir(dir);
        self
    }

    /// If `true`, the child's stdout is inherited from the parent (streamed live);
    /// if `false`, it is piped so the parent can capture it. Default: `false`.
    pub fn stdout(&mut self, stdout: bool) -> &mut Command {
        self.stdout = stdout;
        self
    }

    /// Same semantics as [`stdout`](Self::stdout) but for the stderr stream.
    pub fn stderr(&mut self, stderr: bool) -> &mut Command {
        self.stderr = stderr;
        self
    }

    pub fn get_stdout(&self) -> bool {
        self.stdout
    }

    pub fn get_stderr(&self) -> bool {
        self.stderr
    }

    /// Each variable the command's environment is given, with its value,
    /// and each it is denied, with none: what [`env`](Self::env),
    /// [`envs`](Self::envs) and [`env_remove`](Self::env_remove) said.
    pub fn get_envs(&self) -> Vec<(String, Option<String>)> {
        let text = |word: &OsStr| word.to_string_lossy().into_owned();
        let envs = self.cmd.as_std().get_envs();
        envs.map(|(key, value)| (text(key), value.map(text)))
            .collect()
    }

    /// Rewrap this command as `sudo -A <program> <args>`, preserving explicitly-set
    /// env vars (passed as `KEY=VALUE` args so sudo forwards them) and the working
    /// directory. With `-A` sudo reads no terminal: where it wants a password it
    /// runs the helper this process [named](sudo_asks_through), and where it
    /// wants none it runs no helper. A lusid operation asks nothing on a terminal.
    ///
    /// In a process that was [told it is offline](told_offline) the
    /// command is returned as it is: the process is root in a root, where
    /// `sudo` has nothing to raise and may not be installed.
    ///
    /// A build for Windows starts no `sudo`. In a process that
    /// [holds an administrator's rights](holds_an_administrator_s_rights)
    /// the command is returned as it is: it has the rights already.
    /// In any other the command this returns is never started, and its
    /// start is refused by name ([`CommandError::NoWindowsCase`]).
    pub fn sudo(self) -> Self {
        let mark = helper_s_mark();
        let wrapped = |command: Self| {
            command.wrapped_in_sudo(
                is_told_offline(),
                ASKPASS.get().map(PathBuf::as_path),
                &mark,
            )
        };
        self.with_root_on(
            OsKind::BUILT_FOR,
            AN_ADMINISTRATOR_S.load(Ordering::Relaxed),
            wrapped,
        )
    }

    /// This command as one that runs with root's rights, or on Windows
    /// an administrator's, on the system `os`: as `wrapped` gives it
    /// under `sudo` on Linux and on a Mac, and on Windows as it is in a
    /// process that holds an administrator's rights, `administrator`,
    /// and as one that is never started in any other.
    fn with_root_on(
        self,
        os: OsKind,
        administrator: bool,
        wrapped: impl FnOnce(Self) -> Self,
    ) -> Self {
        match (os, administrator) {
            (OsKind::Windows, true) => self,
            (OsKind::Linux | OsKind::Macos | OsKind::Windows, _) => self.under_sudo_on(os, wrapped),
        }
    }

    /// This command as `wrapped` gives it under `sudo`. On Windows it
    /// reads the same, so an error names what was asked for, and is
    /// marked as one that is never started. Every command that starts
    /// `sudo`, or names lusid's helper to one, is built through this.
    fn under_sudo_on(self, os: OsKind, wrapped: impl FnOnce(Self) -> Self) -> Self {
        let mut wrapped = wrapped(self);
        match os {
            OsKind::Linux | OsKind::Macos => {}
            OsKind::Windows => wrapped.never = Some(UNDER_SUDO),
        }
        wrapped
    }

    /// For a program that starts `sudo` itself, as an AUR helper does to
    /// install what it built: name the helper to that `sudo` as
    /// [`sudo`](Self::sudo) names it to its own, in the program's
    /// environment, which a `sudo` it starts is started with.
    ///
    /// The program must start its `sudo` with `-A`: with no terminal and
    /// no `-A`, `sudo` runs a helper only where `DISPLAY` is set too
    /// (`src/tgetpass.c` of sudo 1.9.16p2 and 1.9.17p2), and else refuses
    /// with `a terminal is required to read the password`.
    ///
    /// Everything the program starts is handed the two variables, so
    /// anything in it can ask as its `sudo` does: use it for a program
    /// that is trusted with root as that `sudo` is.
    pub fn starts_sudo_itself(self) -> Self {
        let mark = helper_s_mark();
        self.under_sudo_on(OsKind::BUILT_FOR, |command| {
            command.naming_the_helper(
                is_told_offline(),
                ASKPASS.get().map(PathBuf::as_path),
                &mark,
            )
        })
    }

    /// [`starts_sudo_itself`](Self::starts_sudo_itself), with what it
    /// reads of the process handed in: the helper and `mark` in this
    /// command's environment, which is `sudo`'s own where the command is
    /// `sudo`.
    fn naming_the_helper(mut self, offline: bool, askpass: Option<&Path>, mark: &str) -> Self {
        if offline {
            return self;
        }
        match askpass {
            Some(helper) => {
                self.cmd.env("SUDO_ASKPASS", helper).env(ASKPASS_MARK, mark);
            }
            // Never a helper the environment names and this process did
            // not, as one a desktop exports that opens a window and waits.
            None => {
                self.cmd.env_remove("SUDO_ASKPASS");
            }
        }
        self
    }

    /// As [`sudo`](Self::sudo), for the one command a run authenticates
    /// with: where `sudo` wants a password, the helper says so on stderr
    /// and takes the password from the stdin this command is started with,
    /// one line. So whoever starts it reads its stderr, and writes the
    /// password on its stdin or closes that.
    ///
    /// The command itself must read no stdin: where `sudo` wants no
    /// password it runs no helper, and the command is handed the stdin.
    pub fn sudo_given_its_password(self) -> Self {
        self.under_sudo_on(OsKind::BUILT_FOR, |command| {
            command.wrapped_in_sudo(
                is_told_offline(),
                ASKPASS.get().map(PathBuf::as_path),
                ASKPASS_ON_STDIN,
            )
        })
    }

    /// [`sudo`](Self::sudo), with what it reads of the process handed in,
    /// and `mark` as what [`ASKPASS_MARK`] tells the helper.
    fn wrapped_in_sudo(self, offline: bool, askpass: Option<&Path>, mark: &str) -> Self {
        if offline {
            return self;
        }

        let mut privileged_cmd = Command::new("sudo").naming_the_helper(false, askpass, mark);

        let cmd = self.cmd.as_std();

        privileged_cmd.arg("-A"); // a password is asked of the helper, never of a terminal

        for env in cmd.get_envs() {
            if let (key, Some(value)) = env {
                let mut env_arg = OsString::new();
                env_arg.push(key);
                env_arg.push("=");
                env_arg.push(value);
                privileged_cmd.arg(env_arg);
            }
        }

        privileged_cmd
            .arg(cmd.get_program())
            .args(cmd.get_args())
            .stdout(self.get_stdout())
            .stderr(self.get_stderr());

        if let Some(dir) = cmd.get_current_dir() {
            privileged_cmd.current_dir(dir);
        }

        privileged_cmd
    }

    /// Start the command as the leader of a process group of its own, so
    /// that a terminal's Ctrl-C, which is sent to the group of the process
    /// that starts it, does not end it.
    ///
    /// On Linux a child is given its group only once it is made: it calls
    /// `setpgid` itself before it becomes its program, as a tracer showed
    /// on glibc 2.41. In the instant between the two it is in its
    /// starter's group, and a signal sent to that group is sent to it
    /// too. So on Linux and on a Mac the command is started with the
    /// interrupt blocked, and holds it blocked for good
    /// ([`Command::spawn`]): one sent in that instant stays pending and
    /// never ends it. Whether a Mac has such an instant was not read, and
    /// the command is started the same way there.
    ///
    /// Whatever the command starts holds the interrupt blocked too, so
    /// this is for a program that takes no interrupt and starts none that
    /// should. Any other signal sent to the group in that instant still
    /// reaches the command.
    ///
    /// On Windows the command stays on its starter's console, and the new
    /// group is one a Ctrl-C there is turned off in: "CTRL+C signals will
    /// be disabled for all processes within the new process group"
    /// (Microsoft's "Process Creation Flags", `CREATE_NEW_PROCESS_GROUP`).
    /// A Ctrl-Break and the console's close still reach it.
    pub fn in_a_group_of_its_own(&mut self) -> &mut Command {
        #[cfg(unix)]
        {
            self.cmd.process_group(0);
            self.holds_off_the_interrupt = true;
        }
        #[cfg(windows)]
        {
            self.creation_flags |= CREATE_NEW_PROCESS_GROUP;
        }
        self
    }

    /// Start the command outside the job its starter is in, on Windows,
    /// so that a job which ends its processes with its starter does not
    /// end this one: `CREATE_BREAKAWAY_FROM_JOB`. The start is refused,
    /// with the system's error 5, where that job lets no process leave
    /// it, so a caller asks this only of a job that does. Read on Windows
    /// 11 26H2 on 2026-12-23.
    ///
    /// Linux and macOS have no job, and start it as any command.
    pub fn out_of_its_starter_s_job(&mut self) -> &mut Command {
        #[cfg(windows)]
        {
            self.creation_flags |= CREATE_BREAKAWAY_FROM_JOB;
        }
        self
    }

    pub fn spawn(&mut self) -> Result<Child, CommandError> {
        if let Some(refused) = self.never {
            return Err(CommandError::NoWindowsCase {
                command: self.to_string(),
                refused,
            });
        }
        #[cfg(windows)]
        self.cmd.creation_flags(self.creation_flags);
        self.cmd
            .stdin(Stdio::piped())
            .stdout(if self.stdout {
                Stdio::inherit()
            } else {
                Stdio::piped()
            })
            .stderr(if self.stderr {
                Stdio::inherit()
            } else {
                Stdio::piped()
            });
        #[cfg(unix)]
        if self.holds_off_the_interrupt {
            return self.started_with_the_interrupt_blocked();
        }
        self.started()
    }

    /// Start the command as it stands.
    fn started(&mut self) -> Result<Child, CommandError> {
        self.cmd.spawn().map_err(|error| self.not_started(error))
    }

    /// Start the command with the interrupt blocked. A child is made with
    /// its starter's signal mask and keeps it as it becomes its program,
    /// and the mask is a thread's: on Linux by man-pages 6.9.1,
    /// `signal(7)`, "Signal mask and pending signals", and
    /// `posix_spawn(3)` under `POSIX_SPAWN_SETSIGMASK`, a flag that would
    /// give the child another mask. Neither Rust's `std` nor tokio sets
    /// it.
    ///
    /// So this thread blocks the interrupt before the child is made, for
    /// as long as the start takes, which is until the child has become
    /// its program, and then takes it as before. That order is what
    /// holds the child's first instant, and no test does: the test of
    /// this start holds that the program runs with the interrupt blocked,
    /// on each system it runs on, a Mac among them.
    #[cfg(unix)]
    fn started_with_the_interrupt_blocked(&mut self) -> Result<Child, CommandError> {
        let mut interrupt = SigSet::empty();
        interrupt.add(Signal::SIGINT);
        let before = interrupt
            .thread_swap_mask(SigmaskHow::SIG_BLOCK)
            .map_err(|errno| self.not_started(errno.into()))?;
        let child = self.started();
        // The mask the system gave a moment ago is one it takes back: a
        // mask is refused only for how it is set, which is fixed here
        // (`sigprocmask(2)`, "ERRORS").
        let put_back = before.thread_set_mask();
        debug_assert!(put_back.is_ok(), "this thread's mask is put back");
        child
    }

    /// The command was not started, for `error`.
    fn not_started(&self, error: std::io::Error) -> CommandError {
        CommandError::Spawn {
            command: self.to_string(),
            error,
        }
    }
}

/// What `sudo` runs for [`Command::ask_under_sudo`], as `sh -c <this>
/// <program> <args>`. Every ending of it is a code of its own, and none is
/// 1, which `sudo` exits with where it ran nothing: `sudo(8)`, "EXIT
/// VALUE". The program runs in a subshell, so one that is the shell's own
/// `exit` or `exec` still ends here.
const ASKED_UNDER_SUDO: &str = r#"command -v -- "$0" >/dev/null 2>&1 || exit 3
( "$0" "$@" )
case $? in 0) exit 0 ;; 1) exit 2 ;; *) exit 4 ;; esac"#;

/// How a program that ran under `sudo` exited: as much of its exit status
/// as [`Command::ask_under_sudo`] passes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitUnderSudo {
    /// It exited 0.
    Zero,

    /// It exited 1.
    One,

    /// It exited with any other code, or a signal ended it.
    Other,
}

/// What a program that ran under `sudo` came to. Produced by
/// [`Command::ask_under_sudo`].
#[derive(Debug)]
pub struct AskedUnderSudo {
    pub exit: ExitUnderSudo,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// What [`ASKED_UNDER_SUDO`] under `sudo -A` came to, read from its exit
/// status alone. `command` is the command that was asked, for the error.
fn read_asked_under_sudo(
    command: &str,
    outcome: CommandOutcome,
) -> Result<AskedUnderSudo, CommandError> {
    let exit = match outcome.status.code() {
        Some(0) => ExitUnderSudo::Zero,
        Some(2) => ExitUnderSudo::One,
        Some(4) => ExitUnderSudo::Other,
        Some(3) => {
            return Err(CommandError::NotThereUnderSudo {
                command: command.to_string(),
            });
        }
        Some(1) => {
            return Err(CommandError::SudoRanNothing {
                command: command.to_string(),
                stderr: String::from_utf8_lossy(&outcome.stderr)
                    .trim_end()
                    .to_string(),
            });
        }
        _ => {
            return Err(CommandError::Failure {
                command: format!("{command} (under sudo, {})", outcome.status),
                stderr: String::from_utf8_lossy(&outcome.stderr)
                    .trim_end()
                    .to_string(),
            });
        }
    };
    Ok(AskedUnderSudo {
        exit,
        stdout: outcome.stdout,
        stderr: outcome.stderr,
    })
}

pub struct CommandOutput {
    /// The child's process id, as the system gave it at the spawn.
    pub id: Option<u32>,
    pub stdout: ChildStdout,
    pub stderr: ChildStderr,
    pub stdin: ChildStdin,
    pub status: Pin<Box<dyn Future<Output = Result<ExitStatus, CommandError>> + Send + 'static>>,
}

/// Buffered result of a command run to completion. Produced by [`Command::outcome`].
pub struct CommandOutcome {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// The status of a program that exited with `code`, as this system's own
/// wait gives it. For a test of a function that reads a status: Unix
/// keeps the code in a wait status's second byte, and Windows keeps the
/// code alone.
pub fn exited_with(code: i32) -> ExitStatus {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt as _;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt as _;

    #[cfg(unix)]
    let raw = code << 8;
    #[cfg(windows)]
    let raw = code.cast_unsigned();
    ExitStatus::from_raw(raw)
}

impl Command {
    pub async fn output(&mut self) -> Result<CommandOutput, CommandError> {
        // NOTE (mw): we use spawn() because output() doesn't work
        //   with stdout or stderr as we expect.
        //
        // See: https://docs.rs/tokio/latest/tokio/process/struct.Command.html#method.output
        //
        // > Note: `output()`, unlike the standard library, will unconditionally configure
        // > the stdout/stderr handles to be pipes, even if they have been previously configured.
        // > If this is not desired then the `spawn` method should be used in combination with the
        // > `wait_with_output` method on child.
        let mut child = self.spawn()?;

        let id = child.id();
        let stdout = child.stdout.take().ok_or(CommandError::NoStdout)?;
        let stderr = child.stderr.take().ok_or(CommandError::NoStderr)?;
        let stdin = child.stdin.take().ok_or(CommandError::NoStdin)?;

        let command_str = self.to_string();
        let status = Box::pin(async move {
            child.wait().await.map_err(|error| CommandError::Output {
                command: command_str,
                error,
            })
        });

        Ok(CommandOutput {
            id,
            stdout,
            stderr,
            stdin,
            status,
        })
    }

    /// Run the command to completion and return the exit status plus fully-captured
    /// stdout and stderr. Use when a non-zero exit carries information the caller
    /// wants to branch on directly - e.g. `podman container exists` exits 1 for no
    /// container. Unlike [`Self::handle`], the success and failure paths don't need to
    /// share a return type; unlike [`Self::run`], non-zero exits are not errors.
    pub async fn outcome(&mut self) -> Result<CommandOutcome, CommandError> {
        let CommandOutput {
            stdout,
            stderr,
            stdin: _stdin,
            status,
            id: _,
        } = self.output().await?;
        let (status, stdout, stderr) =
            tokio::try_join!(status, drain_stdout(stdout), drain_stderr(stderr))?;
        Ok(CommandOutcome {
            status,
            stdout,
            stderr,
        })
    }

    /// Run the command to completion under `sudo -A`, for a caller that reads
    /// an answer from how the program exited, as a probe does. A plain
    /// [`Self::sudo`] cannot give one: `sudo` exits 1 where it refused and
    /// where the program is not there, and 1 is a program's own code too.
    ///
    /// So `sudo` runs `sh`, which looks for the program and passes on how it
    /// exited in codes of its own: see [`ASKED_UNDER_SUDO`]. An answer is
    /// returned only where the program ran. A `sudo` that ran nothing is
    /// [`CommandError::SudoRanNothing`], and a program that is not there is
    /// [`CommandError::NotThereUnderSudo`]. No message is read.
    ///
    /// What it asks of the machine: `sudo` must grant `sh` to the user, and
    /// not the program alone. A name the shell has built in, such as `test`,
    /// is the shell's. A program that is found and cannot be started, as a
    /// script whose interpreter is not there, reads as one that ran and
    /// exited with the shell's code for it, 126 or 127. Whether a file with
    /// no execute bit is found differs by shell.
    pub async fn ask_under_sudo(self) -> Result<AskedUnderSudo, CommandError> {
        let command = self.to_string();
        let cmd = self.cmd.as_std();
        let mut asked = Command::new("sh");
        asked
            .arg("-c")
            .arg(ASKED_UNDER_SUDO)
            .arg(cmd.get_program())
            .args(cmd.get_args());
        for (key, value) in cmd.get_envs() {
            if let Some(value) = value {
                asked.env(key, value);
            }
        }
        if let Some(dir) = cmd.get_current_dir() {
            asked.current_dir(dir);
        }
        let outcome = asked.sudo().outcome().await?;
        read_asked_under_sudo(&command, outcome)
    }

    /// Run the command to completion, returning captured stdout on success or a
    /// [`CommandError::Failure`] (with stderr attached) on non-zero exit.
    pub async fn run(&mut self) -> Result<Vec<u8>, CommandError> {
        let CommandOutput {
            stdout,
            stderr,
            stdin: _stdin,
            status,
            id: _,
        } = self.output().await?;
        let (status, stdout, stderr) =
            tokio::try_join!(status, drain_stdout(stdout), drain_stderr(stderr))?;
        if status.success() {
            Ok(stdout)
        } else {
            Err(CommandError::Failure {
                command: self.to_string(),
                stderr: String::from_utf8_lossy(&stderr).to_string(),
            })
        }
    }

    /// Run the command to completion as [`Self::outcome`] does, with
    /// `input` written to its stdin, which is then closed: for a program
    /// that takes what it is asked on its stdin and reads that to its
    /// end, as `winget dscv3` does.
    ///
    /// The input is written while what the program prints is read, so a
    /// program that prints before it has read everything does not hold
    /// the write. A program that failed is given as it ended, whatever
    /// became of the write: one that exits before it reads refuses the
    /// write, and its own code and words say more. One that succeeded
    /// where the write was refused is a [`CommandError::WriteStdin`],
    /// since its answer is to another input.
    ///
    /// A write that was taken does not say the program read it: an
    /// input that fits in the pipe is written whether or not it is
    /// read. So a caller whose input is short, as winget's is, tells
    /// from the answer itself whether its input was read.
    pub async fn outcome_given(&mut self, input: &[u8]) -> Result<CommandOutcome, CommandError> {
        let CommandOutput {
            stdout,
            stderr,
            mut stdin,
            status,
            id: _,
        } = self.output().await?;
        // The stdin is moved in, so it is closed as the write ends,
        // which is what a program that reads to the end waits for.
        let given = async move {
            let written = match stdin.write_all(input).await {
                Ok(()) => stdin.shutdown().await,
                Err(error) => Err(error),
            };
            Ok::<_, CommandError>(written)
        };
        let (written, status, stdout, stderr) =
            tokio::try_join!(given, status, drain_stdout(stdout), drain_stderr(stderr))?;
        match written {
            Err(error) if status.success() => Err(CommandError::WriteStdin {
                command: self.to_string(),
                error,
            }),
            _ => Ok(CommandOutcome {
                status,
                stdout,
                stderr,
            }),
        }
    }

    /// Run with pluggable success/failure handlers. Use this when a non-zero exit
    /// carries meaning - e.g. the `command` resource's `is_installed` check probes
    /// a boolean via exit code, not via error.
    ///
    /// If `stderr_handler` returns `Ok(Some(value))` the exit is treated as a success;
    /// `Ok(None)` falls through to [`CommandError::Failure`]. The outer `Result` is for
    /// I/O failures, the inner `Result` for domain-level handler errors.
    pub async fn handle<OutHandler, ErrHandler, HandlerValue, HandlerError>(
        &mut self,
        stdout_handler: OutHandler,
        stderr_handler: ErrHandler,
    ) -> Result<Result<HandlerValue, HandlerError>, CommandError>
    where
        ErrHandler: Fn(&Vec<u8>) -> Result<Option<HandlerValue>, HandlerError>,
        OutHandler: Fn(&Vec<u8>) -> Result<HandlerValue, HandlerError>,
    {
        let CommandOutput {
            stdout,
            stderr,
            stdin: _stdin,
            status,
            id: _,
        } = self.output().await?;
        let (status, stdout, stderr) =
            tokio::try_join!(status, drain_stdout(stdout), drain_stderr(stderr))?;
        if status.success() {
            return Ok(stdout_handler(&stdout));
        }
        match stderr_handler(&stderr) {
            Err(error) => Ok(Err(error)),
            Ok(Some(value)) => Ok(Ok(value)),
            Ok(None) => Err(CommandError::Failure {
                command: self.to_string(),
                stderr: String::from_utf8_lossy(&stderr).to_string(),
            }),
        }
    }
}

/// Drain a child's stdout pipe concurrently with awaiting [`Child::wait`].
///
/// Reading post-wait deadlocks on any output larger than the kernel pipe
/// buffer (64 KiB on Linux): the child blocks on write once the buffer
/// fills, so it can never exit, so `wait` never returns. `try_join!`ing
/// this against the status future keeps the pipe drained as the child
/// produces output.
async fn drain_stdout(mut stdout: ChildStdout) -> Result<Vec<u8>, CommandError> {
    let mut buf = Vec::new();
    stdout
        .read_to_end(&mut buf)
        .await
        .map_err(CommandError::ReadStdout)?;
    Ok(buf)
}

async fn drain_stderr(mut stderr: ChildStderr) -> Result<Vec<u8>, CommandError> {
    let mut buf = Vec::new();
    stderr
        .read_to_end(&mut buf)
        .await
        .map_err(CommandError::ReadStderr)?;
    Ok(buf)
}

impl FromStr for Command {
    type Err = shell_words::ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let command_words = shell_words::split(s)?;
        if command_words.is_empty() {
            Ok(Command::new(""))
        } else {
            let mut cmd = Command::new(&command_words[0]);
            cmd.args(&command_words[1..]);
            Ok(cmd)
        }
    }
}

impl Command {
    /// Wrap a shell string as `sh -c "<command>"`. Use when the plan author wants
    /// shell features (pipes, globs, `&&`); prefer structured args otherwise.
    pub fn new_sh(command: &str) -> Self {
        let mut cmd = Command::new("sh");
        cmd.arg("-c");
        cmd.arg(command);
        cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_command() {
        assert_eq!(Command::new("lusid").to_string(), "lusid")
    }

    #[test]
    fn test_get_command_with_one_arg() {
        assert_eq!(Command::new("lusid").arg("-a").to_string(), "lusid -a")
    }

    #[test]
    fn test_get_command_quotes_an_arg_with_a_space() {
        assert_eq!(
            Command::new("sh").arg("-c").arg("exit 1").to_string(),
            "sh -c 'exit 1'"
        )
    }

    #[test]
    fn test_get_command_with_two_args() {
        assert_eq!(
            Command::new("lusid").arg("-a").arg("-b").to_string(),
            "lusid -a -b"
        )
    }

    // Rests on `true` and `false`, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_is_not_there_is_told_from_one_that_ran_and_failed() {
        for program in [
            "lusid-test-no-such-program",
            "/lusid-test-no-such-dir/program",
        ] {
            let error = Command::new(program).run().await.expect_err(program);
            assert!(error.program_not_found(), "{program}: {error}");
        }

        let mut nowhere = Command::new("true");
        nowhere.current_dir("/lusid-test-no-such-dir");
        let error = nowhere.run().await.expect_err("it has nowhere to start");
        assert!(error.program_not_found(), "{error}");

        let failed = Command::new("false").run().await.expect_err("it exits 1");
        assert!(!failed.program_not_found(), "{failed}");
    }

    /// What `command` is started with: its program, its arguments, and each
    /// variable set or taken out of its environment.
    type Started = (String, Vec<String>, Vec<(String, Option<String>)>);

    fn started(command: &Command) -> Started {
        let cmd = command.cmd.as_std();
        let text = |word: &OsStr| word.to_str().expect("UTF-8").to_owned();
        (
            text(cmd.get_program()),
            cmd.get_args().map(text).collect(),
            cmd.get_envs()
                .map(|(key, value)| (text(key), value.map(text)))
                .collect(),
        )
    }

    fn asked_to_run() -> Command {
        let mut cmd = Command::new("install");
        cmd.arg("-m").arg("0644").env("LC_ALL", "C");
        cmd
    }

    const SUDO_A: &str = "sudo -A 'LC_ALL=C' install -m 0644";

    /// Windows has a `sudo` of its own, which asks at the screen. A
    /// build for Windows starts none: the command reads as on every
    /// system, and its start is refused before anything is started.
    #[test]
    fn a_command_under_sudo_on_windows_is_never_started_and_its_start_is_refused_by_name() {
        let wrap = |command: Command| command.wrapped_in_sudo(false, None, ASKPASS_NOTHING);

        for os in [OsKind::Linux, OsKind::Macos] {
            let wrapped = asked_to_run().under_sudo_on(os, wrap);
            assert_eq!(wrapped.to_string(), SUDO_A, "{os}");
            assert!(wrapped.never.is_none(), "{os}");
        }

        let mut never = asked_to_run().under_sudo_on(OsKind::Windows, wrap);
        assert_eq!(never.to_string(), SUDO_A);
        let refused = never.spawn().expect_err("nothing is started");
        assert!(
            matches!(&refused, CommandError::NoWindowsCase { command, .. } if command == SUDO_A),
            "{refused:?}"
        );
        assert_eq!(
            refused.to_string(),
            format!(
                "the command was not started: {SUDO_A}: lusid has no Windows case of a command under sudo yet"
            )
        );
        assert!(!refused.program_not_found());

        // This build's own `sudo` is its system's case. No test says
        // that its process holds an administrator's rights.
        let built = asked_to_run().sudo();
        assert_eq!(built.never.is_some(), OsKind::BUILT_FOR == OsKind::Windows);
    }

    /// An administrator's process on Windows has the rights from its
    /// start, so a command that needs them is started as it is, with no
    /// `sudo` in front. On Linux and on a Mac nothing is read of such
    /// rights: `sudo` is what gives a command root.
    #[test]
    fn a_command_that_needs_root_is_itself_in_an_administrator_s_process_on_windows_and_under_sudo_on_linux_and_on_macos()
     {
        let wrap = |command: Command| command.wrapped_in_sudo(false, None, ASKPASS_NOTHING);

        let itself = asked_to_run().with_root_on(OsKind::Windows, true, wrap);
        assert_eq!(itself.to_string(), "install -m 0644");
        assert!(itself.never.is_none());

        let never = asked_to_run().with_root_on(OsKind::Windows, false, wrap);
        assert_eq!(never.to_string(), SUDO_A);
        assert!(never.never.is_some());

        for os in [OsKind::Linux, OsKind::Macos] {
            for administrator in [true, false] {
                let wrapped = asked_to_run().with_root_on(os, administrator, wrap);
                assert_eq!(wrapped.to_string(), SUDO_A, "{os}");
                assert!(wrapped.never.is_none(), "{os}");
            }
        }
    }

    #[test]
    fn a_command_under_sudo_is_sudo_a_with_the_helper_named_and_is_itself_in_a_process_told_it_is_offline()
     {
        let helper = Path::new("/var/lib/lusid/lusid-apply");
        let wrapped = asked_to_run().wrapped_in_sudo(false, Some(helper), ASKPASS_NOTHING);
        assert_eq!(wrapped.to_string(), SUDO_A);
        assert_eq!(
            started(&wrapped).2,
            [
                (ASKPASS_MARK.to_owned(), Some("1".to_owned())),
                (
                    "SUDO_ASKPASS".to_owned(),
                    Some("/var/lib/lusid/lusid-apply".to_owned())
                ),
            ]
        );

        // A process that named no helper hands `sudo` none, its own
        // environment's included.
        let wrapped = asked_to_run().wrapped_in_sudo(false, None, ASKPASS_NOTHING);
        assert_eq!(wrapped.to_string(), SUDO_A);
        assert_eq!(started(&wrapped).2, [("SUDO_ASKPASS".to_owned(), None)]);

        for askpass in [Some(helper), None] {
            let left = asked_to_run().wrapped_in_sudo(true, askpass, ASKPASS_NOTHING);
            assert_eq!(started(&left), started(&asked_to_run()));
        }
    }

    #[test]
    fn a_program_that_starts_sudo_itself_is_handed_the_helper_and_the_mark_in_its_own_environment_and_is_not_wrapped()
     {
        let helper = Path::new("/proc/4242/exe");
        let named = asked_to_run().naming_the_helper(false, Some(helper), "run:somewhere");
        assert_eq!(named.to_string(), "install -m 0644");
        let (program, _, envs) = started(&named);
        assert_eq!(program, "install");
        assert_eq!(
            envs,
            [
                ("LC_ALL".to_owned(), Some("C".to_owned())),
                (ASKPASS_MARK.to_owned(), Some("run:somewhere".to_owned())),
                ("SUDO_ASKPASS".to_owned(), Some("/proc/4242/exe".to_owned())),
            ]
        );

        // A process that named no helper hands the program's `sudo` none.
        let unnamed = asked_to_run().naming_the_helper(false, None, "run:somewhere");
        assert_eq!(
            started(&unnamed).2,
            [
                ("LC_ALL".to_owned(), Some("C".to_owned())),
                ("SUDO_ASKPASS".to_owned(), None)
            ]
        );

        // Offline nothing starts `sudo`, and the program is as it was.
        let left = asked_to_run().naming_the_helper(true, Some(helper), "run:somewhere");
        assert_eq!(started(&left), started(&asked_to_run()));
    }

    /// The one test that writes where the run answers, which every test
    /// of this process would read.
    #[test]
    fn the_helper_s_mark_says_where_the_run_answers_from_when_a_run_says_so_until_it_says_none() {
        assert_eq!(helper_s_mark(), "1");
        sudo_s_helper_asks_the_run_at(Some("somewhere".to_owned()));
        assert_eq!(helper_s_mark(), "run:somewhere");
        sudo_s_helper_asks_the_run_at(None);
        assert_eq!(helper_s_mark(), "1");
    }

    #[test]
    fn the_command_a_run_authenticates_with_is_sudo_a_with_the_mark_that_tells_the_helper_to_read_its_stdin()
     {
        let helper = Path::new("/var/lib/lusid/lusid-apply");
        let wrapped = Command::new("true").wrapped_in_sudo(false, Some(helper), ASKPASS_ON_STDIN);
        assert_eq!(wrapped.to_string(), "sudo -A true");
        assert_eq!(
            started(&wrapped).2,
            [
                (ASKPASS_MARK.to_owned(), Some("stdin".to_owned())),
                (
                    "SUDO_ASKPASS".to_owned(),
                    Some("/var/lib/lusid/lusid-apply".to_owned())
                ),
            ]
        );
    }

    pub(super) const ASKED: &str = "podman container exists redis";

    pub(super) fn exited(code: i32, stderr: &str) -> CommandOutcome {
        CommandOutcome {
            status: exited_with(code),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    /// The codes of [`ASKED_UNDER_SUDO`] for a program that ran.
    #[test]
    fn a_program_that_ran_under_sudo_is_read_for_how_it_exited() {
        for (code, exit) in [
            (0, ExitUnderSudo::Zero),
            (2, ExitUnderSudo::One),
            (4, ExitUnderSudo::Other),
        ] {
            let asked = read_asked_under_sudo(ASKED, exited(code, "said")).expect("it ran");
            assert_eq!(asked.exit, exit, "{code}");
            assert_eq!(asked.stderr, b"said", "{code}");
        }
    }

    /// 1 is `sudo`'s own code, and the script never exits with it.
    #[test]
    fn a_sudo_that_ran_nothing_is_an_error_that_holds_what_sudo_said_and_is_no_program_not_found() {
        let error = read_asked_under_sudo(ASKED, exited(1, "sudo: a password is required\n"))
            .expect_err("sudo ran nothing");

        assert!(
            matches!(&error, CommandError::SudoRanNothing { .. }),
            "{error}"
        );
        assert!(!error.program_not_found(), "{error}");
        let message = error.to_string();
        assert!(message.contains(ASKED), "{message}");
        assert!(message.contains("a password is required"), "{message}");
    }

    #[test]
    fn a_program_that_is_not_there_under_sudo_is_a_program_not_found() {
        let error = read_asked_under_sudo(ASKED, exited(3, "")).expect_err("it is not there");

        assert!(error.program_not_found(), "{error}");
    }

    /// Longer than one start of `git` takes on a busy machine.
    const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

    /// A program that reads its stdin to the end is given `input` there
    /// and then the end: `git hash-object --stdin`, which prints the
    /// name git gives the bytes it read, and nothing until its stdin is
    /// closed. The name is the one git gives these six bytes, so every
    /// byte reached it and no other. The timeout fails the test where
    /// the stdin is left open.
    #[tokio::test]
    async fn a_command_given_its_stdin_reads_it_to_the_end_and_its_answer_is_returned() {
        let mut hash = Command::new("git");
        hash.args(["hash-object", "--stdin"]);
        let named = tokio::time::timeout(GIT_TIMEOUT, hash.outcome_given(b"b\na\n\0\xff"))
            .await
            .expect("the stdin is closed, so git ends")
            .expect("git runs");
        assert!(named.status.success(), "{:?}", named.status);
        let named = String::from_utf8(named.stdout).expect("text");
        assert_eq!(named.trim_end(), "42fb37109e37b4276b4e25791f6dcdd9d355b8f9");
    }

    /// More than a pipe holds on any system the suite runs on, so a
    /// program that exits with none of it read refuses the write.
    const MORE_THAN_A_PIPE_HOLDS: usize = 4 * 1024 * 1024;

    /// A program that fails is given as it ended, with its code and its
    /// own words, where it exited with its stdin not read and the write
    /// was refused: `git` refuses an option it does not know before it
    /// reads anything, and exits 129.
    #[tokio::test]
    async fn a_command_given_its_stdin_that_fails_is_given_as_it_ended_with_what_it_said() {
        let input = vec![b'a'; MORE_THAN_A_PIPE_HOLDS];
        let mut hash = Command::new("git");
        hash.args(["hash-object", "--no-such-option"]);
        let failed = tokio::time::timeout(GIT_TIMEOUT, hash.outcome_given(&input))
            .await
            .expect("git ends")
            .expect("a git that fails is no error of the run's");
        assert_eq!(failed.status.code(), Some(129), "{:?}", failed.status);
        assert!(failed.stdout.is_empty(), "{:?}", failed.stdout);
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert!(stderr.contains("no-such-option"), "git says why: {stderr}");
    }

    /// A program that succeeds with its stdin not read to the end gave
    /// its answer to another input: `git --version` reads none of it,
    /// and what it printed is not returned.
    #[tokio::test]
    async fn a_command_that_succeeds_without_the_whole_of_its_stdin_is_an_error_by_name() {
        let input = vec![b'a'; MORE_THAN_A_PIPE_HOLDS];
        let mut version = Command::new("git");
        version.arg("--version");
        let answered = tokio::time::timeout(GIT_TIMEOUT, version.outcome_given(&input))
            .await
            .expect("git ends");
        let Err(CommandError::WriteStdin { command, error: _ }) = answered else {
            panic!("an answer to another input is no answer");
        };
        assert_eq!(command, "git --version");
    }
}

// Rests on a wait status as Unix makes it, or on `sh`, each test here,
// which Unix alone has. A test that needs neither goes in `tests`, which
// every system builds.
#[cfg(all(test, unix))]
mod unix_tests {
    use std::os::unix::process::ExitStatusExt;

    use super::tests::{ASKED, exited};
    use super::*;

    #[test]
    fn an_ending_under_sudo_that_is_no_code_of_the_script_is_an_error() {
        let killed = CommandOutcome {
            status: ExitStatus::from_raw(9),
            stdout: Vec::new(),
            stderr: b"what it wrote\n".to_vec(),
        };
        let error = read_asked_under_sudo(ASKED, killed).expect_err("a signal ended it");
        assert!(!error.program_not_found(), "{error}");
        for code in [5, 125, 126, 127] {
            let error = read_asked_under_sudo(ASKED, exited(code, "what it wrote\n"))
                .expect_err("no code of it");
            assert!(!error.program_not_found(), "{code}: {error}");
            let message = error.to_string();
            assert!(message.contains(ASKED), "{message}");
            assert!(message.contains("what it wrote"), "{message}");
        }
    }

    /// The script itself, run by `sh` with no `sudo`: each ending is the
    /// code [`read_asked_under_sudo`] reads, and none is 1.
    #[tokio::test]
    async fn the_script_asked_under_sudo_exits_with_a_code_of_its_own_for_each_ending() {
        for (program, args, code) in [
            ("true", vec![], 0),
            ("false", vec![], 2),
            ("sh", vec!["-c", "exit 1"], 2),
            ("sh", vec!["-c", "exit 3"], 4),
            ("sh", vec!["-c", "exit 125"], 4),
            ("sh", vec!["-c", "kill -9 $$"], 4),
            ("exit", vec!["1"], 2),
            ("exec", vec!["false"], 2),
            ("lusid-test-no-such-program", vec![], 3),
            ("/lusid-test-no-such-dir/program", vec![], 3),
        ] {
            let mut cmd = Command::new("sh");
            cmd.arg("-c").arg(ASKED_UNDER_SUDO).arg(program).args(&args);
            let outcome = cmd.outcome().await.expect("sh runs");
            assert_eq!(outcome.status.code(), Some(code), "{program} {args:?}");
        }
    }

    /// A command in a group of its own runs with the interrupt blocked:
    /// the one `sh` sends itself here never ends it. Its starter takes an
    /// interrupt as before.
    #[tokio::test]
    async fn a_command_in_a_group_of_its_own_is_not_ended_by_an_interrupt_and_its_starter_still_takes_one()
     {
        let before = SigSet::thread_get_mask().expect("read this thread's mask");
        assert!(!before.contains(Signal::SIGINT), "the test takes it");

        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("kill -INT $$; echo went on")
            .in_a_group_of_its_own();
        let outcome = cmd.outcome().await.expect("sh runs");

        assert_eq!(outcome.status.code(), Some(0), "{:?}", outcome.status);
        assert_eq!(outcome.stdout, b"went on\n");
        let after = SigSet::thread_get_mask().expect("read this thread's mask");
        assert!(!after.contains(Signal::SIGINT), "the starter takes it");
    }

    /// Regression: pre-fix, `run`/`outcome`/`handle` awaited `child.wait()`
    /// before draining stdout. Any output above the kernel pipe buffer
    /// (64 KiB on Linux) wedged the child on `pipe_write`, which wedged the
    /// parent on `wait`. 256 KiB exceeds the buffer with margin; the outer
    /// `timeout` is the deadlock canary - a successful fix returns
    /// well under it, a regression hits the timeout.
    const LARGE_OUTPUT_BYTES: usize = 256 * 1024;
    const DEADLOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    fn large_stdout_cmd() -> Command {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(format!("head -c {LARGE_OUTPUT_BYTES} /dev/zero"));
        cmd
    }

    #[tokio::test]
    async fn run_drains_stdout_larger_than_pipe_buffer() {
        let mut cmd = large_stdout_cmd();
        let bytes = tokio::time::timeout(DEADLOCK_TIMEOUT, cmd.run())
            .await
            .expect("run must not deadlock on large stdout")
            .expect("run must succeed");
        assert_eq!(bytes.len(), LARGE_OUTPUT_BYTES);
    }

    #[tokio::test]
    async fn outcome_drains_stdout_larger_than_pipe_buffer() {
        let mut cmd = large_stdout_cmd();
        let outcome = tokio::time::timeout(DEADLOCK_TIMEOUT, cmd.outcome())
            .await
            .expect("outcome must not deadlock on large stdout")
            .expect("outcome must succeed");
        assert!(outcome.status.success());
        assert_eq!(outcome.stdout.len(), LARGE_OUTPUT_BYTES);
    }

    #[tokio::test]
    async fn handle_drains_stdout_larger_than_pipe_buffer() {
        let mut cmd = large_stdout_cmd();
        let result = tokio::time::timeout(
            DEADLOCK_TIMEOUT,
            cmd.handle(
                |stdout: &Vec<u8>| Ok::<_, ()>(stdout.len()),
                |_stderr: &Vec<u8>| Ok::<_, ()>(None),
            ),
        )
        .await
        .expect("handle must not deadlock on large stdout")
        .expect("handle must succeed")
        .expect("stdout_handler must succeed");
        assert_eq!(result, LARGE_OUTPUT_BYTES);
    }
}
