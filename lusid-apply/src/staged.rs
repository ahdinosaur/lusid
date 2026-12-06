//! What a way in staged for one run alone: its copy of the project, its
//! secrets and its change set, in one directory of the run's own. The run
//! is its worker's, and may outlive the `lusid` that staged for it, so the
//! worker gives the directory back itself: it removes it at the run's end,
//! however the run ended. See the crate README, "What was staged for a
//! run".
//!
//! The directory is one of the stage beside the worker's own file
//! ([`staged_for`]). The worker may run as root, and is told the one name
//! of the directory, never a path: it builds the path itself, so no path on
//! a command line says what it removes.
//!
//! A lock says whose a directory is, `flock`'s, and nothing else does: no
//! mark is written. A start holds its directory from the making, through a
//! process of its session ([`Holder`]), and the run's worker holds it to
//! the end of its process ([`Staged`]). Each holds the lock shared, so the
//! worker takes it while the start still holds it, and no instant has the
//! directory held by nobody. A directory nobody holds is nobody's: a
//! killed run's, or one of a start that was ended. The next run to begin
//! on the machine removes it ([`Staged::clear_left`]).
//!
//! One lock of the stage, on the directory that holds each run's, is held
//! where a directory is made, where a worker takes its own and where an
//! unheld one is removed. So no run removes a directory in the instant
//! before its start holds it, and no worker takes one that is being
//! removed.

use std::{
    ffi::OsStr,
    fs::{self, DirBuilder, File, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Component, Path, PathBuf},
};

use thiserror::Error;
use tracing::{debug, warn};

/// The directory beside the worker that a way stages into.
const STAGE: &str = "stage";

/// The directory of the stage that holds one directory for each run.
const RUNS: &str = "runs";

/// The directory of the stage beside `worker` that holds one directory for
/// each run. `None` for a `worker` that names no file in a directory.
fn runs_beside(worker: &Path) -> Option<PathBuf> {
    Some(worker.parent()?.join(STAGE).join(RUNS))
}

/// Whether `name` is one part of a path, which names one thing in a
/// directory: no path, no `.` or `..`, and nothing with a `/` in it.
fn is_one_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(part)), None) if part == OsStr::new(name)
    )
}

/// The directory a way stages one run's files in, for the worker at
/// `worker`: `stage/runs/<start>` beside the worker's own file, where
/// `start` is a name of the one start, a word with no `/`. The way and the
/// worker both read it here, so the worker takes what the way staged.
///
/// # Panics
///
/// Where `worker` names no file in a directory, which no way's worker
/// path does.
pub fn staged_for(worker: &Path, start: &str) -> PathBuf {
    debug_assert!(
        is_one_name(start),
        "a start's name is one part of a path: {start:?}"
    );
    runs_beside(worker)
        .expect("a worker's path names a file in a directory")
        .join(start)
}

/// Why a run's directory is not made, or not taken. Nothing was removed.
#[derive(Error, Debug)]
pub enum StagedError {
    /// The worker cannot say where its own file is, so it knows no stage.
    /// A fault of the machine: the message holds the system's own words.
    #[error("where this worker's own file is cannot be read, so it knows no stage: {0}")]
    NoWorkerPath(#[source] io::Error),

    /// What the command line gave is not one part of a path, so it names
    /// no directory of one run. Start the worker through `lusid`, which
    /// names the directory.
    #[error(
        "{told:?} is not the one name of a run's directory in the stage beside this worker: nothing was removed, and no run begins"
    )]
    NotAName {
        /// What the command line named.
        told: String,
    },

    /// The stage beside the worker is not one: `stage` or `runs` in the
    /// worker's directory is missing, is no directory, is a link, or could
    /// not be made for a start.
    #[error(
        "the stage beside this worker, {}, is no directory of its own: {source}: nothing was removed, and no run begins",
        runs.display()
    )]
    NoStage {
        /// The directory that would hold each run's directory.
        runs: PathBuf,

        /// What the system said, or which of the two is no directory.
        #[source]
        source: io::Error,
    },

    /// The directory could not be made for a start: its name is taken, or
    /// the stage cannot be written.
    #[error("the directory of this run, {}, cannot be made: {source}", dir.display())]
    Make {
        /// The run's directory.
        dir: PathBuf,

        /// What the system said.
        #[source]
        source: io::Error,
    },

    /// The directory could not be taken: it is not there, a link stands
    /// under its name, or its lock is refused. One that is not there was
    /// removed by what held it for a start that was ended, or was never
    /// made: start the run again.
    #[error(
        "the directory staged for this run, {}, cannot be taken: {source}: nothing was removed, and no run begins",
        dir.display()
    )]
    Take {
        /// The run's directory.
        dir: PathBuf,

        /// What the system said.
        #[source]
        source: io::Error,
    },
}

