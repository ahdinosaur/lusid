//! apt's and dpkg's locks, which another program may hold as an apt
//! operation starts, as PackageKit holds the package lists on a desktop
//! a few minutes old: who holds one, read off `/proc/locks`, and the wait
//! for it to be let go.
//!
//! apt's own wait, `DPkg::Lock::Timeout`, covers dpkg's two locks alone:
//! with apt 3.0.4, `apt-get update` fails at once on a lists lock another
//! process holds, and `apt-get install` on an archives lock, whatever the
//! option says. So the wait is lusid's, for every lock, and the worker
//! reads `/proc/locks`, which every user may: the lock files are root's,
//! and the worker may be another user.

// Off Linux no worker runs and no `/proc/locks` is there, so only the
// look's reading of this machine is built there.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::fmt::{self, Display};
use std::time::Duration;

use thiserror::Error;
use tokio::time::Instant;

/// The lock `apt-get update` takes on the package lists.
pub const LISTS: &str = "/var/lib/apt/lists/lock";

/// dpkg's lock for a frontend, which `apt-get install` takes first.
pub const DPKG_FRONTEND: &str = "/var/lib/dpkg/lock-frontend";

/// dpkg's own lock, which `apt-get install` takes beside its frontend's.
pub const DPKG: &str = "/var/lib/dpkg/lock";

/// The lock `apt-get install` takes on the packages it downloads.
pub const ARCHIVES: &str = "/var/cache/apt/archives/lock";

/// How long an apt operation waits, in all, for its locks to be let go.
pub(crate) const BOUND: Duration = Duration::from_secs(600);

/// How often a wait looks again.
pub(crate) const INTERVAL: Duration = Duration::from_secs(1);

/// One of an operation's locks, and who holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// The lock file, as one of this module's constants names it.
    pub lock: &'static str,
    /// Who holds it.
    pub by: Holder,
}

/// Who holds a lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    /// A process, by its id, and its name where it could be read.
    Process { pid: u32, name: Option<String> },

    /// An open file description's lock, which no one process owns.
    OpenFile,
}

impl Display for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} is held by ", self.lock)?;
        match &self.by {
            Holder::Process {
                pid,
                name: Some(name),
            } => write!(f, "process {pid} ({name})"),
            Holder::Process { pid, name: None } => write!(f, "process {pid}"),
            Holder::OpenFile => write!(f, "an open file description, which no one process owns"),
        }
    }
}

/// Why lusid could not read who holds apt's locks. The machine is at
/// fault, not the plan: the message says what could not be read.
#[derive(Error, Debug)]
pub enum LockError {
    /// A lock file that is there and could not be read for its device and inode.
    #[error("failed to read the lock file {lock}: {error}")]
    Stat {
        lock: &'static str,
        #[source]
        error: std::io::Error,
    },

    /// `/proc/locks` could not be read, as where no `/proc` is mounted.
    #[error("failed to read /proc/locks: {0}")]
    ProcLocks(#[source] std::io::Error),

    /// A line of a lock that may stop apt's, in a form lusid does not read.
    #[error("a line of /proc/locks lusid does not read: {line:?}")]
    ProcLocksLine { line: String },
}

/// Why a wait for the locks ended the operation.
#[derive(Error, Debug)]
pub(crate) enum WaitError<E> {
    /// Another program held one of the locks for the whole of the bound.
    #[error("{held}, after a wait of {bound:?} for apt's locks")]
    StillHeld { held: Held, bound: Duration },

    /// The locks could not be read off the machine.
    #[error("failed to read who holds apt's locks: {0}")]
    Lock(#[from] LockError),

    /// The command failed, with no lock held once it had.
    #[error("the command failed: {0}")]
    Run(E),
}

/// A lock `/proc/locks` lists that stops apt from taking one of its own:
/// a POSIX or an OFD lock, each taken by `fcntl` as apt's is. A `flock`
/// lock does not, on Linux, and a process blocked on a lock holds nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Taken {
    /// `None` for an OFD lock, which no one process owns.
    pid: Option<u32>,
    major: u64,
    minor: u64,
    inode: u64,
}

/// A lock file, by the device and the inode `/proc/locks` names it by.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LockFile {
    lock: &'static str,
    major: u64,
    minor: u64,
    inode: u64,
}

