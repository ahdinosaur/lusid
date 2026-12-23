//! Platform-specific directories (data/cache/runtime/state) for lusid.
//!
//! On Linux follows the XDG Base Directory spec; on macOS uses the `Library`
//! directories Apple's File System Programming Guide names; on Windows uses
//! `%LOCALAPPDATA%` alone. Each directory is suffixed with the project name.
//!
//! Each system's case is a function of the environment, and on Linux and
//! macOS of the uid ([`Paths::linux`], [`Paths::macos`], [`Paths::windows`]),
//! built and tested on every system. [`Paths::create`] picks the one this
//! build is for.
//
// Inspiration: https://github.com/cubic-vm/cubic/blob/68566f79d72e2037bce1b75246d92e6da7b999e5/src/env/environment_factory.rs

use std::{
    env::{self, VarError},
    ffi::OsString,
    path::{Path, PathBuf},
};

use thiserror::Error;

use lusid_system::{OsKind, is_absolute, is_one_spelling};

const PROJECT_NAME: &str = "lusid";

/// Platform-specific directory bundle for lusid: persistent data, transient cache,
/// runtime (sockets / pid files) and state (what lusid has done here) roots.
#[derive(Debug, Clone)]
pub struct Paths {
    data_dir: PathBuf,
    cache_dir: PathBuf,
    runtime_dir: PathBuf,
    state_dir: PathBuf,
}

/// Where root keeps state that belongs to a Linux machine, and no login
/// session: lusid's is `/var/lib/lusid`.
const LINUX_SYSTEM_STATE_DIR: &str = "/var/lib";

/// Where root keeps state that belongs to a Mac, and no user of it:
/// lusid's is `/Library/Application Support/lusid`. It is the `Library`
/// of the local domain, which Apple's File System Programming Guide
/// ("File System Basics") gives to what is "shared among all users" of a
/// computer. That page lists `/var` among the directories "inherited
/// from traditional UNIX installations", as one that "Contains log files
/// and other files whose content is variable", and names no `/var/lib`
/// and no place under `/var` for a program's files. So `/var/lib` is not
/// taken to stand on a Mac.
const MACOS_SYSTEM_STATE_DIR: &str = "/Library/Application Support";

/// Why a directory of lusid's cannot be read from the environment. Each
/// names the variable it is about.
#[derive(Error, Debug, Clone)]
pub enum PathsError {
    /// A variable a directory is read from is not set, and no other gives
    /// that directory.
    #[error(
        "the environment variable {name} is not set, and a directory of lusid's is read from it"
    )]
    NotSet {
        /// The variable.
        name: &'static str,
    },

    /// A variable a directory is read from is not unicode.
    #[error("the environment variable {name} is not unicode: {value:?}")]
    NotUnicode {
        /// The variable.
        name: &'static str,
        /// What it holds.
        value: OsString,
    },

    /// A variable a directory is read from is no absolute path, so the
    /// directory would be wherever the process was started.
    #[error("the environment variable {name} is {value:?}, which is no absolute path")]
    NotAbsolute {
        /// The variable.
        name: &'static str,
        /// What it holds.
        value: String,
    },

    /// A variable a Windows directory is read from is no path from a
    /// drive's root in its one spelling, so lusid's directories under it
    /// could not be named by its text.
    #[error(
        "the environment variable {name} is \"{value}\", which is no path from a drive's root with its parts joined by one `\\`, as `C:\\Users\\alice\\AppData\\Local`"
    )]
    NotFromADrive {
        /// The variable.
        name: &'static str,
        /// What it holds.
        value: String,
    },
}

/// The variable a Windows user's directories are read from.
const LOCAL_APP_DATA: &str = "LOCALAPPDATA";

/// The variable the directory of a Windows machine's own is read from:
/// the one its programs keep what every user of the machine shares in,
/// `C:\ProgramData` unless the machine was set up with another.
const PROGRAM_DATA: &str = "ProgramData";

