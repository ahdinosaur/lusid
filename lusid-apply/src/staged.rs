//! What a way in staged for one run alone: its copy of the project, its
//! secrets and its change set, in one directory of the run's own. The run
//! is its worker's, and may outlive the `lusid` that staged for it, so the
//! worker gives the directory back itself: it removes it at the run's end,
//! however the run ended. See the crate README, "What was staged for a
//! run".
//!
//! The directory is one of the stage beside the worker's own file
//! ([`staged_for`]). The worker may run as root, and a path on its command
//! line is no reason to trust the path: one that is no directory of that
//! stage is refused, and nothing is removed.
//!
//! A run in flight holds a lock on its directory, `flock`'s, to the end of
//! its process, and leaves a mark in it as it takes the lock. So a
//! directory with the mark and no lock is one a killed run left, which the
//! next run to begin on the machine removes ([`Staged::clear_left`]). One
//! with no mark is still being staged, for a worker that has not begun.

use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Component, Path, PathBuf},
};

use thiserror::Error;
use tracing::{debug, warn};

/// The directory beside the worker that a way stages into.
const STAGE: &str = "stage";

/// The directory of the stage that holds one directory for each run.
const RUNS: &str = "runs";

/// The file a worker leaves in its run's directory as it takes the lock on
/// it: a worker began here. It holds nothing. No way stages a file of this
/// name.
const BEGUN: &str = "begun";

/// The directory of the stage beside `worker` that holds one directory for
/// each run. `None` for a `worker` that names no file in a directory.
fn runs_beside(worker: &Path) -> Option<PathBuf> {
    Some(worker.parent()?.join(STAGE).join(RUNS))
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
        !start.is_empty() && !start.contains('/') && start != "." && start != "..",
        "a start's name is one part of a path: {start:?}"
    );
    runs_beside(worker)
        .expect("a worker's path names a file in a directory")
        .join(start)
}

/// Why the worker does not take the directory it was told was staged for
/// its run. Nothing was removed.
#[derive(Error, Debug)]
pub enum StagedError {
    /// The worker cannot say where its own file is, so it knows no stage.
    /// A fault of the machine: the message holds the system's own words.
    #[error("--staged is given, and where this worker's own file is cannot be read: {0}")]
    NoWorkerPath(#[source] io::Error),

    /// The path is no directory of one run in the stage beside the worker.
    /// Start the worker through `lusid`, which stages the directory and
    /// names it.
    #[error(
        "--staged names {}, which is no directory of one run in the stage beside this worker, {}: nothing was removed, and no run begins",
        told.display(),
        runs.display()
    )]
    Outside {
        /// The path the command line named.
        told: PathBuf,

        /// The directory that holds each run's directory.
        runs: PathBuf,
    },

    /// The directory could not be taken: opened, locked or marked. A
    /// directory a worker already began in is one of these: each start
    /// stages a directory of its own, so start the run again.
    #[error("the directory staged for this run, {}, cannot be taken: {source}", dir.display())]
    Take {
        /// The run's directory.
        dir: PathBuf,

        /// What the system said.
        #[source]
        source: io::Error,
    },
}

/// The directory that was staged for this run alone, held by this run
/// until it is given back.
///
/// Note(cc): the path is checked once, as it is taken, and is looked up by
/// name again where it is removed. Whoever owns the stage can swap a part
/// of that path for a link in between. Over SSH that owner may already run
/// the worker as root, so the check guards against a wrong path, and is no
/// wall between two users. Trigger to remove through the held directory
/// instead: a stage whose owner is not trusted with root.
#[derive(Debug)]
pub struct Staged {
    dir: PathBuf,

    /// The directory, open, with the lock that says this run is in flight.
    held: File,
}

impl Staged {
    /// Take `told`, the directory the command line says was staged for
    /// this run, as this run's own: lock it, and mark that a worker began
    /// in it. Refused where it is no directory of one run in the stage
    /// beside this worker's own file.
    pub fn take(told: &Path) -> Result<Self, StagedError> {
        let worker = std::env::current_exe().map_err(StagedError::NoWorkerPath)?;
        Self::take_beside(told, &worker)
    }

    /// [`take`](Self::take), for a worker whose own file is `worker`.
    fn take_beside(told: &Path, worker: &Path) -> Result<Self, StagedError> {
        let runs = runs_beside(worker).unwrap_or_default();
        let outside = || StagedError::Outside {
            told: told.to_owned(),
            runs: runs.clone(),
        };
        // The directory above the path's last part, with every link in it
        // followed, is the worker's own directory as the disk has it and
        // then `stage/runs`, by those two names. So the last part is one
        // name in the stage, and no link of the stage and no `..` leads
        // the removal elsewhere.
        let Some(Component::Normal(name)) = told.components().next_back() else {
            return Err(outside());
        };
        let above = told.parent().and_then(|above| fs::canonicalize(above).ok());
        let runs_on_disk = worker
            .parent()
            .and_then(|beside| fs::canonicalize(beside).ok())
            .map(|beside| beside.join(STAGE).join(RUNS));
        let Some(runs_on_disk) = runs_on_disk.filter(|runs| above.as_ref() == Some(runs)) else {
            return Err(outside());
        };
        let dir = runs_on_disk.join(name);
        // The last part is a directory itself, and no link to one.
        let is_a_directory = fs::symlink_metadata(&dir).is_ok_and(|found| found.is_dir());
        if !is_a_directory {
            return Err(outside());
        }

        let take = || -> io::Result<File> {
            let held = File::open(&dir)?;
            // A run that clears what killed runs left may hold the lock
            // for the instant it reads this directory's mark.
            held.lock()?;
            // Made, and never opened where something stands under the
            // name: a link there is not followed.
            File::create_new(dir.join(BEGUN))?;
            Ok(held)
        };
        match take() {
            Ok(held) => Ok(Staged { dir, held }),
            Err(source) => Err(StagedError::Take { dir, source }),
        }
    }