/// The directory that holds each run's directory in the stage beside
/// `worker`, as the disk has it: the worker's own directory with every
/// link in it followed, then `stage/runs` by those two names, neither a
/// link. So a name in it is one name in the stage, and no link of the
/// stage leads a removal elsewhere. With `make`, each of the two that is
/// missing is made first.
fn runs_on_disk(worker: &Path, make: bool) -> Result<PathBuf, StagedError> {
    let found = || -> io::Result<PathBuf> {
        let beside = worker.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "the worker's path names no file in a directory",
            )
        })?;
        let stage = fs::canonicalize(beside)?.join(STAGE);
        let runs = stage.join(RUNS);
        for dir in [&stage, &runs] {
            if make {
                match fs::create_dir(dir) {
                    Ok(()) => {}
                    // One that is there is left as it is, and checked
                    // below.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
            }
            if !fs::symlink_metadata(dir)?.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!("{} is no directory, or is a link", dir.display()),
                ));
            }
        }
        Ok(runs)
    };
    found().map_err(|source| StagedError::NoStage {
        runs: runs_beside(worker).unwrap_or_default(),
        source,
    })
}

/// The stage's lock, held: on the directory that holds each run's. What
/// makes a run's directory, takes one or removes one nobody holds is
/// handed this, so none of the three is done without it. It is given back
/// when this is dropped.
struct StageLock(#[expect(dead_code, reason = "held for its lock, and never read")] File);

/// Take the stage's lock, on `runs`, and wait for it. It is held for an
/// instant only: no holder of it waits on anything but the disk.
fn lock_stage(runs: &Path) -> io::Result<StageLock> {
    let stage = File::open(runs)?;
    stage.lock()?;
    Ok(StageLock(stage))
}

/// Open the run's directory `dir`, which is a directory itself and no link
/// to one.
fn open(dir: &Path) -> io::Result<File> {
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "what stands under its name is no directory",
        ));
    }
    File::open(dir)
}

/// Hold `opened`, the run's directory `dir` as it was opened: take its
/// lock, shared, and look that the name still leads to it. A directory
/// that was removed in between is still locked with no error, so the look
/// is what refuses it. Under the stage's lock nothing of lusid's removes
/// it in between, and the look also catches what takes no such lock.
fn hold(dir: &Path, opened: File, _stage: &StageLock) -> io::Result<File> {
    match opened.try_lock_shared() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "another process holds its lock alone",
            ));
        }
        Err(TryLockError::Error(source)) => return Err(source),
    }
    if !leads_to(dir, &opened)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "it was removed as it was taken",
        ));
    }
    Ok(opened)
}