/// lusid's directory in the one the variable `name` holds on a Windows
/// machine, as `var` reads it: `<value>\lusid`, as text. The variable is
/// refused by its name where it is not set, and where it is no path
/// from a drive's root in its one spelling ([`is_one_spelling`]): what
/// lies under it is named by joining to its text with `\`, on every
/// system this is built on.
fn windows_lusid_dir(
    var: impl Fn(&str) -> Result<String, VarError>,
    name: &'static str,
) -> Result<String, PathsError> {
    let value = read_var(var, name)?.ok_or(PathsError::NotSet { name })?;
    if !is_one_spelling(OsKind::Windows, &value) {
        return Err(PathsError::NotFromADrive { name, value });
    }
    // A drive's root ends in its `\`, and any other path in a part.
    Ok(format!("{}\\{PROJECT_NAME}", value.trim_end_matches('\\')))
}

/// The value of the variable `name`, as `var` reads it, or `None` where it
/// is not set.
fn read_var(
    var: impl Fn(&str) -> Result<String, VarError>,
    name: &'static str,
) -> Result<Option<String>, PathsError> {
    match var(name) {
        Ok(value) => Ok(Some(value)),
        Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(value)) => Err(PathsError::NotUnicode { name, value }),
    }
}

/// `value`, the value of the variable `name`, as a directory: refused where
/// it is no absolute path as a machine of `os` writes one. The rule is
/// that system's and not this build's, so a system's case reads a
/// variable one way on every system it is built on.
fn absolute(os: OsKind, name: &'static str, value: String) -> Result<PathBuf, PathsError> {
    if is_absolute(os, &value) {
        Ok(value.into())
    } else {
        Err(PathsError::NotAbsolute { name, value })
    }
}

/// The directory `HOME` names on a machine of `os`, as `var` reads it:
/// refused where it is not set, and where it is no absolute path.
fn home(os: OsKind, var: impl Fn(&str) -> Result<String, VarError>) -> Result<PathBuf, PathsError> {
    let value = read_var(var, "HOME")?.ok_or(PathsError::NotSet { name: "HOME" })?;
    absolute(os, "HOME", value)
}

/// The directory the XDG variable `name` gives, as `var` reads it, and
/// `None` where it is not set or is empty. One that is no absolute path is
/// refused ([`Paths::linux`] says why).
fn xdg(
    var: impl Fn(&str) -> Result<String, VarError>,
    name: &'static str,
) -> Result<Option<PathBuf>, PathsError> {
    match read_var(var, name)? {
        None => Ok(None),
        Some(value) if value.is_empty() => Ok(None),
        Some(value) => absolute(OsKind::Linux, name, value).map(Some),
    }
}

impl Paths {
    pub fn new(
        data_dir: PathBuf,
        cache_dir: PathBuf,
        runtime_dir: PathBuf,
        state_dir: PathBuf,
    ) -> Self {
        Self {
            data_dir,
            cache_dir,
            runtime_dir,
            state_dir,
        }
    }

    #[cfg(target_os = "linux")]
    pub fn create() -> Result<Paths, PathsError> {
        Self::linux(|name| env::var(name), nix::unistd::getuid().as_raw())
    }

    /// lusid's cache directory on this system, and no other directory:
    /// the `cache_dir` of [`Paths::create`], read from what that one
    /// directory needs. For a caller that keeps nothing elsewhere, so that
    /// a variable only another directory is read from refuses nothing of
    /// it.
    #[cfg(target_os = "linux")]
    pub fn create_cache_dir() -> Result<PathBuf, PathsError> {
        Self::linux_cache_dir(|name| env::var(name))
    }

    /// The Linux cache directory, from the environment `var` reads:
    /// `XDG_CACHE_HOME` where that is set, and else `$HOME/.cache`, by the
    /// rules [`Paths::linux`] gives.
    pub fn linux_cache_dir(
        var: impl Fn(&str) -> Result<String, VarError>,
    ) -> Result<PathBuf, PathsError> {
        let dir = match xdg(&var, "XDG_CACHE_HOME")? {
            Some(dir) => dir,
            None => home(OsKind::Linux, &var)?.join(".cache"),
        };
        Ok(dir.join(PROJECT_NAME))
    }

