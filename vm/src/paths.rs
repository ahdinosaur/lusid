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

/// The refusal of a VM that is given a directory of this machine where no
/// `virtiofsd`, the daemon that serves the directory, is found. It names
/// every place that was looked in, and the package that brings the program.
#[derive(Error, Debug)]
#[error(
    "a dev VM that mounts the project's directory needs `virtiofsd`, and it is not on the \
     PATH{}: install the package `virtiofsd`, as lusid's installation guide, \
     \"For dev VMs (local QEMU)\", says",
    nor_at(.looked)
)]
pub struct NoVirtiofsd {
    /// Each place beside the `PATH` that was looked in, in order.
    looked: Vec<PathBuf>,
}

fn nor_at(looked: &[PathBuf]) -> String {
    looked
        .iter()
        .map(|place| format!(" nor at {}", place.display()))
        .collect()
}

/// Where the programs of a VM are looked for. A test hands its own, so
/// that it reads no program of the machine it runs on.
#[derive(Debug, Clone)]
pub struct Places {
    /// A list as `PATH` holds one. The `PATH` is the whole process's.
    pub path: Option<OsString>,
    /// Where `virtiofsd` is looked for once the `PATH` holds none, in
    /// order: a distribution may put it on no `PATH`.
    pub virtiofsd: Vec<PathBuf>,
}

impl Places {
    /// This machine's: its `PATH`, then where a distribution's package
    /// puts `virtiofsd`. Debian 13's `virtiofsd` 1.13.2-1+deb13u1 holds
    /// `/usr/libexec/virtiofsd`, and Arch's 1.15.0-1 `/usr/lib/virtiofsd`,
    /// each read in the package's list of files.
    pub fn of_this_machine() -> Self {
        Self {
            path: std::env::var_os("PATH"),
            virtiofsd: vec![
                PathBuf::from("/usr/libexec/virtiofsd"),
                PathBuf::from("/usr/lib/virtiofsd"),
            ],
        }
    }
}

/// Whether `path` is a file its mode lets someone run.
fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(path)
        .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

/// The QEMU that runs a VM of `arch`.
fn qemu_system(arch: Arch) -> &'static str {
    match arch {
        Arch::X86_64 => "qemu-system-x86_64",
        Arch::Aarch64 => "qemu-system-aarch64",
    }
}

/// Absolute paths to the external programs a VM of one arch runs: its
/// QEMU, `qemu-img` and `mkisofs`, and `virtiofsd` for a VM that is given
/// a directory. Found at [`Context`](crate::context::Context)
/// construction, before a setup, so a program that is missing is refused
/// by its name rather than met deep inside one. The QEMU of another arch
/// is not looked for, and neither is `virtiofsd` for a VM with no share.
#[derive(Debug, Clone)]
pub struct ExecutablePaths {
    qemu: PathBuf,
    qemu_img: PathBuf,
    mkisofs: PathBuf,
    virtiofsd: Option<PathBuf>,
}

/// A program of a VM that was not found.
#[derive(Error, Debug)]
pub enum MissingProgram {
    /// A program every VM needs is not on the `PATH`. The refusal is the
    /// whole message, and names the program.
    #[error(transparent)]
    OnThePath(#[from] ExecutablePathsError),

    /// A VM with a share found no `virtiofsd`. The refusal is the whole
    /// message, and names each place and the package.
    #[error(transparent)]
    Virtiofsd(#[from] NoVirtiofsd),
}

impl ExecutablePaths {
    /// Find each program in `places`: on its `PATH`, and never in the
    /// current directory. `virtiofsd` is looked for where `shares` says
    /// the VM is given a directory, and nowhere else: on the `PATH`, then
    /// at each of the places' own for it.
    pub fn on(
        arch: Arch,
        places: &Places,
        shares: bool,
    ) -> Result<ExecutablePaths, MissingProgram> {
        let on_the_path = |program: &'static str| {
            which_in_global(program, places.path.as_ref())
                .and_then(|mut found| found.next().ok_or(which::Error::CannotFindBinaryPath))
        };
        let find = |program: &'static str| {
            on_the_path(program).map_err(|source| ExecutablePathsError { program, source })
        };
        let virtiofsd = || {
            on_the_path("virtiofsd")
                .ok()
                .or_else(|| {
                    places
                        .virtiofsd
                        .iter()
                        .find(|place| is_program(place))
                        .cloned()
                })
                .ok_or_else(|| NoVirtiofsd {
                    looked: places.virtiofsd.clone(),
                })
        };
        Ok(ExecutablePaths {
            qemu: find(qemu_system(arch))?,
            qemu_img: find("qemu-img")?,
            mkisofs: find("mkisofs")?,
            virtiofsd: shares.then(virtiofsd).transpose()?,
        })
    }

