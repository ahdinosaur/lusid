//! A user as a plan reads one: the name, the home and the primary group.
//!
//! [`User::get`] reads the user of the running process, the name, `$HOME`, and the
//! primary group. A machine's entry in `lusid.toml` may declare one in the same shape.
//!
//! On Unix a `$HOME` that is not set, is not unicode, is empty or is no absolute path is
//! refused by an error that names it.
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
use std::ffi::OsString;
#[cfg(unix)]
use std::path::Path;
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

    /// On Windows, neither `USERPROFILE` nor `HOMEDRIVE` and `HOMEPATH`
    /// give the user's home.
    #[error("missing home")]
    MissingHome,

    /// `HOME` is not set, and the user's home is read from it. Set it to
    /// the user's home, as an absolute path.
    #[error("the environment variable HOME is not set, and the user's home is read from it")]
    HomeNotSet,

    /// `HOME` is not unicode, so a plan cannot be handed it as a string.
    #[error("the environment variable HOME is not unicode: {value:?}")]
    HomeNotUnicode { value: OsString },

    /// `HOME` is no absolute path, an empty one among them, so a path a
    /// plan joins onto it would not be under the user's home. Set it to
    /// the user's home, as an absolute path.
    #[error("the environment variable HOME is {value:?}, which is no absolute path")]
    HomeNotAbsolute { value: OsString },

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
        let home = get_home()?;
        let primary_group = get_primary_group()?;

        Ok(Self {
            name,
            home,
            primary_group,
        })
    }
}

fn get_home() -> Result<PathBuf, GetUserError> {
    #[cfg(unix)]
    {
        user_home(env::var_os("HOME"))
    }

    #[cfg(windows)]
    {
        env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .or_else(|| {
                let home_drive = env::var_os("HOMEDRIVE")?;
                let home_path = env::var_os("HOMEPATH")?;
                Some({
                    let mut path = PathBuf::from(home_drive);
                    path.push(home_path);
                    path
                })
            })
            .ok_or(GetUserError::MissingHome)
    }
}

/// The user's home: `home`, the value of `$HOME`, refused where it is not
/// set, is not unicode, is empty or is no absolute path, as `Paths`
/// refuses the `HOME` a directory of lusid's is read from. A plan joins
/// paths onto the home, so one that cannot be taken is named, never
/// handed on.
#[cfg(unix)]
fn user_home(home: Option<OsString>) -> Result<PathBuf, GetUserError> {
    let value = home.ok_or(GetUserError::HomeNotSet)?;
    if value.to_str().is_none() {
        return Err(GetUserError::HomeNotUnicode { value });
    }
    if Path::new(&value).is_absolute() {
        Ok(value.into())
    } else {
        Err(GetUserError::HomeNotAbsolute { value })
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
    fn a_home_that_is_an_absolute_path_is_the_home() {
        let home = user_home(Some("/home/alice".into())).unwrap();
        assert_eq!(home, PathBuf::from("/home/alice"));
    }

    #[test]
    fn a_home_from_no_home_is_refused_by_name() {
        let error = user_home(None).unwrap_err();
        assert!(matches!(error, GetUserError::HomeNotSet), "{error:?}");
        assert!(error.to_string().contains("HOME"), "{error}");
    }

    #[test]
    fn a_home_from_an_empty_or_a_relative_home_is_refused_by_name_and_value() {
        for value in ["", "rel/home", "./home", "~/home"] {
            let error = user_home(Some(value.into())).unwrap_err();
            assert!(
                matches!(&error, GetUserError::HomeNotAbsolute { value: held } if held == value),
                "{value:?}: {error:?}"
            );
            let message = error.to_string();
            assert!(message.contains("HOME"), "{value:?}: {message}");
            assert!(
                message.contains(&format!("{value:?}")),
                "{value:?}: {message}"
            );
        }
    }

    #[test]
    fn a_home_that_is_not_unicode_is_refused_by_name_and_value() {
        use std::os::unix::ffi::OsStringExt;

        let value = OsString::from_vec(b"/home/\xffalice".to_vec());
        let error = user_home(Some(value.clone())).unwrap_err();
        assert!(
            matches!(&error, GetUserError::HomeNotUnicode { value: held } if *held == value),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("HOME"), "{message}");
        assert!(message.contains(&format!("{value:?}")), "{message}");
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