    /// The Linux paths, from the environment `var` reads and the process's
    /// real `uid`. A system unit runs with no login session, so it may set
    /// no `XDG_RUNTIME_DIR`: the runtime directory is then the one a login
    /// session would have, named from the uid. Nothing here makes it, so it
    /// may not exist.
    ///
    /// The state directory is `XDG_STATE_HOME` where that is set. Where it
    /// is not, root's is the machine's own, `/var/lib`, whatever `HOME`
    /// its process was started with: what root has done to a machine is
    /// that machine's history, and `sudo` may or may not reset `HOME`. Any
    /// other user's is `$HOME/.local/state`.
    ///
    /// An XDG variable that is empty counts as not set, as the XDG Base
    /// Directory Specification 0.8 has it of the data, cache and state
    /// variables, and the runtime one is read by the same rule. One that
    /// is no absolute path is
    /// refused, where the specification has it ignored: a directory that
    /// cannot be taken is named, never passed over. `HOME` is read only
    /// where a directory needs it, and is held to the same rule.
    pub fn linux(
        var: impl Fn(&str) -> Result<String, VarError>,
        uid: u32,
    ) -> Result<Paths, PathsError> {
        let xdg = |name: &'static str| xdg(&var, name);
        let home_dir = || home(OsKind::Linux, &var);

        let data_dirs = match xdg("XDG_DATA_HOME")? {
            Some(dir) => dir,
            None => home_dir()?.join(".local/share"),
        };
        let runtime_dirs = match xdg("XDG_RUNTIME_DIR")? {
            Some(dir) => dir,
            None => {
                let dir = format!("/run/user/{uid}");
                tracing::debug!(%dir, "XDG_RUNTIME_DIR is not set, so the runtime directory is named from the uid");
                dir.into()
            }
        };
        let state_dirs = match xdg("XDG_STATE_HOME")? {
            Some(dir) => dir,
            None if uid == 0 => LINUX_SYSTEM_STATE_DIR.into(),
            None => home_dir()?.join(".local/state"),
        };

        Ok(Paths::new(
            data_dirs.join(PROJECT_NAME),
            Self::linux_cache_dir(&var)?,
            runtime_dirs.join(PROJECT_NAME),
            state_dirs.join(PROJECT_NAME),
        ))
    }

    #[cfg(target_os = "macos")]
    pub fn create() -> Result<Paths, PathsError> {
        Self::macos(|name| env::var(name), nix::unistd::getuid().as_raw())
    }

    /// As the Linux one, for a build for macOS.
    #[cfg(target_os = "macos")]
    pub fn create_cache_dir() -> Result<PathBuf, PathsError> {
        Self::macos_cache_dir(|name| env::var(name))
    }

    /// The macOS cache directory, from the environment `var` reads:
    /// `Library/Caches/lusid` in the home `HOME` names, as
    /// [`Paths::macos`] has it.
    pub fn macos_cache_dir(
        var: impl Fn(&str) -> Result<String, VarError>,
    ) -> Result<PathBuf, PathsError> {
        Ok(home(OsKind::Macos, var)?
            .join("Library")
            .join("Caches")
            .join(PROJECT_NAME))
    }

