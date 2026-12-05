//! Platform-specific directories (data/cache/runtime/state) for lusid.
//!
//! On Linux follows the XDG Base Directory spec; on macOS uses `~/Library` conventions;
//! on Windows uses `%LOCALAPPDATA%` / `%TEMP%`. Each directory is suffixed with the
//! project name.
//
// Inspiration: https://github.com/cubic-vm/cubic/blob/68566f79d72e2037bce1b75246d92e6da7b999e5/src/env/environment_factory.rs

use std::{
    env::{self, VarError},
    path::{Path, PathBuf},
};
use thiserror::Error;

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

/// Where root keeps state that belongs to the machine, and no login
/// session: lusid's is `/var/lib/lusid`.
#[cfg(target_os = "linux")]
const SYSTEM_STATE_DIR: &str = "/var/lib";

#[derive(Error, Debug, Clone)]
pub enum PathsError {
    #[error(transparent)]
    Var(#[from] VarError),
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
    #[cfg(target_os = "linux")]
    fn linux(
        var: impl Fn(&str) -> Result<String, VarError>,
        uid: u32,
    ) -> Result<Paths, PathsError> {
        let data_dirs: PathBuf = var("XDG_DATA_HOME")
            .or_else(|_| var("HOME").map(|home| format!("{home}/.local/share")))
            .map(From::from)?;
        let cache_dirs: PathBuf = var("XDG_CACHE_HOME")
            .or_else(|_| var("HOME").map(|home| format!("{home}/.cache")))
            .map(From::from)?;
        let runtime_dirs: PathBuf = match var("XDG_RUNTIME_DIR") {
            Ok(dir) => dir.into(),
            Err(VarError::NotPresent) => {
                let dir = format!("/run/user/{uid}");
                tracing::debug!(%dir, "XDG_RUNTIME_DIR is not set, so the runtime directory is named from the uid");
                dir.into()
            }
            Err(error) => return Err(error.into()),
        };
        let state_dirs: PathBuf = match var("XDG_STATE_HOME") {
            Ok(dir) => dir.into(),
            Err(VarError::NotPresent) if uid == 0 => SYSTEM_STATE_DIR.into(),
            Err(VarError::NotPresent) => var("HOME")
                .map(|home| format!("{home}/.local/state"))?
                .into(),
            Err(error) => return Err(error.into()),
        };

        Ok(Paths::new(
            data_dirs.join(PROJECT_NAME),
            cache_dirs.join(PROJECT_NAME),
            runtime_dirs.join(PROJECT_NAME),
            state_dirs.join(PROJECT_NAME),
        ))
    }

    #[cfg(target_os = "macos")]
    pub fn create() -> Result<Paths, PathsError> {
        let home_dir: PathBuf = Self::var("HOME").map(From::from)?;
        Ok(Paths::new(
            home_dir.join("Library").join(PROJECT_NAME),
            home_dir.join("Library").join("Caches").join(PROJECT_NAME),
            home_dir.join("Library").join("Caches").join(PROJECT_NAME),
            home_dir.join("Library").join(PROJECT_NAME).join("state"),
        ))
    }

    #[cfg(target_os = "windows")]
    pub fn create() -> Result<Paths, PathsError> {
        let local_app_data_dir: PathBuf = Self::var("LOCALAPPDATA").map(From::from)?;
        let temp_dir: PathBuf = Self::var("TEMP").map(From::from)?;
        Ok(Paths::new(
            local_app_data_dir.join(PROJECT_NAME),
            temp_dir.join(PROJECT_NAME),
            temp_dir.join(PROJECT_NAME),
            local_app_data_dir.join(PROJECT_NAME).join("state"),
        ))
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

    #[cfg(not(target_os = "linux"))]
    fn var(var: &str) -> Result<String, PathsError> {
        env::var(var).map_err(From::from)
    }
}

#[cfg(all(test, target_os = "linux"))]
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
            matches!(error, PathsError::Var(VarError::NotUnicode(_))),
            "{error:?}"
        );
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
}
