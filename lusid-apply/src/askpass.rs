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
//! **Every other `sudo` of the run** has the mark
//! [`ASKPASS_NOTHING`](lusid_cmd::ASKPASS_NOTHING).
//! There the helper answers nothing: it writes no password, says so on
//! stderr and exits 1. It reads no stdin and no terminal, and never waits.
//! `sudo` then runs nothing, runs the helper no second time, writes `sudo:
//! no password was provided` and `sudo: a password is required`, and exits
//! with 1. An empty line would read as a wrong password, which `sudo` asks
//! for three times and logs as three failed attempts.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use secrecy::zeroize::Zeroizing;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStderr, ChildStdin};

use lusid_apply_stdio::LINE_MAX;
use lusid_cmd::{ASKPASS_MARK, ASKPASS_ON_STDIN, Command, CommandError, CommandOutput};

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
/// [`ASKPASS_ON_STDIN`], and answers nothing under any other.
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
}