    /// The macOS paths, from the environment `var` reads and the process's
    /// real `uid`. Each is a place Apple's File System Programming Guide
    /// ("File System Basics", "The Library Directory Stores App-Specific
    /// Files") gives a program's own files, under `Library`:
    /// `Application Support` for the files it manages and `Caches` for
    /// what it can make again. The page names no directory for a socket
    /// or a pid file, so the runtime directory is the cache's. It asks
    /// for a subdirectory named for the program's bundle identifier or
    /// its company: lusid is no bundle and has no identifier, so each is
    /// named `lusid`, as on Linux.
    ///
    /// The state directory is `Application Support/lusid/state` in the
    /// user's `Library`, beside lusid's data there. Root's is the
    /// machine's own, `/Library/Application Support/lusid`, whatever
    /// `HOME` its process was started with, for the reason
    /// [`Paths::linux`] gives.
    ///
    /// `HOME` is the one variable read, and no XDG variable is: Apple's
    /// page has none. A `HOME` that is not set or is no absolute path is
    /// refused by its name.
    pub fn macos(
        var: impl Fn(&str) -> Result<String, VarError>,
        uid: u32,
    ) -> Result<Paths, PathsError> {
        let library = home(OsKind::Macos, &var)?.join("Library");
        let support = library.join("Application Support").join(PROJECT_NAME);
        let caches = Self::macos_cache_dir(&var)?;
        let state_dir = if uid == 0 {
            Path::new(MACOS_SYSTEM_STATE_DIR).join(PROJECT_NAME)
        } else {
            support.join("state")
        };

        Ok(Paths::new(support, caches.clone(), caches, state_dir))
    }

    /// As the Linux one, for a build for Windows.
    #[cfg(target_os = "windows")]
    pub fn create_cache_dir() -> Result<PathBuf, PathsError> {
        Self::windows_cache_dir(|name| env::var(name))
    }

    /// The Windows cache directory, from the environment `var` reads:
    /// `lusid\cache` in the directory `LOCALAPPDATA` names, as
    /// [`Paths::windows`] has it, and refused as that refuses.
    ///
    /// Nothing here makes the directory or says who may write it.
    /// Whoever can write there writes the worker `lusid` starts, so
    /// `lusid` holds the directory it unpacks into to its account first.
    pub fn windows_cache_dir(
        var: impl Fn(&str) -> Result<String, VarError>,
    ) -> Result<PathBuf, PathsError> {
        Ok(Self::windows(var)?.cache_dir)
    }

    #[cfg(target_os = "windows")]
    pub fn create() -> Result<Paths, PathsError> {
        Self::windows(|name| env::var(name))
    }

    /// The Windows paths, from the environment `var` reads: each under
    /// `lusid` in the directory `LOCALAPPDATA` names, which Windows gives
    /// a program for what is one user's and stays on one machine.
    ///
    /// - The data directory is `lusid` itself, and the state directory
    ///   `lusid\state` beside what it holds, as on a Mac.
    /// - The cache directory is `lusid\cache`, and the runtime directory
    ///   is the cache's, as on a Mac: Windows names no directory for a
    ///   socket or a pid file.
    ///
    /// `LOCALAPPDATA` is the one variable read, so lusid has one
    /// directory there to hold to its user. `TEMP` is not read: it would
    /// be a second. No `HOME` is read either, which a session over
    /// OpenSSH has and a console session may not.
    ///
    /// The variable is refused by its name where it is not set, and
    /// where it is no path from a drive's root in its one spelling
    /// ([`is_one_spelling`]): each directory is named by joining to its
    /// text with `\`, on every system this is built on.
    ///
    /// Windows has no root whose state is the machine's own: an
    /// administrator's worker keeps its state under its own profile, as
    /// any user's does, so this takes no uid.
    pub fn windows(var: impl Fn(&str) -> Result<String, VarError>) -> Result<Paths, PathsError> {
        let lusid = windows_lusid_dir(var, LOCAL_APP_DATA)?;
        let under = |part: &str| PathBuf::from(format!("{lusid}\\{part}"));

        Ok(Paths::new(
            PathBuf::from(&lusid),
            under("cache"),
            under("cache"),
            under("state"),
        ))
    }

