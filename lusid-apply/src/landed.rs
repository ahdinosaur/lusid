//! The directory a session's files land in: one of the session's own,
//! which its worker makes once the sender's version is read, and removes
//! at the session's end, however that came. See the crate README, "A
//! session".
//!
//! It lies under [`SESSIONS_DIR`], which is on a file system in memory, so
//! the machine's memory bounds what every session's files hold together
//! and nothing of a session reaches the box's disk. That directory is the
//! worker's user's alone: root makes it where it is missing, and a worker
//! that is not root finds it made by the box's image, and is refused by
//! name where it is not its own alone.
//!
//! Whose a session's directory is, a lock says, as it does of a run's in
//! the stage ([`Staged`]): the worker holds it to the end of its process,
//! and one nobody holds is a killed worker's, which the next session's
//! worker removes.

#[cfg(unix)]
use std::fs::{self, DirBuilder};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::{
    io,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use nix::unistd::geteuid;
use thiserror::Error;

use crate::staged::Staged;

/// Where every session's files land, whoever the worker is: under `/run`,
/// a file system in memory. Never the user's runtime directory, which
/// goes at the user's last logout, while a run carries on.
pub const SESSIONS_DIR: &str = "/run/lusid";

/// A test's door, which nothing a person is told of opens: the variable
/// of the worker's environment that names a directory in place of
/// [`SESSIONS_DIR`]. No sender sets it: sshd takes no variable from a
/// client unless its configuration names one (`sshd_config(5)`,
/// `AcceptEnv`).
pub const SESSIONS_VARIABLE: &str = "LUSID_SESSIONS_DIR";

/// The directory under the sessions' that holds one directory for each
/// session, so that nothing else kept under [`SESSIONS_DIR`] is taken for
/// a session nobody holds.
#[cfg(unix)]
const SESSIONS: &str = "sessions";

/// Why a session has no directory for its files. Nothing was read after
/// the sender's version.
#[derive(Error, Debug)]
pub enum LandedError {
    /// The sessions' directory is not this worker's user's alone. On a
    /// box whose worker is not root the image makes it, as that user's
    /// and closed to every other.
    #[error(
        "the directory a session's files land in, {}, is not this worker's own alone: {why}. Nothing of the session was read, and no run begins: the box's image makes it for the worker's user, with the mode 0700",
        dir.display()
    )]
    NotOwnAlone {
        /// The sessions' directory, or the one in it that holds each
        /// session's.
        dir: PathBuf,

        /// What it is in place of the worker's own.
        why: String,
    },

    /// The session's own directory could not be made.
    #[error(
        "a directory for this session's files cannot be made under {}: {source}",
        dir.display()
    )]
    Make {
        /// The directory that holds each session's.
        dir: PathBuf,

        /// What the system said.
        #[source]
        source: io::Error,
    },

    #[error(transparent)]
    NoWindowsCase(#[from] lusid_system::NoWindowsCase),
}

/// The directory of one session, held by its worker until it is given
/// back.
#[derive(Debug)]
pub struct Landed(Staged);

impl Landed {
    /// Make a directory for this session under `base`, the sessions'
    /// directory, and hold it. `base` is held to being this worker's
    /// user's alone first, and root makes it where it is missing.
    #[cfg(unix)]
    pub fn make(base: &Path) -> Result<Self, LandedError> {
        let sessions = base.join(SESSIONS);
        for (dir, made_by_root_alone) in [(base, true), (&sessions, false)] {
            if !made_by_root_alone || geteuid().is_root() {
                match DirBuilder::new().mode(0o700).create(dir) {
                    Ok(()) => {}
                    // One that is there is held to being the worker's.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(source) => {
                        return Err(LandedError::Make {
                            dir: dir.to_path_buf(),
                            source,
                        });
                    }
                }
            }
            if let Err(why) = own_alone(dir, geteuid().as_raw()) {
                return Err(LandedError::NotOwnAlone {
                    dir: dir.to_path_buf(),
                    why,
                });
            }
        }
        let make = || -> io::Result<Staged> {
            let mut random = [0; 16];
            getrandom::fill(&mut random).map_err(io::Error::other)?;
            let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            Staged::make_in(&sessions, &name)
        };
        make().map(Landed).map_err(|source| LandedError::Make {
            dir: sessions,
            source,
        })
    }

    /// Windows's case: refused, by name. No mode and no owner hold a
    /// directory to one user there.
    #[cfg(windows)]
    pub fn make(_base: &Path) -> Result<Self, LandedError> {
        Err(lusid_system::NoWindowsCase {
            piece: "a session's own directory",
        }
        .into())
    }

    /// The session's directory.
    pub fn dir(&self) -> &Path {
        self.0.dir()
    }

    /// Remove each session's directory that nobody holds: what a killed
    /// worker left. It cannot fail this session, so it logs what goes
    /// wrong.
    pub fn clear_left(&self) {
        self.0.clear_left_beside();
    }

    /// Remove the session's directory, with all that landed in it. It
    /// cannot fail a run that has ended, so it logs what goes wrong: the
    /// next session's worker then removes the directory.
    pub fn give_back(self) {
        self.0.give_back();
    }
}

