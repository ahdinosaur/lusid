use std::ffi::OsString;

use thiserror::Error;

use lusid_ctx::{Context as BaseContext, ContextError as BaseContextError};
use lusid_http::HttpClient;
use lusid_system::Arch;

use crate::paths::{ExecutablePaths, ExecutablePathsError, Paths};

#[derive(Error, Debug)]
pub enum ContextError {
    #[error(transparent)]
    Context(#[from] BaseContextError),

    #[error(transparent)]
    ExecutablePaths(#[from] ExecutablePathsError),
}

/// VM-crate-internal context: the pieces of the base [`BaseContext`] that the
/// VM pipeline touches (HTTP for image downloads, filesystem paths for
/// images/instances, resolved executable paths for the QEMU of the VM's
/// arch, qemu-img and mkisofs).
#[derive(Debug, Clone)]
pub struct Context {
    http_client: HttpClient,
    paths: Paths,
    executables: ExecutablePaths,
}

impl Context {
    /// The context of a VM of `arch`, whose programs are found in `path`,
    /// a list as `PATH` holds one.
    pub fn create(
        base: &mut BaseContext,
        arch: Arch,
        path: Option<OsString>,
    ) -> Result<Self, ContextError> {
        let http_client = base.http_client().clone();
        let paths = Paths::new(base.paths().clone());
        let executables = ExecutablePaths::on(arch, path)?;
        Ok(Self {
            http_client,
            paths,
            executables,
        })
    }

    pub fn http_client(&mut self) -> &mut HttpClient {
        &mut self.http_client
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    pub fn executables(&self) -> &ExecutablePaths {
        &self.executables
    }
}
