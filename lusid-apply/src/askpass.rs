//! The worker as the helper `sudo` asks for a password.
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
//! The helper answers nothing: it writes no password, says so on stderr
//! and exits 1. It reads no stdin and no terminal, and never waits. Seen
//! with sudo 1.9.16p2: `sudo` then runs nothing, runs the helper no second
//! time, writes `sudo: no password was provided` and `sudo: a password is
//! required`, and exits 1, as it does under `-n`. An empty line would read
//! as a wrong password, which `sudo` asks for three times and logs as
//! three failed attempts.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use thiserror::Error;

use lusid_cmd::ASKPASS_MARK;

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
fn helper(pid: u32) -> PathBuf {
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
pub fn asked_by_sudo(mark: Option<OsString>, args: &[OsString]) -> Option<i32> {
    mark?;
    // A stderr that has gone changes no exit: `eprintln!` would panic.
    let mut stderr = std::io::stderr().lock();
    Some(match args {
        [prompt] => {
            let _ = writeln!(
                stderr,
                "lusid-apply: sudo asked for a password, and a run of lusid has none to give (sudo's prompt: `{}`)",
                prompt.to_string_lossy().trim_end()
            );
            1
        }
        _ => {
            let _ = writeln!(
                stderr,
                "lusid-apply: `{ASKPASS_MARK}` is set, which says `sudo` started this as its askpass helper, and `sudo` hands a helper its prompt as the one argument: {} were given. Take `{ASKPASS_MARK}` out of the environment to start a worker.",
                args.len()
            );
            2
        }
    })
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
