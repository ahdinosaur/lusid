//! A user as a plan reads one: the name, the home and the primary group.
//!
//! A machine's entry in `lusid.toml` may declare one, and that is the one a plan
//! reads. Nothing here reads a user off a machine: the worker of a run is handed
//! the declared one, and acts as whoever it runs as.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{OsKind, is_absolute, is_one_spelling};

/// A user is read from text only beside the system it is declared for
/// ([`DeclaredUser::on`]), which holds it to [`UserError`]'s rules. So one
/// that is read is one a plan can build on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct User {
    pub name: String,
    /// Held to what a target path is on the declared system: a plan builds
    /// the paths it writes from it, so a home outside that rule gives no
    /// path a plan may write.
    pub home: PathBuf,
    /// The user's primary group on Linux and on macOS. `None` on Windows,
    /// where a file takes no group, and a plan is then given no
    /// `primary_group` to read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_group: Option<String>,
}

/// Why a declared user is refused, by the key at fault.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UserError {
    /// The name is the empty string. Write the user's name.
    #[error("a user's `name` is empty")]
    EmptyName,

    /// The primary group is the empty string. Write the group's name.
    #[error("a user's `primary_group` is empty")]
    EmptyPrimaryGroup,

    /// An entry of a Linux or a macOS machine leaves the primary group
    /// out. Write the group's name.
    #[error(
        "missing field `primary_group`: a user of a {os} machine holds a `name`, a `home` and a `primary_group`"
    )]
    NoPrimaryGroup { os: OsKind },

    /// An entry of a Windows machine writes a primary group. Take the key
    /// out.
    #[error(
        "a user of a windows machine takes no `primary_group`: a file there takes no group, so a plan has none to read. Take the key out"
    )]
    PrimaryGroupOnWindows,

    /// The home does not start at `/`, in an entry of a Linux or a macOS
    /// machine. Write it from the root.
    #[error("a user's `home` {home:?} must be absolute")]
    HomeNotAbsolute { home: PathBuf },

    /// The home starts at no drive's root, in an entry of a Windows
    /// machine ([`is_absolute`]). Write it from the drive.
    #[error(
        "a user's `home` {home:?} must start at a drive's root for a windows machine, as `C:\\Users\\me`: a letter, `:` and `\\`, with no UNC path and no device path"
    )]
    HomeNotFromADrive { home: PathBuf },

    /// The home is absolute and [`is_one_spelling`] refuses it, in an
    /// entry of a Linux or a macOS machine. Write the path with no `.` or
    /// `..` part, no `//` and no `/` at its end.
    #[error(
        "a user's `home` {home:?} must be spelled one way: no `.` or `..` part, no empty part and no `/` at its end"
    )]
    HomeNotOneSpelling { home: PathBuf },

    /// The home starts at a drive's root and [`is_one_spelling`] refuses
    /// it, in an entry of a Windows machine. Write its parts with one `\`
    /// between them.
    #[error(
        "a user's `home` {home:?} must be spelled one way for a windows machine: its parts joined by one `\\`, with no `/`, no `.` or `..` part, no empty part and no `\\` at its end, each part a name Windows takes as written"
    )]
    HomeNotOneWindowsSpelling { home: PathBuf },
}

/// A user as its text holds it, before its rules are held. Which rules
/// hold it is the declared system's to say, so what reads a system reads
/// this beside its `os` and makes the user of both ([`DeclaredUser::on`]).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredUser {
    name: String,
    home: PathBuf,
    primary_group: Option<String>,
}

