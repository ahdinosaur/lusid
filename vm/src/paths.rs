use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use thiserror::Error;
use which::which_in_global;

use lusid_ctx::Paths as BasePaths;
use lusid_system::Arch;

/// Base paths specialised for this crate. Cacheable downloads (guest images +
/// sums) live under `cache_dir/vm/images`; per-VM mutable state (overlays,
/// OVMF vars, kernel, cloud-init, keypair, pid) lives under
/// `data_dir/vm/instances/<id>`, and the file a start of that VM locks at
/// `data_dir/vm/locks/<id>`.
#[derive(Debug, Clone)]
pub struct Paths {
    base: BasePaths,
}

impl Paths {
    pub fn new(base: BasePaths) -> Self {
        Self { base }
    }

    pub fn cache_dir(&self) -> &Path {
        self.base.cache_dir()
    }

    pub fn images_dir(&self) -> PathBuf {
        self.base.cache_dir().join("vm/images")
    }

    pub fn image_file(&self, image_file_name: &str) -> PathBuf {
        self.images_dir().join(image_file_name)
    }

    pub fn instances_dir(&self) -> PathBuf {
        self.base.data_dir().join("vm/instances")
    }

    pub fn instance_dir(&self, instance_id: &str) -> PathBuf {
        self.instances_dir().join(instance_id)
    }

    /// The file a start of this instance locks. Beside the instance
    /// directories and in none, since a start may remove one.
    pub fn instance_lock(&self, instance_id: &str) -> PathBuf {
        self.base.data_dir().join("vm/locks").join(instance_id)
    }
}

/// A program a VM needs that is not on the `PATH`. The refusal names it,
/// and a person installs it, as lusid's installation guide says.
#[derive(Error, Debug)]
#[error(
    "a dev VM of this machine needs `{program}`, and it is not on the PATH ({source}): \
     lusid's installation guide, \"For dev VMs (local QEMU)\", says what to install"
)]
pub struct ExecutablePathsError {
    program: &'static str,
    #[source]
    source: which::Error,
}

/// The QEMU that runs a VM of `arch`.
fn qemu_system(arch: Arch) -> &'static str {
    match arch {
        Arch::X86_64 => "qemu-system-x86_64",
        Arch::Aarch64 => "qemu-system-aarch64",
    }
}

/// Absolute paths to the external programs a VM of one arch runs: its
/// QEMU, `qemu-img` and `mkisofs`. Found on the `PATH` at
/// [`Context`](crate::context::Context) construction, before a setup, so
/// a program that is missing is refused by its name rather than met deep
/// inside one. The QEMU of another arch is not looked for.
#[derive(Debug, Clone)]
pub struct ExecutablePaths {
    qemu: PathBuf,
    qemu_img: PathBuf,
    mkisofs: PathBuf,
}

impl ExecutablePaths {
    pub fn new(arch: Arch) -> Result<ExecutablePaths, ExecutablePathsError> {
        Self::on(arch, env::var_os("PATH"))
    }

    /// Find each program in `path`, a list as `PATH` holds one, and never
    /// in the current directory. A test hands its own, since `PATH` is the
    /// whole process's.
    fn on(arch: Arch, path: Option<OsString>) -> Result<ExecutablePaths, ExecutablePathsError> {
        let find = |program: &'static str| {
            which_in_global(program, path.as_ref())
                .and_then(|mut found| found.next().ok_or(which::Error::CannotFindBinaryPath))
                .map_err(|source| ExecutablePathsError { program, source })
        };
        Ok(ExecutablePaths {
            qemu: find(qemu_system(arch))?,
            qemu_img: find("qemu-img")?,
            mkisofs: find("mkisofs")?,
        })
    }

    pub fn qemu(&self) -> &Path {
        &self.qemu
    }

    pub fn qemu_img(&self) -> &Path {
        &self.qemu_img
    }

    pub fn mkisofs(&self) -> &Path {
        &self.mkisofs
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// A `PATH` of one scratch directory that holds a stand-in, an
    /// executable file, for each of `programs`.
    fn path_with(programs: &[&str]) -> (tempfile::TempDir, OsString) {
        let dir = tempfile::tempdir().expect("a scratch directory");
        for program in programs {
            let file = dir.path().join(program);
            std::fs::write(&file, "#!/bin/sh\n").expect("write a stand-in");
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))
                .expect("make the stand-in executable");
        }
        let path = dir.path().as_os_str().to_owned();
        (dir, path)
    }

    #[test]
    fn a_program_a_vm_needs_that_is_not_on_the_path_is_refused_by_its_name() {
        let needs = ["qemu-system-x86_64", "qemu-img", "mkisofs"];
        for missing in needs {
            let others: Vec<&str> = needs.into_iter().filter(|p| *p != missing).collect();
            let (_dir, path) = path_with(&others);

            let refusal =
                ExecutablePaths::on(Arch::X86_64, Some(path)).expect_err("a program is missing");

            assert_eq!(refusal.program, missing);
            let message = refusal.to_string();
            assert!(
                message.contains(&format!("`{missing}`")),
                "the refusal names `{missing}`: {message}"
            );
            assert!(
                message.contains("For dev VMs (local QEMU)"),
                "the refusal says where to read what a dev VM needs: {message}"
            );
        }
    }

    #[test]
    fn an_x86_64_vm_is_looked_for_with_no_qemu_system_aarch64_on_the_path_and_is_not_refused_for_it_where_an_aarch64_vm_is()
     {
        let (dir, path) = path_with(&["qemu-system-x86_64", "qemu-img", "mkisofs"]);

        let found = ExecutablePaths::on(Arch::X86_64, Some(path.clone()))
            .expect("an x86-64 VM needs no qemu-system-aarch64");
        assert_eq!(found.qemu(), dir.path().join("qemu-system-x86_64"));

        let refusal =
            ExecutablePaths::on(Arch::Aarch64, Some(path)).expect_err("an aarch64 VM needs it");
        assert_eq!(refusal.program, "qemu-system-aarch64");
    }
}