    /// Remove what was staged for each run of this stage that began and is
    /// no longer going: a killed run gives nothing back. A directory whose
    /// run is in flight is left, and so is one no worker has begun in,
    /// which a start may still be staging. It cannot fail this run, so it
    /// logs what goes wrong.
    pub fn clear_left(&self) {
        let Some(runs) = self.dir.parent() else {
            return;
        };
        let entries = match fs::read_dir(runs) {
            Ok(entries) => entries,
            Err(error) => {
                warn!(%error, runs = %runs.display(), "what killed runs left staged cannot be listed");
                return;
            }
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if dir == self.dir {
                continue;
            }
            match clear_if_left(&dir) {
                Ok(true) => {
                    debug!(dir = %dir.display(), "removed what a run that did not end left staged")
                }
                Ok(false) => {}
                Err(error) => {
                    warn!(%error, dir = %dir.display(), "what a run left staged cannot be removed");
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

/// Remove `dir` where a run began in it and is no longer going, and say
/// whether it was removed. The mark is read under the directory's lock,
/// which a worker that begins there waits on.
fn clear_if_left(dir: &Path) -> io::Result<bool> {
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
    match fs::symlink_metadata(dir.join(BEGUN)) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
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

    /// A directory staged for the run `start`, which holds one file.
    fn staged(runs: &Path, start: &str) -> PathBuf {
        let dir = runs.join(start);
        fs::create_dir_all(dir.join("secrets")).expect("make the run's directory");
        fs::write(dir.join("secrets").join("api_token.age"), "sealed").expect("stage a file");
        dir
    }

    #[test]
    fn the_way_and_the_worker_name_one_directory_for_a_start() {
        assert_eq!(
            staged_for(Path::new("/var/lib/lusid/lusid-apply"), "7-1"),
            Path::new("/var/lib/lusid/stage/runs/7-1")
        );
    }

    #[test]
    fn a_run_takes_the_directory_staged_for_it_and_removes_it_whole_as_it_gives_it_back() {
        let (_dir, worker, runs) = machine();
        let dir = staged(&runs, "a");

        let taken = Staged::take_beside(&dir, &worker).expect("the directory is taken");
        assert!(dir.join(BEGUN).exists(), "a worker began here");
        assert!(dir.join("secrets").join("api_token.age").exists());

        taken.give_back();
        assert!(!dir.exists(), "the run's directory is gone");
        assert!(runs.exists(), "the stage stays");
    }

    #[test]
    fn a_path_that_is_no_directory_of_one_run_in_the_stage_is_refused_and_nothing_is_removed() {
        let (scratch, worker, runs) = machine();
        let root = fs::canonicalize(scratch.path()).unwrap();
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(elsewhere.join("kept")).unwrap();
        let inside = staged(&runs, "a");
        // A link in the stage that leads out of it, and one that stands
        // where a run's directory would.
        let other_runs = root.join("other").join("stage").join("runs");
        fs::create_dir_all(other_runs.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &other_runs).unwrap();
        std::os::unix::fs::symlink(&elsewhere, runs.join("link")).unwrap();
        let other_worker = root.join("other").join("lusid-apply");

        let refused = [
            (elsewhere.clone(), &worker),
            (root.clone(), &worker),
            (runs.clone(), &worker),
            (runs.join("a").join("secrets"), &worker),
            (runs.join("a").join(".."), &worker),
            (runs.join(".."), &worker),
            (runs.join("missing"), &worker),
            (runs.join("link"), &worker),
            (PathBuf::from("a"), &worker),
            (PathBuf::from("/"), &worker),
            (PathBuf::new(), &worker),
            // The stage itself is a link: what it leads to is no stage.
            (other_runs.join("kept"), &other_worker),
        ];
        for (told, worker) in refused {
            let error = Staged::take_beside(&told, worker).expect_err("the path is refused");
            assert!(
                matches!(error, StagedError::Outside { .. }),
                "{told:?}: {error:?}"
            );
        }

        assert!(elsewhere.join("kept").exists(), "nothing was removed");
        assert!(inside.join("secrets").join("api_token.age").exists());
        assert!(!inside.join(BEGUN).exists(), "and no directory was marked");
    }

    #[test]
    fn a_run_that_begins_clears_what_a_run_that_is_over_left_and_nothing_of_one_in_flight_or_one_not_begun()
     {
        let (_dir, worker, runs) = machine();
        // A run that was killed: a worker began there, and holds no lock.
        let killed = staged(&runs, "killed");
        drop(Staged::take_beside(&killed, &worker).expect("the directory is taken"));
        assert!(killed.join(BEGUN).exists());
        // A run in flight, which holds its lock.
        let in_flight = staged(&runs, "in-flight");
        let going = Staged::take_beside(&in_flight, &worker).expect("the directory is taken");
        // A start that is still staging: no worker has begun there.
        let not_begun = staged(&runs, "not-begun");
        // What is no run's directory is left as it is.
        fs::write(runs.join("a-file"), "").unwrap();

        let own = staged(&runs, "own");
        let begun = Staged::take_beside(&own, &worker).expect("the directory is taken");
        begun.clear_left();

        assert!(!killed.exists(), "what the killed run left is gone");
        assert!(in_flight.join("secrets").join("api_token.age").exists());
        assert!(not_begun.join("secrets").join("api_token.age").exists());
        assert!(runs.join("a-file").exists());
        assert!(own.exists(), "and its own directory stays until its end");
        going.give_back();
        begun.give_back();
    }
}