/// Whether the name `dir` leads to the directory `held` is: one thing on
/// the disk, and no link.
fn leads_to(dir: &Path, held: &File) -> io::Result<bool> {
    let held = held.metadata()?;
    match fs::symlink_metadata(dir) {
        Ok(found) => Ok(found.is_dir() && found.dev() == held.dev() && found.ino() == held.ino()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The line what holds the directory `name` for a start writes on its
/// stdout once the directory is made and held, with no line end: one JSON
/// value, as everything the worker writes there is. The start that asked
/// reads it here too, and stages nothing before it has.
pub fn held_line(name: &str) -> String {
    serde_json::json!({ "held": name }).to_string()
}

/// What holds a run's directory for its start: it makes the directory, and
/// holds its lock until the start lets go, or is ended. A way in keeps one
/// as a process of its session on the run's machine, which goes when the
/// session does.
#[derive(Debug)]
pub struct Holder {
    dir: PathBuf,

    /// The directory, open, with the lock that says a start holds it.
    held: File,
}

impl Holder {
    /// Make the directory `name` in the stage beside this worker's own
    /// file, for the user this is run as alone, and hold it. Refused where
    /// the name is taken: no two starts share a directory.
    pub fn make(name: &str) -> Result<Self, StagedError> {
        let worker = std::env::current_exe().map_err(StagedError::NoWorkerPath)?;
        Self::make_beside(name, &worker)
    }

    /// [`make`](Self::make), for a worker whose own file is `worker`.
    fn make_beside(name: &str, worker: &Path) -> Result<Self, StagedError> {
        if !is_one_name(name) {
            return Err(StagedError::NotAName {
                told: name.to_owned(),
            });
        }
        let runs = runs_on_disk(worker, true)?;
        let dir = runs.join(name);
        // Made and held under the stage's lock, so no run that begins
        // finds it made and not yet held.
        let make = || -> io::Result<File> {
            let stage = lock_stage(&runs)?;
            DirBuilder::new().mode(0o700).create(&dir)?;
            hold(&dir, File::open(&dir)?, &stage)
        };
        match make() {
            Ok(held) => Ok(Holder { dir, held }),
            Err(source) => Err(StagedError::Make { dir, source }),
        }
    }

    /// Let the directory go, as the start does that held it: where no
    /// worker holds it, remove it, with all that was staged in it, since
    /// no run will. Where the run's worker holds it, it is the run's, which
    /// removes it at its end. It cannot fail a run, so it logs what goes
    /// wrong: the next run to begin on the machine then removes the
    /// directory.
    pub fn let_go(self) {
        let Some(runs) = self.dir.parent() else {
            return;
        };
        let dir = self.dir.display();
        let _stage = match lock_stage(runs) {
            Ok(stage) => stage,
            Err(error) => {
                warn!(%error, %dir, "the stage's lock cannot be taken, so a start's directory is left");
                return;
            }
        };
        // Tried on the descriptor that holds the lock shared: a try on
        // another of this process's own is always refused, against that
        // shared lock. Where it is refused the shared lock is lost, which
        // is no loss to a holder that is ending.
        match self.held.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                debug!(%dir, "the run's worker holds what was staged for it");
                return;
            }
            Err(TryLockError::Error(error)) => {
                warn!(%error, %dir, "a start's directory cannot be locked, and is left");
                return;
            }
        }
        // A run that ended has removed it already.
        match leads_to(&self.dir, &self.held) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                warn!(%error, %dir, "a start's directory cannot be read, and is left");
                return;
            }
        }
        match fs::remove_dir_all(&self.dir) {
            Ok(()) => debug!(%dir, "removed what a start staged for a run that never began"),
            Err(error) => warn!(%error, %dir, "what a start staged cannot be removed"),
        }
    }
}

/// The directory that was staged for this run alone, held by this run
/// until it is given back.
///
/// Note(cc): the name is checked once, as the directory is taken, and is
/// looked up again where it is removed. Whoever owns the stage can swap a
/// part of that path for a link in between. Over SSH that owner may already
/// run the worker as root, so the check guards against a wrong name, and is
/// no wall between two users. Trigger to remove through the held directory
/// instead: a stage whose owner is not trusted with root.
///
/// Note(cc): the lock is shared, so a second worker told the same name
/// takes the directory too, and each removes it at its end. `lusid` names
/// a directory for one start and starts one worker over it. Trigger to tell
/// a worker's hold from a start's: a way in that starts two workers over
/// one directory.
#[derive(Debug)]
pub struct Staged {
    dir: PathBuf,

    /// The directory, open, with the lock that says this run is in flight.
    held: File,
}

impl Staged {
    /// Take the directory `name` in the stage beside this worker's own
    /// file, which the command line says was staged for this run, as this
    /// run's own: hold its lock. Refused where `name` is not one part of a
    /// path, and where no directory stands under it.
    pub fn take(name: &str) -> Result<Self, StagedError> {
        let worker = std::env::current_exe().map_err(StagedError::NoWorkerPath)?;
        Self::take_beside(name, &worker)
    }

    /// [`take`](Self::take), for a worker whose own file is `worker`.
    fn take_beside(name: &str, worker: &Path) -> Result<Self, StagedError> {
        if !is_one_name(name) {
            return Err(StagedError::NotAName {
                told: name.to_owned(),
            });
        }
        let runs = runs_on_disk(worker, false)?;
        let dir = runs.join(name);
        // Under the stage's lock, so no run that begins and no start that
        // lets go removes the directory between its opening and its lock.
        let take = || -> io::Result<File> {
            let stage = lock_stage(&runs)?;
            hold(&dir, open(&dir)?, &stage)
        };
        match take() {
            Ok(held) => Ok(Staged { dir, held }),
            Err(source) => Err(StagedError::Take { dir, source }),
        }
    }