/// The locks of `proc_locks`, the text of `/proc/locks`, that stop apt's.
/// Its form is in `proc_locks(5)`: `1: POSIX  ADVISORY  WRITE 945
/// fe:01:131294 0 EOF`, the device's major and minor in hex, and `->`
/// after the ordinal for a process blocked on the lock.
fn taken(proc_locks: &str) -> Result<Vec<Taken>, LockError> {
    let mut taken = Vec::new();
    for line in proc_locks.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if !matches!(words.get(1), Some(&"POSIX" | &"OFDLCK")) {
            continue;
        }
        let refused = || LockError::ProcLocksLine {
            line: line.to_owned(),
        };
        let [_, _, _, _, pid, place, ..] = words[..] else {
            return Err(refused());
        };
        let pid = match pid {
            "-1" => None,
            pid => Some(pid.parse().map_err(|_| refused())?),
        };
        let [major, minor, inode] = place.split(':').collect::<Vec<_>>()[..] else {
            return Err(refused());
        };
        taken.push(Taken {
            pid,
            major: u64::from_str_radix(major, 16).map_err(|_| refused())?,
            minor: u64::from_str_radix(minor, 16).map_err(|_| refused())?,
            inode: inode.parse().map_err(|_| refused())?,
        });
    }
    Ok(taken)
}

/// The first of `files` that one of `taken` holds, and who holds it.
fn first_held(files: &[LockFile], taken: &[Taken]) -> Option<(&'static str, Option<u32>)> {
    files.iter().find_map(|file| {
        taken
            .iter()
            .find(|taken| {
                (taken.major, taken.minor, taken.inode) == (file.major, file.minor, file.inode)
            })
            .map(|taken| (file.lock, taken.pid))
    })
}

