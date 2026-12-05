//! A user as a plan reads one: the name, the home and the primary group.
//!
//! [`User::get`] reads the user of the running process, the name, `$HOME`, and the
//! primary group. A machine's entry in `lusid.toml` may declare one in the same shape.
//!
//! On Unix the name is `$USER` where it is set, else the real uid's entry in the user
//! database, so a process a system unit starts with no login session still has one.
//! On Windows it is `$USERNAME`.
//!
//! Note(cc): trusts env vars for `name`/`home`, which can be spoofed. `$USER` wins
//! over the uid's entry, so a caller may name the user. The `primary_group` lookup
//! reads no env: `Group::from_gid(getgid())` reads from the kernel-tracked process
//! gid and the NSS group database.

use std::env;
use std::path::PathBuf;

use nix::unistd::{Group, getgid};
#[cfg(unix)]
use nix::unistd::{Uid, getuid};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub name: String,
    pub home: PathBuf,
    pub primary_group: String,
}

#[derive(Error, Debug)]
pub enum GetUserError {
    #[error("missing user")]
    MissingUser,

    #[error("failed to look up user for uid {uid}: {source}")]
    UserLookup {
        uid: u32,
        #[source]
        source: nix::Error,
    },

    #[error("user not found for uid {uid}")]
    UserNotFound { uid: u32 },

    #[error("missing home")]
    MissingHome,

    #[error("failed to look up primary group for gid {gid}: {source}")]
    PrimaryGroupLookup {
        gid: u32,
        #[source]
        source: nix::Error,
    },

    #[error("primary group not found for gid {gid}")]
    PrimaryGroupNotFound { gid: u32 },
}

impl User {
    pub fn get() -> Result<Self, GetUserError> {
        let name = get_user()?;
        let home = get_home().ok_or(GetUserError::MissingHome)?;
        let primary_group = get_primary_group()?;

        Ok(Self {
            name,
            home,
            primary_group,
        })
    }
}

fn get_home() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        env::var_os("HOME").map(PathBuf::from)
    }

    #[cfg(windows)]
    {
        env::var_os("USERPROFILE").or_else(|| {
            let home_drive = env::var_os("HOMEDRIVE")?;
            let home_path = env::var_os("HOMEPATH")?;
            Some({
                let mut path = PathBuf::from(home_drive);
                path.push(home_path);
                path
            })
        })
    }
}

fn get_user() -> Result<String, GetUserError> {
    #[cfg(unix)]
    {
        user_name(env::var("USER").ok(), getuid())
    }

    #[cfg(windows)]
    {
        env::var("USERNAME").map_err(|_| GetUserError::MissingUser)
    }
}

/// The user's name: `user`, the value of `$USER`, where it is set, else the name
/// of `uid`'s entry in the user database.
#[cfg(unix)]
fn user_name(user: Option<String>, uid: Uid) -> Result<String, GetUserError> {
    if let Some(name) = user {
        return Ok(name);
    }
    let raw_uid = uid.as_raw();
    nix::unistd::User::from_uid(uid)
        .map_err(|source| GetUserError::UserLookup {
            uid: raw_uid,
            source,
        })?
        .map(|entry| entry.name)
        .ok_or(GetUserError::UserNotFound { uid: raw_uid })
}

fn get_primary_group() -> Result<String, GetUserError> {
    let gid = getgid();
    let raw_gid = gid.as_raw();
    Group::from_gid(gid)
        .map_err(|source| GetUserError::PrimaryGroupLookup {
            gid: raw_gid,
            source,
        })?
        .map(|group| group.name)
        .ok_or(GetUserError::PrimaryGroupNotFound { gid: raw_gid })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn found_with_user_unset() {
        // uid 0's entry is root on the machines this suite runs on.
        let name = user_name(None, Uid::from_raw(0)).unwrap();
        assert_eq!(name, "root");
    }

    #[test]
    fn a_set_user_wins_over_the_uid() {
        let name = user_name(Some("alice".to_owned()), Uid::from_raw(0)).unwrap();
        assert_eq!(name, "alice");
    }

    #[test]
    fn a_uid_with_no_entry_is_refused_by_number() {
        let uid = 4_000_000_000;
        let error = user_name(None, Uid::from_raw(uid)).unwrap_err();
        assert!(
            matches!(error, GetUserError::UserNotFound { uid: found } if found == uid),
            "{error:?}"
        );
    }
}