/// Hold `dir` to being a directory of the user `uid` alone, and no link:
/// why it is not, in words.
#[cfg(unix)]
fn own_alone(dir: &Path, uid: u32) -> Result<(), String> {
    let found = match fs::symlink_metadata(dir) {
        Ok(found) => found,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err("it is not there".to_owned());
        }
        Err(error) => return Err(format!("it cannot be read: {error}")),
    };
    if !found.is_dir() {
        return Err("it is no directory, or is a link".to_owned());
    }
    if found.uid() != uid {
        return Err(format!(
            "it is the user {}'s, and this worker runs as the user {uid}",
            found.uid()
        ));
    }
    let mode = found.mode() & 0o7777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "its mode is {mode:04o}, which opens it to other users"
        ));
    }
    Ok(())
}

// Rests on a mode and an owner, each test here, which Unix alone has.
#[cfg(all(test, unix))]
mod tests {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};

    use super::*;

    fn base() -> (tempfile::TempDir, PathBuf) {
        let scratch = tempfile::TempDir::new().expect("create the temp dir");
        let base = scratch.path().join("lusid");
        DirBuilder::new()
            .mode(0o700)
            .create(&base)
            .expect("make the sessions' directory");
        (scratch, base)
    }

    fn sessions_in(base: &Path) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = fs::read_dir(base.join(SESSIONS))
            .expect("read the sessions")
            .map(|entry| entry.expect("read an entry").path())
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_session_s_directory_is_its_worker_s_alone_and_is_gone_once_given_back() {
        let (_scratch, base) = base();

        let landed = Landed::make(&base).expect("the directory is made");
        let dir = landed.dir().to_path_buf();
        let found = fs::symlink_metadata(&dir).expect("the directory is there");
        assert!(found.is_dir());
        assert_eq!(found.mode() & 0o7777, 0o700);
        assert_eq!(sessions_in(&base), std::slice::from_ref(&dir));
        fs::write(dir.join("request.json"), "{}").expect("land a file");

        landed.give_back();
        assert!(sessions_in(&base).is_empty(), "the directory is gone");
    }

    #[test]
    fn a_worker_that_is_not_root_refuses_a_sessions_directory_that_is_missing_open_to_others_or_a_link()
     {
        if geteuid().is_root() {
            // Root makes a missing one, and reads through every mode:
            // the binary's test holds this as a user that is not root.
            return;
        }
        let (scratch, base) = base();

        let missing = scratch.path().join("no-such");
        let error = Landed::make(&missing).expect_err("a missing directory is refused");
        assert!(
            matches!(&error, LandedError::NotOwnAlone { why, .. } if why == "it is not there"),
            "{error}"
        );
        assert!(!missing.exists(), "and is not made");

        fs::set_permissions(&base, Permissions::from_mode(0o750)).expect("open the directory");
        let error = Landed::make(&base).expect_err("an open directory is refused");
        assert!(error.to_string().contains("its mode is 0750"), "{error}");
        assert!(!base.join(SESSIONS).exists(), "nothing is made in it");

        let link = scratch.path().join("link");
        fs::set_permissions(&base, Permissions::from_mode(0o700)).expect("close the directory");
        std::os::unix::fs::symlink(&base, &link).expect("make a link");
        let error = Landed::make(&link).expect_err("a link is refused");
        assert!(error.to_string().contains("is a link"), "{error}");
    }

    #[test]
    fn a_session_s_directory_is_removed_whole_where_it_holds_a_directory_its_owner_cannot_write_or_search()
     {
        let (_scratch, base) = base();
        let closed = |dir: &Path| {
            for (name, mode) in [("read-only", 0o500), ("closed", 0o000)] {
                let inside = dir.join("project").join(name);
                fs::create_dir_all(inside.join("deeper")).expect("make a directory");
                fs::write(inside.join("deeper").join("file"), "kept").expect("land a file");
                fs::set_permissions(inside.join("deeper"), Permissions::from_mode(mode))
                    .expect("close the directory");
                fs::set_permissions(&inside, Permissions::from_mode(mode))
                    .expect("close the directory");
            }
        };
        // One a run gives back, and one a killed worker left.
        let landed = Landed::make(&base).expect("the directory is made");
        closed(landed.dir());
        let left = base.join(SESSIONS).join("left");
        fs::create_dir(&left).expect("make what a killed worker left");
        closed(&left);

        landed.clear_left();
        assert!(!left.exists(), "what a killed worker left is removed");
        landed.give_back();
        assert!(sessions_in(&base).is_empty(), "the directory is gone");
    }

    #[test]
    fn a_session_s_worker_removes_what_a_killed_worker_left_and_nothing_a_worker_holds() {
        let (_scratch, base) = base();
        let held = Landed::make(&base).expect("a session in flight");
        // A killed worker's: made, and held by nobody.
        let left = base.join(SESSIONS).join("left");
        fs::create_dir(&left).expect("make what a killed worker left");
        fs::write(left.join("request.json"), "{}").expect("land a file in it");

        let landed = Landed::make(&base).expect("the next session");
        landed.clear_left();

        assert!(!left.exists(), "what nobody holds is removed");
        assert!(held.dir().exists(), "what a worker holds is left");
        assert!(landed.dir().exists());
    }
}