/// Who holds the first of `locks` that is held, read off this machine.
/// A lock file that is not there is held by nobody.
///
/// Note(cc): a lock is found by the device `stat` gives its file. Where a
/// file system gives `stat` another device than `/proc/locks` names, as a
/// btrfs subvolume may (not checked), no lock is seen held, and the
/// command fails at once as apt's own does. Trigger: an apt item that
/// fails on a held lock with no wait line before it.
#[cfg(target_os = "linux")]
pub(crate) fn look(locks: &[&'static str]) -> Result<Option<Held>, LockError> {
    use std::os::unix::fs::MetadataExt;

    use nix::sys::stat::{major, minor};

    let mut files = Vec::new();
    for &lock in locks {
        match std::fs::metadata(lock) {
            Ok(metadata) => files.push(LockFile {
                lock,
                major: major(metadata.dev()),
                minor: minor(metadata.dev()),
                inode: metadata.ino(),
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(LockError::Stat { lock, error }),
        }
    }
    if files.is_empty() {
        return Ok(None);
    }
    let proc_locks = std::fs::read_to_string("/proc/locks").map_err(LockError::ProcLocks)?;
    let taken = taken(&proc_locks)?;
    Ok(first_held(&files, &taken).map(|(lock, pid)| Held {
        lock,
        by: match pid {
            Some(pid) => Holder::Process {
                pid,
                name: process_name(pid),
            },
            None => Holder::OpenFile,
        },
    }))
}

/// Off Linux no worker runs, so nothing holds a lock lusid waits on.
#[cfg(not(target_os = "linux"))]
pub(crate) fn look(_locks: &[&'static str]) -> Result<Option<Held>, LockError> {
    Ok(None)
}

/// A process's name, as `/proc/<pid>/comm` holds it. A process that has
/// ended since it was listed has none.
fn process_name(pid: u32) -> Option<String> {
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(comm.trim_end_matches('\n').to_owned())
}

/// Run `run` once `look` finds none of the operation's locks held, and
/// again where it failed and `look` finds one held by then: another
/// program took it as `run` began. `say` is told of each holder the wait
/// meets, once. The wait gives up where it has waited `bound` in all,
/// with the lock and who holds it.
///
/// Each run after the first comes after a wait of `interval`, or of what
/// is left of `bound` where less is left, which then gives up at its
/// next look. So the runs are bounded by `bound` too.
pub(crate) async fn run_when_let_go<E, Run, Say>(
    mut look: impl FnMut() -> Result<Option<Held>, LockError>,
    mut run: impl FnMut() -> Run,
    mut say: impl FnMut(Held) -> Say,
    bound: Duration,
    interval: Duration,
) -> Result<(), WaitError<E>>
where
    Run: Future<Output = Result<(), E>>,
    Say: Future<Output = ()>,
{
    let mut left = bound;
    let mut held = None;
    loop {
        left = wait(&mut look, &mut say, held, left, bound, interval).await?;
        match run().await {
            Ok(()) => return Ok(()),
            Err(error) => match look()? {
                None => return Err(WaitError::Run(error)),
                // Another program took a lock as the command began.
                Some(now) => held = Some(now),
            },
        }
    }
}

/// Wait until `look` finds none of the locks held, starting from `held`
/// where a look has just found one, with `left` of the `bound` to wait.
/// Returns what is left of it.
async fn wait<E, Say: Future<Output = ()>>(
    look: &mut impl FnMut() -> Result<Option<Held>, LockError>,
    say: &mut impl FnMut(Held) -> Say,
    mut held: Option<Held>,
    left: Duration,
    bound: Duration,
    interval: Duration,
) -> Result<Duration, WaitError<E>> {
    let start = Instant::now();
    let mut said: Option<Held> = None;
    loop {
        let now = match held.take() {
            Some(now) => now,
            None => match look()? {
                Some(now) => now,
                None => return Ok(left.saturating_sub(start.elapsed())),
            },
        };
        let waited = start.elapsed();
        if waited >= left {
            return Err(WaitError::StillHeld { held: now, bound });
        }
        if said.as_ref() != Some(&now) {
            say(now.clone()).await;
            said = Some(now);
        }
        tokio::time::sleep(interval.min(left - waited)).await;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn posix(pid: u32, inode: u64) -> Taken {
        Taken {
            pid: Some(pid),
            major: 0xfe,
            minor: 0x01,
            inode,
        }
    }

    #[test]
    fn a_posix_lock_is_taken_by_its_process_on_its_device_and_inode() {
        let text = "1: POSIX  ADVISORY  WRITE 945 fe:01:131294 0 EOF\n";
        assert_eq!(taken(text).unwrap(), [posix(945, 131294)]);
    }

    #[test]
    fn an_ofd_lock_is_taken_by_no_one_process() {
        let text = "8: OFDLCK ADVISORY  WRITE -1 08:01:8713209 128 191\n";
        assert_eq!(
            taken(text).unwrap(),
            [Taken {
                pid: None,
                major: 8,
                minor: 1,
                inode: 8713209,
            }]
        );
    }

    #[test]
    fn a_process_blocked_on_a_lock_and_a_flock_lock_hold_nothing_apt_waits_on() {
        let text = "\
1: FLOCK  ADVISORY  WRITE 1419 fe:01:75 0 EOF
2: POSIX  ADVISORY  WRITE 1409 fe:01:75 0 EOF
2: -> POSIX  ADVISORY  WRITE 1413 fe:01:75 0 EOF
";
        assert_eq!(taken(text).unwrap(), [posix(1409, 75)]);
    }

    #[test]
    fn a_short_line_of_a_posix_lock_is_refused_by_the_line() {
        let text = "1: POSIX  ADVISORY  WRITE 945\n";
        assert!(matches!(
            taken(text),
            Err(LockError::ProcLocksLine { line }) if line == text.trim_end()
        ));
    }

    #[test]
    fn a_line_of_a_posix_lock_that_does_not_read_is_refused_by_the_line() {
        let text = "1: POSIX  ADVISORY  WRITE 945 fe01:131294 0 EOF\n";
        assert!(matches!(
            taken(text),
            Err(LockError::ProcLocksLine { line }) if line == text.trim_end()
        ));
    }

    #[test]
    fn a_lock_is_held_on_its_own_device_and_inode_and_the_first_of_the_files_is_named() {
        let file = |lock, minor, inode| LockFile {
            lock,
            major: 0xfe,
            minor,
            inode,
        };
        let files = [file(DPKG_FRONTEND, 1, 10), file(DPKG, 1, 11)];
        assert_eq!(
            first_held(&files, &[posix(5, 10)]),
            Some((DPKG_FRONTEND, Some(5)))
        );
        // The same inode on another device is another file.
        let other_device = Taken {
            minor: 2,
            ..posix(5, 10)
        };
        assert_eq!(first_held(&files, &[other_device]), None);
        assert_eq!(
            first_held(&files, &[posix(7, 11), posix(5, 10)]),
            Some((DPKG_FRONTEND, Some(5)))
        );
    }

    fn held_by(pid: u32) -> Held {
        Held {
            lock: LISTS,
            by: Holder::Process {
                pid,
                name: Some("packagekitd".into()),
            },
        }
    }

    /// A machine whose locks `look` reads off a script, one answer a look,
    /// and nobody once it runs out.
    struct Machine {
        looks: RefCell<Vec<Option<Held>>>,
        runs: RefCell<Vec<Result<(), &'static str>>>,
        ran: RefCell<usize>,
        said: RefCell<Vec<Held>>,
    }

    impl Machine {
        fn new(looks: Vec<Option<Held>>, runs: Vec<Result<(), &'static str>>) -> Self {
            Machine {
                looks: RefCell::new(looks.into_iter().rev().collect()),
                runs: RefCell::new(runs.into_iter().rev().collect()),
                ran: RefCell::new(0),
                said: RefCell::new(Vec::new()),
            }
        }

        async fn go(&self, bound: Duration) -> Result<(), WaitError<&'static str>> {
            run_when_let_go(
                || Ok(self.looks.borrow_mut().pop().flatten()),
                || {
                    *self.ran.borrow_mut() += 1;
                    let ran = self.runs.borrow_mut().pop().unwrap_or(Ok(()));
                    async move { ran }
                },
                |held| {
                    self.said.borrow_mut().push(held);
                    async {}
                },
                bound,
                Duration::from_millis(1),
            )
            .await
        }
    }

    #[tokio::test]
    async fn a_command_runs_at_once_where_no_lock_is_held() {
        let machine = Machine::new(vec![], vec![]);
        machine.go(Duration::from_secs(5)).await.unwrap();
        assert_eq!(*machine.ran.borrow(), 1);
        assert!(machine.said.borrow().is_empty());
    }

    #[tokio::test]
    async fn a_command_waits_while_a_lock_is_held_saying_each_holder_once() {
        let looks = vec![Some(held_by(1)), Some(held_by(1)), Some(held_by(2)), None];
        let machine = Machine::new(looks, vec![]);
        machine.go(Duration::from_secs(5)).await.unwrap();
        assert_eq!(*machine.ran.borrow(), 1);
        assert_eq!(*machine.said.borrow(), [held_by(1), held_by(2)]);
    }

    #[tokio::test]
    async fn a_wait_gives_up_after_its_bound_naming_the_lock_and_its_holder_and_runs_nothing() {
        let looks = vec![Some(held_by(1)); 10_000];
        let machine = Machine::new(looks, vec![]);
        let error = machine.go(Duration::from_millis(20)).await.unwrap_err();
        assert!(matches!(&error, WaitError::StillHeld { held, .. } if *held == held_by(1)));
        assert_eq!(
            error.to_string(),
            "/var/lib/apt/lists/lock is held by process 1 (packagekitd), after a wait of 20ms for apt's locks"
        );
        assert_eq!(*machine.ran.borrow(), 0);
    }

    #[tokio::test]
    async fn a_command_that_failed_as_another_program_took_a_lock_runs_again_once_it_is_let_go() {
        let looks = vec![None, Some(held_by(1)), None];
        let machine = Machine::new(looks, vec![Err("could not get lock")]);
        machine.go(Duration::from_secs(5)).await.unwrap();
        assert_eq!(*machine.ran.borrow(), 2);
        assert_eq!(*machine.said.borrow(), [held_by(1)]);
    }

    #[tokio::test]
    async fn a_command_that_failed_with_no_lock_held_fails_by_its_own_error() {
        let machine = Machine::new(vec![], vec![Err("no such package")]);
        let error = machine.go(Duration::from_secs(5)).await.unwrap_err();
        assert!(matches!(error, WaitError::Run("no such package")));
        assert_eq!(*machine.ran.borrow(), 1);
    }

    #[tokio::test]
    async fn a_command_that_fails_while_a_lock_flaps_runs_no_more_than_its_bound_allows() {
        // Each look after a failure finds the lock held, and the next one finds it let go.
        let looks = (0..10_000).flat_map(|_| [None, Some(held_by(1))]).collect();
        let runs = vec![Err("could not get lock"); 10_000];
        let machine = Machine::new(looks, runs);
        let error = machine.go(Duration::from_millis(20)).await.unwrap_err();
        assert!(matches!(error, WaitError::StillHeld { .. }));
        assert!(*machine.ran.borrow() <= 21, "ran {}", machine.ran.borrow());
    }

    /// `/proc/locks` names a device in hex, where `stat` gives a number.
    // Rests on `/proc/locks`, which Linux alone has.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_look_names_the_process_that_holds_a_lock_on_a_file_by_fcntl_and_nobody_where_none_does() {
        use nix::fcntl::{FcntlArg, fcntl};
        use nix::libc;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let file = std::fs::File::create(&path).unwrap();
        let lock: &'static str = Box::leak(path.to_str().unwrap().to_owned().into_boxed_str());
        let missing: &'static str = Box::leak(
            dir.path()
                .join("missing")
                .to_str()
                .unwrap()
                .to_owned()
                .into_boxed_str(),
        );

        assert_eq!(look(&[missing, lock]).unwrap(), None);

        // A write lock on the whole file, as apt takes one.
        let whole = libc::flock {
            l_type: libc::F_WRLCK as libc::c_short,
            l_whence: libc::SEEK_SET as libc::c_short,
            l_start: 0,
            l_len: 0,
            l_pid: 0,
        };
        fcntl(&file, FcntlArg::F_SETLK(&whole)).unwrap();

        let held = look(&[missing, lock]).unwrap().unwrap();
        assert_eq!(held.lock, lock);
        assert!(
            matches!(held.by, Holder::Process { pid, name: Some(_) } if pid == std::process::id()),
            "{held:?}"
        );
    }

    #[tokio::test]
    async fn a_look_that_fails_ends_the_wait_by_its_error() {
        let error = run_when_let_go(
            || Err(LockError::ProcLocks(std::io::Error::other("no /proc"))),
            || async { Ok::<(), ()>(()) },
            |_| async {},
            Duration::from_secs(5),
            Duration::from_millis(1),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, WaitError::Lock(LockError::ProcLocks(_))));
    }
}
