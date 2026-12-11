//! Shared runtime context passed through the planning and apply pipeline.
//!
//! A [`Context`] bundles things every stage needs: the plan root directory (used to
//! resolve `HostPath` params relative to the source file), platform-specific data/cache
//! paths ([`Paths`]), a reusable HTTP client, the decrypted secrets, and what the
//! machine's lock holds ([`Locked`]). Construct once per run and hand it
//! down; prefer adding fields here over threading new arguments everywhere.

mod paths;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use lusid_http::HttpClient;
use lusid_secrets::Secrets;
use thiserror::Error;

pub use crate::paths::{Paths, PathsError};

#[derive(Error, Debug)]
pub enum ContextError {
    #[error(transparent)]
    Paths(#[from] PathsError),
}

/// What a machine's lock holds, for an operation that fetches or
/// installs a package on a locked machine: `docs/reference/lock.md` has
/// the lock.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Locked {
    /// Each package file the lock holds, in the lock's order.
    pub files: Vec<LockedFile>,

    /// Whether the lock holds a source at an instant. Such a source's
    /// index is as old as its instant, so a fetch does not hold its age
    /// against it.
    pub at_an_instant: bool,
}

/// One package file a lock holds: the package's name, its version and
/// its architecture, as dpkg writes each, and the SHA-256 of the file,
/// in lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedFile {
    /// The package's name.
    pub package: String,
    /// The version the lock holds.
    pub version: String,
    /// The architecture, as `amd64` or `all`.
    pub arch: String,
    /// The SHA-256 of the package's file, in lowercase hex.
    pub sha256: String,
}

impl Locked {
    /// What the lock holds for `package` of the architecture `arch`.
    pub fn file(&self, package: &str, arch: &str) -> Option<&LockedFile> {
        let is_it = |file: &&LockedFile| file.package == package && file.arch == arch;
        self.files.iter().find(is_it)
    }
}

/// Runtime context for a lusid invocation - plan root, XDG paths, HTTP client,
/// decrypted secrets bundle, and what the machine's lock holds.
#[derive(Debug, Clone)]
pub struct Context {
    root: PathBuf,
    paths: Paths,
    http: HttpClient,
    secrets: Secrets,
    locked: Option<Arc<Locked>>,
}

impl Context {
    pub fn create(root: &Path) -> Result<Self, ContextError> {
        Ok(Self::with_paths(root, Paths::create()?))
    }

    /// A context over directories the caller picks, where the user's own
    /// must stay untouched: a test of an operation that stages a file.
    pub fn with_paths(root: &Path, paths: Paths) -> Self {
        Self {
            root: root.to_path_buf(),
            paths,
            http: HttpClient::new(),
            secrets: Secrets::empty(),
            locked: None,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    pub fn http_client(&mut self) -> &mut HttpClient {
        &mut self.http
    }

    pub fn secrets(&self) -> &Secrets {
        &self.secrets
    }

    pub fn set_secrets(&mut self, secrets: Secrets) {
        self.secrets = secrets;
    }

    /// What the machine's lock holds, and `None` on a machine that
    /// floats.
    pub fn locked(&self) -> Option<Arc<Locked>> {
        self.locked.clone()
    }

    /// Hand the run what its machine's lock holds.
    pub fn set_locked(&mut self, locked: Locked) {
        self.locked = Some(Arc::new(locked));
    }
}