impl DeclaredUser {
    /// The user this text declares for a machine of `os`, held to the
    /// rules of that system and never to those of the machine lusid runs
    /// on: a check on Linux reads a Windows entry.
    ///
    /// The home is absolute and spelled one way, as `os` writes a path.
    /// An entry of a Linux or a macOS machine names the primary group. A
    /// Windows entry names none.
    pub fn on(self, os: OsKind) -> Result<User, UserError> {
        let Self {
            name,
            home,
            primary_group,
        } = self;
        if name.is_empty() {
            return Err(UserError::EmptyName);
        }
        let written = home.to_str();
        if !written.is_some_and(|home| is_absolute(os, home)) {
            return Err(match os {
                OsKind::Linux | OsKind::Macos => UserError::HomeNotAbsolute { home },
                OsKind::Windows => UserError::HomeNotFromADrive { home },
            });
        }
        if !written.is_some_and(|home| is_one_spelling(os, home)) {
            return Err(match os {
                OsKind::Linux | OsKind::Macos => UserError::HomeNotOneSpelling { home },
                OsKind::Windows => UserError::HomeNotOneWindowsSpelling { home },
            });
        }
        match (os, &primary_group) {
            (OsKind::Linux | OsKind::Macos, None) => {
                return Err(UserError::NoPrimaryGroup { os });
            }
            (OsKind::Linux | OsKind::Macos, Some(group)) if group.is_empty() => {
                return Err(UserError::EmptyPrimaryGroup);
            }
            (OsKind::Windows, Some(_)) => return Err(UserError::PrimaryGroupOnWindows),
            (OsKind::Linux | OsKind::Macos, Some(_)) | (OsKind::Windows, None) => {}
        }
        Ok(User {
            name,
            home,
            primary_group,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(home: &str, primary_group: Option<&str>) -> DeclaredUser {
        DeclaredUser {
            name: "ada".to_owned(),
            home: PathBuf::from(home),
            primary_group: primary_group.map(str::to_owned),
        }
    }

    #[test]
    fn a_windows_entry_s_user_holds_a_home_written_the_windows_way_and_no_primary_group() {
        let user = declared(r"C:\Users\ada", None)
            .on(OsKind::Windows)
            .expect("a Windows user");
        assert_eq!(user.home, PathBuf::from(r"C:\Users\ada"));
        assert_eq!(user.primary_group, None);
        // A plan is given no `primary_group` to read.
        assert_eq!(
            serde_json::to_value(&user).expect("encode"),
            serde_json::json!({ "name": "ada", "home": r"C:\Users\ada" })
        );

        assert_eq!(
            declared(r"C:\Users\ada", Some("staff")).on(OsKind::Windows),
            Err(UserError::PrimaryGroupOnWindows)
        );
    }

    #[test]
    fn a_home_is_held_to_the_declared_system_s_case_and_refused_by_that_system_s_words() {
        let windows = |home: &str| declared(home, None).on(OsKind::Windows).unwrap_err();
        for home in [
            "/home/ada",
            r"\\server\share\ada",
            r"\\?\C:\Users\ada",
            "C:",
        ] {
            let refused = windows(home);
            assert!(
                matches!(refused, UserError::HomeNotFromADrive { .. }),
                "{home:?}: {refused}"
            );
            assert!(refused.to_string().contains("`home`"), "{refused}");
        }
        for home in [r"C:\Users\ada\", r"C:\Users/ada", r"C:\Users\..\ada"] {
            let refused = windows(home);
            assert!(
                matches!(refused, UserError::HomeNotOneWindowsSpelling { .. }),
                "{home:?}: {refused}"
            );
        }

        // The other two are held to the Unix case, and refuse a Windows home.
        for os in [OsKind::Linux, OsKind::Macos] {
            let user = declared("/home/ada", Some("staff")).on(os).expect("a user");
            assert_eq!(user.primary_group.as_deref(), Some("staff"));
            assert_eq!(
                declared(r"C:\Users\ada", Some("staff")).on(os),
                Err(UserError::HomeNotAbsolute {
                    home: PathBuf::from(r"C:\Users\ada")
                })
            );
            assert_eq!(
                declared("/home/ada/", Some("staff")).on(os),
                Err(UserError::HomeNotOneSpelling {
                    home: PathBuf::from("/home/ada/")
                })
            );
            assert_eq!(
                declared("/home/ada", None).on(os),
                Err(UserError::NoPrimaryGroup { os })
            );
            assert_eq!(
                declared("/home/ada", Some("")).on(os),
                Err(UserError::EmptyPrimaryGroup)
            );
        }
    }
}