    /// Remove each directory of this stage that nobody holds: a killed
    /// run gives nothing back, and neither does a start that was ended
    /// before its worker began. A directory whose run is in flight is
    /// left, and so is one a start still holds. It cannot fail this run,
    /// so it logs what goes wrong.
    pub fn clear_left(&self) {
        let Some(runs) = self.dir.parent() else {
            return;
        };
        let stage = match lock_stage(runs) {
            Ok(stage) => stage,
            Err(error) => {
                warn!(%error, runs = %runs.display(), "the stage's lock cannot be taken, so what nobody holds is left");
                return;
            }
        };
        let entries = match fs::read_dir(runs) {
            Ok(entries) => entries,
            Err(error) => {
                warn!(%error, runs = %runs.display(), "what nobody holds of the stage cannot be listed");
                return;
            }
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if dir == self.dir {
                continue;
            }
            match clear_if_unheld(&dir, &stage) {
                Ok(true) => {
                    debug!(dir = %dir.display(), "removed what was staged for a run and nobody holds")
                }
                Ok(false) => {}
                // A run that ends removes its own, under no lock of the
                // stage.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    warn!(%error, dir = %dir.display(), "what nobody holds of the stage cannot be removed");
                }
            }
        }
    }

    /// Give the directory back: remove it, with all that was staged in it.
    /// The lock is held until it is gone. It cannot fail the run, whose
    /// ending is already written, so it logs what goes wrong: the next run
    /// to begin on the machine then removes it.
    pub fn give_back(self) {
        if let Err(error) = fs::remove_dir_all(&self.dir) {
            warn!(%error, dir = %self.dir.display(), "what was staged for this run cannot be removed");
        }
        drop(self.held);
    }
}