    /// Where lusid keeps what is a Windows machine's own and no user's,
    /// from the environment `var` reads: `lusid` in the directory
    /// `%ProgramData%` names, the one variable read. It is refused as
    /// [`Paths::windows`] refuses its own.
    ///
    /// Nothing here makes the directory or says who may write it.
    /// `%ProgramData%` lets every user of the machine add a directory to
    /// it, so whoever reads this one holds it to its owner and its
    /// access list first.
    pub fn windows_machines_dir(
        var: impl Fn(&str) -> Result<String, VarError>,
    ) -> Result<PathBuf, PathsError> {
        windows_lusid_dir(var, PROGRAM_DATA).map(PathBuf::from)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }
    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }
    /// Where lusid keeps what it has done on this machine, as this user:
    /// the records of its runs.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Result<String, VarError> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        move |name| vars.get(name).cloned().ok_or(VarError::NotPresent)
    }

    #[test]
    fn the_cache_directory_alone_is_the_one_the_paths_give_and_reads_no_variable_of_another_directory()
     {
        // Each system's is its paths' own.
        let linux = [("HOME", "/home/alice"), ("XDG_CACHE_HOME", "/tmp/cache")];
        for vars in [&linux[..], &linux[..1]] {
            assert_eq!(
                Paths::linux_cache_dir(env(vars)).unwrap(),
                Paths::linux(env(vars), 1000).unwrap().cache_dir()
            );
        }
        let mac = [("HOME", "/Users/alice")];
        assert_eq!(
            Paths::macos_cache_dir(env(&mac)).unwrap(),
            Paths::macos(env(&mac), 501).unwrap().cache_dir()
        );

        // With `XDG_CACHE_HOME` set, Linux's reads no `HOME`, which the
        // data and the state directory would be refused for.
        let cache_alone = [("XDG_CACHE_HOME", "/tmp/cache")];
        assert_eq!(
            Paths::linux_cache_dir(env(&cache_alone)).unwrap(),
            Path::new("/tmp/cache/lusid")
        );
        assert!(matches!(
            Paths::linux(env(&cache_alone), 1000),
            Err(PathsError::NotSet { name: "HOME" })
        ));

        // With neither, each is refused by `HOME`'s name.
        assert!(matches!(
            Paths::linux_cache_dir(env(&[])),
            Err(PathsError::NotSet { name: "HOME" })
        ));
        assert!(matches!(
            Paths::macos_cache_dir(env(&[])),
            Err(PathsError::NotSet { name: "HOME" })
        ));
        assert!(matches!(
            Paths::linux_cache_dir(env(&[("XDG_CACHE_HOME", "cache")])),
            Err(PathsError::NotAbsolute {
                name: "XDG_CACHE_HOME",
                ..
            })
        ));
    }

    #[test]
    fn found_with_xdg_runtime_dir_and_uid_unset() {
        let paths = Paths::linux(env(&[("HOME", "/root")]), 0).unwrap();
        assert_eq!(paths.data_dir(), Path::new("/root/.local/share/lusid"));
        assert_eq!(paths.cache_dir(), Path::new("/root/.cache/lusid"));
        assert_eq!(paths.runtime_dir(), Path::new("/run/user/0/lusid"));
    }

    #[test]
    fn a_set_xdg_runtime_dir_wins_over_the_uid() {
        let paths = Paths::linux(
            env(&[("HOME", "/home/alice"), ("XDG_RUNTIME_DIR", "/tmp/rt")]),
            1000,
        )
        .unwrap();
        assert_eq!(paths.runtime_dir(), Path::new("/tmp/rt/lusid"));
    }

    #[test]
    fn an_xdg_runtime_dir_that_is_not_unicode_is_refused() {
        let var = |name: &str| match name {
            "HOME" => Ok("/root".to_owned()),
            "XDG_RUNTIME_DIR" => Err(VarError::NotUnicode("\u{fffd}".into())),
            _ => Err(VarError::NotPresent),
        };
        let error = Paths::linux(var, 0).unwrap_err();
        assert!(
            matches!(
                error,
                PathsError::NotUnicode {
                    name: "XDG_RUNTIME_DIR",
                    ..
                }
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("XDG_RUNTIME_DIR"), "{error}");
    }

    /// The directory of a [`Paths`] that one variable gives.
    type Dir = fn(&Paths) -> &Path;

    /// Each XDG variable, and the directory it gives.
    const XDG: [(&str, Dir); 4] = [
        ("XDG_DATA_HOME", Paths::data_dir),
        ("XDG_CACHE_HOME", Paths::cache_dir),
        ("XDG_RUNTIME_DIR", Paths::runtime_dir),
        ("XDG_STATE_HOME", Paths::state_dir),
    ];

    #[test]
    fn an_empty_xdg_variable_counts_as_not_set_for_root_and_for_any_other_user() {
        for uid in [0, 1000] {
            let unset = Paths::linux(env(&[("HOME", "/home/alice")]), uid).unwrap();
            for (name, dir) in XDG {
                let empty = Paths::linux(env(&[("HOME", "/home/alice"), (name, "")]), uid)
                    .unwrap_or_else(|error| panic!("{name} empty, uid {uid}: {error}"));

                assert_eq!(dir(&empty), dir(&unset), "{name} empty, uid {uid}");
            }
        }
    }

    #[test]
    fn an_xdg_variable_that_is_no_absolute_path_is_refused_by_its_name() {
        for (name, _) in XDG {
            for value in ["lusid", "./state", "~/state"] {
                let error =
                    Paths::linux(env(&[("HOME", "/home/alice"), (name, value)]), 1000).unwrap_err();

                assert!(
                    matches!(&error, PathsError::NotAbsolute { name: named, value: held } if named == &name && held == value),
                    "{name}={value}: {error:?}"
                );
                let message = error.to_string();
                assert!(
                    message.contains(name) && message.contains(value),
                    "{message}"
                );
            }
        }
    }

    #[test]
    fn a_home_that_is_not_set_where_a_directory_needs_it_is_refused_by_its_name() {
        // Each directory read from `HOME` where its variable is not set.
        let set = |except: &str| -> Vec<(&str, &str)> {
            [
                ("XDG_DATA_HOME", "/tmp/data"),
                ("XDG_CACHE_HOME", "/tmp/cache"),
                ("XDG_STATE_HOME", "/tmp/state"),
            ]
            .into_iter()
            .filter(|(name, _)| *name != except)
            .collect()
        };
        for needs_home in ["XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"] {
            let error = Paths::linux(env(&set(needs_home)), 1000).unwrap_err();

            assert!(
                matches!(error, PathsError::NotSet { name: "HOME" }),
                "{needs_home} not set: {error:?}"
            );
            assert!(error.to_string().contains("HOME"), "{error}");
        }

        // A `HOME` that is empty, or no absolute path, is refused by its
        // name too: it would put a directory wherever the run was started.
        for value in ["", "home/alice"] {
            let error = Paths::linux(env(&[("HOME", value)]), 1000).unwrap_err();
            assert!(
                matches!(&error, PathsError::NotAbsolute { name: "HOME", value: held } if held == value),
                "{error:?}"
            );
        }

        // Where no directory needs it, none is refused, and root's state
        // directory needs none.
        Paths::linux(env(&set("")), 1000).unwrap();
        Paths::linux(env(&set("XDG_STATE_HOME")), 0).unwrap();
    }

    #[test]
    fn the_state_directory_is_the_machine_s_for_root_and_under_home_for_any_other_user() {
        // Root's does not follow `HOME`, which `sudo` may leave as the
        // home of the user who called it.
        for home in ["/root", "/home/alice"] {
            let paths = Paths::linux(env(&[("HOME", home)]), 0).unwrap();
            assert_eq!(paths.state_dir(), Path::new("/var/lib/lusid"));
        }

        let paths = Paths::linux(env(&[("HOME", "/home/alice")]), 1000).unwrap();
        assert_eq!(
            paths.state_dir(),
            Path::new("/home/alice/.local/state/lusid")
        );
    }

    #[test]
    fn a_set_xdg_state_home_wins_for_root_and_for_any_other_user() {
        for uid in [0, 1000] {
            let paths = Paths::linux(
                env(&[("HOME", "/home/alice"), ("XDG_STATE_HOME", "/tmp/state")]),
                uid,
            )
            .unwrap();
            assert_eq!(paths.state_dir(), Path::new("/tmp/state/lusid"));
        }
    }

    #[test]
    fn the_uid_variable_is_not_read() {
        let paths = Paths::linux(env(&[("HOME", "/home/alice"), ("UID", "1234")]), 1000).unwrap();
        assert_eq!(paths.runtime_dir(), Path::new("/run/user/1000/lusid"));
    }

    #[test]
    fn macos_gives_a_user_four_directories_under_their_library_and_root_the_machine_s_state_directory()
     {
        let user = Paths::macos(env(&[("HOME", "/Users/alice")]), 501).unwrap();
        assert_eq!(
            user.data_dir(),
            Path::new("/Users/alice/Library/Application Support/lusid")
        );
        assert_eq!(
            user.cache_dir(),
            Path::new("/Users/alice/Library/Caches/lusid")
        );
        assert_eq!(
            user.runtime_dir(),
            Path::new("/Users/alice/Library/Caches/lusid")
        );
        assert_eq!(
            user.state_dir(),
            Path::new("/Users/alice/Library/Application Support/lusid/state")
        );

        // Root's state directory does not follow `HOME`, which `sudo` may
        // leave as the home of the user who called it. The other three do.
        for home in ["/var/root", "/Users/alice"] {
            let root = Paths::macos(env(&[("HOME", home)]), 0).unwrap();
            let library = Path::new(home).join("Library");
            assert_eq!(root.data_dir(), library.join("Application Support/lusid"));
            assert_eq!(root.cache_dir(), library.join("Caches/lusid"));
            assert_eq!(root.runtime_dir(), library.join("Caches/lusid"));
            assert_eq!(
                root.state_dir(),
                Path::new("/Library/Application Support/lusid")
            );
        }
    }

    #[test]
    fn macos_refuses_a_home_that_is_not_set_or_is_no_absolute_path_by_its_name() {
        for uid in [0, 501] {
            let error = Paths::macos(env(&[]), uid).unwrap_err();
            assert!(
                matches!(error, PathsError::NotSet { name: "HOME" }),
                "uid {uid}: {error:?}"
            );
            assert!(error.to_string().contains("HOME"), "{error}");

            for value in ["", "Users/alice", "~"] {
                let error = Paths::macos(env(&[("HOME", value)]), uid).unwrap_err();
                assert!(
                    matches!(&error, PathsError::NotAbsolute { name: "HOME", value: held } if held == value),
                    "uid {uid}, HOME={value}: {error:?}"
                );
                let message = error.to_string();
                assert!(message.contains("HOME"), "{message}");
            }
        }
    }

    #[test]
    fn macos_reads_no_xdg_variable() {
        let set = [
            ("HOME", "/Users/alice"),
            ("XDG_DATA_HOME", "/tmp/data"),
            ("XDG_CACHE_HOME", "/tmp/cache"),
            ("XDG_RUNTIME_DIR", "/tmp/rt"),
            ("XDG_STATE_HOME", "state"),
        ];
        for uid in [0, 501] {
            let with = Paths::macos(env(&set), uid).unwrap();
            let without = Paths::macos(env(&[("HOME", "/Users/alice")]), uid).unwrap();
            for (name, dir) in XDG {
                assert_eq!(dir(&with), dir(&without), "{name}, uid {uid}");
            }
        }
    }

    /// `LOCALAPPDATA` as a session on a Windows 11 machine held it, with
    /// the user's name changed.
    const LOCAL_APP_DATA_OF_A_USER: &str = r"C:\Users\alice\AppData\Local";

    #[test]
    fn windows_gives_a_user_four_directories_under_lusid_in_their_local_app_data_and_reads_no_other_variable()
     {
        let paths = Paths::windows(|name| match name {
            "LOCALAPPDATA" => Ok(LOCAL_APP_DATA_OF_A_USER.to_owned()),
            other => panic!("{other} is read, and LOCALAPPDATA alone gives the directories"),
        })
        .unwrap();

        let lusid = r"C:\Users\alice\AppData\Local\lusid";
        assert_eq!(paths.data_dir(), Path::new(lusid));
        assert_eq!(paths.cache_dir(), Path::new(&format!(r"{lusid}\cache")));
        assert_eq!(paths.runtime_dir(), paths.cache_dir());
        assert_eq!(paths.state_dir(), Path::new(&format!(r"{lusid}\state")));
    }

    #[test]
    fn windows_gives_the_cache_directory_alone_from_the_same_variable_and_refuses_it_by_its_name() {
        let cache = Paths::windows_cache_dir(|name| match name {
            "LOCALAPPDATA" => Ok(LOCAL_APP_DATA_OF_A_USER.to_owned()),
            other => panic!("{other} is read, and LOCALAPPDATA alone gives the cache"),
        })
        .unwrap();
        assert_eq!(
            cache,
            Path::new(r"C:\Users\alice\AppData\Local\lusid\cache")
        );

        let refused = Paths::windows_cache_dir(env(&[])).unwrap_err();
        assert!(
            matches!(
                refused,
                PathsError::NotSet {
                    name: "LOCALAPPDATA"
                }
            ),
            "{refused:?}"
        );
    }

    #[test]
    fn windows_names_lusid_s_directory_under_a_drive_s_root_with_one_backslash() {
        let paths = Paths::windows(env(&[("LOCALAPPDATA", r"D:\")])).unwrap();

        assert_eq!(paths.data_dir(), Path::new(r"D:\lusid"));
        assert_eq!(paths.state_dir(), Path::new(r"D:\lusid\state"));
    }

    #[test]
    fn windows_names_the_machine_s_own_directory_under_its_program_data_and_refuses_that_variable_by_its_name()
     {
        let read = |value: &'static str| {
            Paths::windows_machines_dir(move |name: &str| match name {
                "ProgramData" => Ok(value.to_owned()),
                other => panic!("{other} is read, and ProgramData alone gives the directory"),
            })
        };

        assert_eq!(
            read(r"C:\ProgramData").unwrap(),
            Path::new(r"C:\ProgramData\lusid")
        );
        assert_eq!(read(r"D:\").unwrap(), Path::new(r"D:\lusid"));

        // A user's own directory stands in for nothing.
        let error = Paths::windows_machines_dir(env(&[("LOCALAPPDATA", LOCAL_APP_DATA_OF_A_USER)]))
            .unwrap_err();
        assert!(
            matches!(
                error,
                PathsError::NotSet {
                    name: "ProgramData"
                }
            ),
            "{error:?}"
        );

        for value in ["", "ProgramData", "C:/ProgramData", r"C:\ProgramData\"] {
            let error = read(value).unwrap_err();
            assert!(
                matches!(&error, PathsError::NotFromADrive { name: "ProgramData", value: held } if held == value),
                "ProgramData={value}: {error:?}"
            );
            assert!(error.to_string().contains("ProgramData"), "{error}");
        }
    }

    #[test]
    fn windows_refuses_a_local_app_data_that_is_not_set_or_is_no_path_from_a_drive_s_root_by_its_name()
     {
        // A `HOME` and a `TEMP` stand in for nothing.
        let others = [("HOME", r"C:\Users\alice"), ("TEMP", r"C:\Temp")];
        let error = Paths::windows(env(&others)).unwrap_err();
        assert!(
            matches!(
                error,
                PathsError::NotSet {
                    name: "LOCALAPPDATA"
                }
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("LOCALAPPDATA"), "{error}");

        for value in [
            "",
            "AppData",
            r"\Users\alice\AppData\Local",
            "C:Users",
            "C:/Users/alice/AppData/Local",
            r"C:\Users\alice\AppData\Local\",
            r"C:\Users\alice\..\AppData",
            r"\\server\share\AppData",
            "/home/alice",
        ] {
            let error = Paths::windows(env(&[("LOCALAPPDATA", value)])).unwrap_err();
            assert!(
                matches!(&error, PathsError::NotFromADrive { name: "LOCALAPPDATA", value: held } if held == value),
                "LOCALAPPDATA={value}: {error:?}"
            );
            let message = error.to_string();
            assert!(message.contains("LOCALAPPDATA"), "{message}");
        }
    }
}