    /// The daemon that serves a VM its share. `None` for a VM with none,
    /// for which it was not looked for.
    pub fn virtiofsd(&self) -> Option<&Path> {
        self.virtiofsd.as_deref()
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
    fn path_with(programs: &[&str]) -> (tempfile::TempDir, Places) {
        let dir = tempfile::tempdir().expect("a scratch directory");
        for program in programs {
            stand_in(&dir.path().join(program));
        }
        let places = Places {
            path: Some(dir.path().as_os_str().to_owned()),
            virtiofsd: Vec::new(),
        };
        (dir, places)
    }

    /// An executable file at `file`, which stands in for a program.
    fn stand_in(file: &Path) {
        std::fs::write(file, "#!/bin/sh\n").expect("write a stand-in");
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))
            .expect("make the stand-in executable");
    }

    const NEEDS: [&str; 3] = ["qemu-system-x86_64", "qemu-img", "mkisofs"];

    /// The places hold every other program a VM needs. Neither of the two
    /// places of the test's own holds a `virtiofsd`: one is not there, and
    /// one is a file nobody can run.
    #[test]
    fn a_vm_with_a_share_and_no_virtiofsd_where_lusid_looks_is_refused_by_an_error_that_names_virtiofsd_the_package_and_each_place_and_a_vm_with_no_share_is_not()
     {
        let (dir, mut places) = path_with(&NEEDS);
        let not_there = dir.path().join("libexec/virtiofsd");
        let not_a_program = dir.path().join("lib-virtiofsd");
        std::fs::write(&not_a_program, "").expect("a file that is no program");
        places.virtiofsd = vec![not_there.clone(), not_a_program.clone()];

        let refusal =
            ExecutablePaths::on(Arch::X86_64, &places, true).expect_err("no virtiofsd is there");

        assert!(
            matches!(refusal, MissingProgram::Virtiofsd(_)),
            "{refusal:?}"
        );
        assert_eq!(
            refusal.to_string(),
            format!(
                "a dev VM that mounts the project's directory needs `virtiofsd`, and it is not \
                 on the PATH nor at {} nor at {}: install the package `virtiofsd`, as lusid's \
                 installation guide, \"For dev VMs (local QEMU)\", says",
                not_there.display(),
                not_a_program.display()
            )
        );

        let found = ExecutablePaths::on(Arch::X86_64, &places, false)
            .expect("a VM with no share needs no virtiofsd");
        assert_eq!(found.virtiofsd(), None);
    }

    /// Debian's package puts the daemon on no `PATH`.
    #[test]
    fn virtiofsd_is_found_on_the_path_first_and_else_at_the_first_place_of_its_own_that_holds_a_program()
     {
        let (dir, mut places) = path_with(&NEEDS);
        let libexec = dir.path().join("libexec-virtiofsd");
        stand_in(&libexec);
        places.virtiofsd = vec![dir.path().join("not-there"), libexec.clone()];

        let found = ExecutablePaths::on(Arch::X86_64, &places, true).expect("a virtiofsd is there");
        assert_eq!(found.virtiofsd(), Some(libexec.as_path()));

        stand_in(&dir.path().join("virtiofsd"));
        let found = ExecutablePaths::on(Arch::X86_64, &places, true).expect("a virtiofsd is there");
        assert_eq!(
            found.virtiofsd(),
            Some(dir.path().join("virtiofsd").as_path())
        );
    }

    #[test]
    fn a_program_a_vm_needs_that_is_not_on_the_path_is_refused_by_its_name() {
        for missing in NEEDS {
            let others: Vec<&str> = NEEDS.into_iter().filter(|p| *p != missing).collect();
            let (_dir, places) = path_with(&others);

            let refusal = ExecutablePaths::on(Arch::X86_64, &places, false)
                .expect_err("a program is missing");

            let MissingProgram::OnThePath(refusal) = refusal else {
                panic!("not a program missing from the PATH: {refusal:?}");
            };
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
        let (dir, places) = path_with(&NEEDS);

        let found = ExecutablePaths::on(Arch::X86_64, &places, false)
            .expect("an x86-64 VM needs no qemu-system-aarch64");
        assert_eq!(found.qemu(), dir.path().join("qemu-system-x86_64"));

        let refusal =
            ExecutablePaths::on(Arch::Aarch64, &places, false).expect_err("an aarch64 VM needs it");
        let MissingProgram::OnThePath(refusal) = refusal else {
            panic!("not a program missing from the PATH: {refusal:?}");
        };
        assert_eq!(refusal.program, "qemu-system-aarch64");
    }
}