/// Remove `dir` where nobody holds its lock, and say whether it was
/// removed. Under the stage's lock, so no start is making it and no worker
/// is taking it meanwhile.
fn clear_if_unheld(dir: &Path, _stage: &StageLock) -> io::Result<bool> {
    // What is no directory is none of a run's: a link is not followed.
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Ok(false);
    }
    let held = File::open(dir)?;
    match held.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(false),
        Err(TryLockError::Error(source)) => return Err(source),
    }
    if !leads_to(dir, &held)? {
        return Ok(false);
    }
    fs::remove_dir_all(dir)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory with a worker's file in it, and the stage's
    /// directory of runs beside that.
    fn machine() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::TempDir::new().expect("create the temp dir");
        // The temp dir may itself be reached through a link.
        let root = fs::canonicalize(dir.path()).expect("the temp dir is there");
        let worker = root.join("lusid-apply");
        fs::write(&worker, "").expect("write the worker's file");
        let runs = root.join("stage").join("runs");
        fs::create_dir_all(&runs).expect("make the stage");
        (dir, worker, runs)
    }

    /// Stage one file into the run's directory `dir`, which is there.
    fn stage_into(dir: &Path) {
        fs::create_dir_all(dir.join("secrets")).expect("make the secrets' directory");
        fs::write(dir.join("secrets").join("api_token.age"), "sealed").expect("stage a file");
    }

    /// A directory staged for the run `start`, which holds one file and
    /// which nobody holds.
    fn staged(runs: &Path, start: &str) -> PathBuf {
        let dir = runs.join(start);
        stage_into(&dir);
        dir
    }

    /// The names of what stands in `dir`, in order.
    fn holds(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read the directory")
            .map(|entry| entry.expect("read an entry").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_way_and_the_worker_name_one_directory_for_a_start() {
        assert_eq!(
            staged_for(Path::new("/var/lib/lusid/lusid-apply"), "7-1"),
            Path::new("/var/lib/lusid/stage/runs/7-1")
        );
    }

    #[test]
    fn a_run_takes_the_directory_staged_for_it_writes_nothing_into_it_and_removes_it_whole_as_it_gives_it_back()
     {
        let (_dir, worker, runs) = machine();
        let dir = staged(&runs, "a");

        let taken = Staged::take_beside("a", &worker).expect("the directory is taken");
        assert_eq!(holds(&dir), ["secrets"], "no mark is written");
        assert!(dir.join("secrets").join("api_token.age").exists());

        taken.give_back();
        assert!(!dir.exists(), "the run's directory is gone");
        assert!(runs.exists(), "the stage stays");
    }

    #[test]
    fn a_name_that_is_not_one_part_of_a_path_is_refused_and_so_is_one_no_directory_stands_under_and_nothing_is_removed()
     {
        let (scratch, worker, runs) = machine();
        let root = fs::canonicalize(scratch.path()).unwrap();
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(elsewhere.join("kept")).unwrap();
        let inside = staged(&runs, "a");
        // A link that stands where a run's directory would, and a file.
        std::os::unix::fs::symlink(&elsewhere, runs.join("link")).unwrap();
        fs::write(runs.join("a-file"), "").unwrap();

        let not_a_name = [
            runs.join("a").to_string_lossy().into_owned(),
            "/".to_owned(),
            String::new(),
            ".".to_owned(),
            "..".to_owned(),
            "a/".to_owned(),
            "a/secrets".to_owned(),
            "a/..".to_owned(),
            "../runs/a".to_owned(),
            "./a".to_owned(),
        ];
        for told in not_a_name {
            for refused in [
                Staged::take_beside(&told, &worker).map(drop),
                Holder::make_beside(&told, &worker).map(drop),
            ] {
                let error = refused.expect_err("the name is refused");
                assert!(
                    matches!(error, StagedError::NotAName { .. }),
                    "{told:?}: {error:?}"
                );
            }
        }
        // One name each, under which no directory of a run stands.
        for told in ["missing", "link", "a-file"] {
            let error = Staged::take_beside(told, &worker).expect_err("the name is refused");
            assert!(
                matches!(error, StagedError::Take { .. }),
                "{told:?}: {error:?}"
            );
        }

        assert!(elsewhere.join("kept").exists(), "nothing was removed");
        assert_eq!(
            holds(&runs),
            ["a", "a-file", "link"],
            "and nothing was made"
        );
        assert_eq!(holds(&inside), ["secrets"]);
    }

    #[test]
    fn a_stage_that_is_a_link_or_whose_runs_is_one_is_no_stage_for_a_worker_or_for_what_holds_a_directory()
     {
        let scratch = tempfile::TempDir::new().unwrap();
        let root = fs::canonicalize(scratch.path()).unwrap();
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(elsewhere.join("runs").join("kept")).unwrap();
        // A stage that is a link, and a stage whose `runs` is one.
        let linked_stage = root.join("linked-stage");
        fs::create_dir(&linked_stage).unwrap();
        std::os::unix::fs::symlink(&elsewhere, linked_stage.join("stage")).unwrap();
        let linked_runs = root.join("linked-runs");
        fs::create_dir_all(linked_runs.join("stage")).unwrap();
        std::os::unix::fs::symlink(
            elsewhere.join("runs"),
            linked_runs.join("stage").join("runs"),
        )
        .unwrap();

        for beside in [linked_stage, linked_runs] {
            let worker = beside.join("lusid-apply");
            for refused in [
                Staged::take_beside("kept", &worker).map(drop),
                Holder::make_beside("made", &worker).map(drop),
            ] {
                let error = refused.expect_err("the stage is refused");
                assert!(
                    matches!(error, StagedError::NoStage { .. }),
                    "{beside:?}: {error:?}"
                );
            }
        }

        assert_eq!(holds(&elsewhere.join("runs")), ["kept"]);
    }

    #[test]
    fn what_holds_a_directory_for_a_start_makes_it_for_its_user_alone_with_the_stage_where_that_is_missing_and_refuses_a_name_that_is_taken()
     {
        use std::os::unix::fs::PermissionsExt;

        let scratch = tempfile::TempDir::new().unwrap();
        let root = fs::canonicalize(scratch.path()).unwrap();
        let worker = root.join("lusid-apply");
        let runs = root.join("stage").join("runs");

        let holder = Holder::make_beside("a", &worker).expect("the directory is made");
        let made = fs::metadata(runs.join("a")).expect("the directory is there");
        assert!(made.is_dir());
        assert_eq!(made.permissions().mode() & 0o777, 0o700);

        let error = Holder::make_beside("a", &worker).expect_err("the name is taken");
        assert!(
            matches!(&error, StagedError::Make { source, .. } if source.kind() == io::ErrorKind::AlreadyExists),
            "{error:?}"
        );
        assert!(runs.join("a").exists(), "and the first start's is left");
        holder.let_go();
    }

    #[test]
    fn a_start_that_lets_go_before_any_worker_began_removes_its_directory_and_a_worker_started_on_it_after_is_refused()
     {
        let (_dir, worker, runs) = machine();
        let holder = Holder::make_beside("a", &worker).expect("the directory is made");
        stage_into(&runs.join("a"));

        holder.let_go();

        assert_eq!(holds(&runs), Vec::<String>::new());
        let error = Staged::take_beside("a", &worker).expect_err("no directory is there");
        assert!(
            matches!(&error, StagedError::Take { source, .. } if source.kind() == io::ErrorKind::NotFound),
            "{error:?}"
        );
    }

    #[test]
    fn a_start_that_lets_go_after_the_run_s_worker_took_the_directory_leaves_it_to_the_run() {
        let (_dir, worker, runs) = machine();
        let holder = Holder::make_beside("a", &worker).expect("the directory is made");
        stage_into(&runs.join("a"));
        let taken = Staged::take_beside("a", &worker).expect("the directory is taken");

        holder.let_go();

        assert_eq!(
            holds(&runs.join("a")),
            ["secrets"],
            "the run reads it still"
        );
        // And it is the run's alone now: a run that begins leaves it.
        let own = staged(&runs, "own");
        let begun = Staged::take_beside("own", &worker).expect("the directory is taken");
        begun.clear_left();
        assert_eq!(holds(&runs), ["a", "own"]);
        taken.give_back();
        begun.give_back();
        assert!(!own.exists());
        assert_eq!(holds(&runs), Vec::<String>::new());
    }

    #[test]
    fn a_start_that_lets_go_once_its_run_has_ended_removes_nothing_that_stands_under_the_name_then()
    {
        let (_dir, worker, runs) = machine();
        let holder = Holder::make_beside("a", &worker).expect("the directory is made");
        let taken = Staged::take_beside("a", &worker).expect("the directory is taken");
        taken.give_back();
        // Something else stands under the name now.
        let other = staged(&runs, "a");

        holder.let_go();

        assert_eq!(holds(&other), ["secrets"]);
    }

    #[test]
    fn a_run_that_begins_removes_each_directory_nobody_holds_and_nothing_of_a_start_that_is_still_staging_or_of_a_run_in_flight()
     {
        let (_dir, worker, runs) = machine();
        // A killed run's: a worker took it, and holds no lock now.
        let killed = staged(&runs, "killed");
        drop(Staged::take_beside("killed", &worker).expect("the directory is taken"));
        // One whose start was ended with what held it killed: made, staged
        // into, and held by nobody.
        drop(Holder::make_beside("ended", &worker).expect("the directory is made"));
        stage_into(&runs.join("ended"));
        // What an earlier lusid left, with its mark or with none.
        let marked = staged(&runs, "marked");
        fs::write(marked.join("begun"), "").unwrap();
        // A run in flight, which holds its lock, and whose start has let
        // go.
        let in_flight = staged(&runs, "in-flight");
        let going = Staged::take_beside("in-flight", &worker).expect("the directory is taken");
        // A start that is still staging: what holds it for the start does.
        let staging = Holder::make_beside("staging", &worker).expect("the directory is made");
        stage_into(&runs.join("staging"));
        // What is no run's directory is left as it is.
        fs::write(runs.join("a-file"), "").unwrap();
        std::os::unix::fs::symlink(&in_flight, runs.join("link")).unwrap();

        let own = staged(&runs, "own");
        let begun = Staged::take_beside("own", &worker).expect("the directory is taken");
        begun.clear_left();

        assert!(!killed.exists(), "what the killed run left is gone");
        assert_eq!(
            holds(&runs),
            ["a-file", "in-flight", "link", "own", "staging"]
        );
        assert_eq!(holds(&in_flight), ["secrets"]);
        assert_eq!(holds(&runs.join("staging")), ["secrets"]);
        assert!(own.exists(), "and its own directory stays until its end");
        going.give_back();
        begun.give_back();
        staging.let_go();
        assert_eq!(holds(&runs), ["a-file", "link"]);
    }

    #[test]
    fn a_directory_removed_after_a_worker_opened_it_and_before_that_worker_holds_its_lock_is_not_taken()
     {
        let (_dir, _worker, runs) = machine();
        let stage = lock_stage(&runs).expect("the stage's lock is taken");
        let dir = staged(&runs, "a");

        // The take's two steps, with the removal between them: the lock is
        // given on what was opened, and the look refuses it.
        let opened = open(&dir).expect("the directory is opened");
        fs::remove_dir_all(&dir).unwrap();
        let error = hold(&dir, opened, &stage).expect_err("the directory is not taken");
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error:?}");

        // So is one that was removed and made again under the name.
        let dir = staged(&runs, "b");
        let opened = open(&dir).expect("the directory is opened");
        fs::remove_dir_all(&dir).unwrap();
        stage_into(&dir);
        let error = hold(&dir, opened, &stage).expect_err("the directory is not taken");
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error:?}");
        assert_eq!(holds(&dir), ["secrets"], "and what stands there is left");
    }
}
