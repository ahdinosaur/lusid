mod lock;
mod paths;
mod setup;
mod start;

use self::lock::*;
use self::paths::*;
use self::setup::*;
use self::start::*;

use lusid_ctx::Context as BaseContext;
use lusid_fs::{self as fs, FsError};
use lusid_machine::Machine;
use lusid_ssh::{SshKeypair, SshKeypairError};
use lusid_system::{Arch, CpuCount, DiskSize, Linux, MemorySize};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::num::ParseIntError;
use std::time::Duration;
use std::{
    fmt::Display,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    str::FromStr,
};
use thiserror::Error;
use tokio::net::UnixStream;
use tokio::time::sleep;

use crate::{
    context::{Context, ContextError},
    utils::is_tcp_port_open,
};

/// Inputs for [`Vm::run`]: which instance to (re)use, what [`Machine`] image
/// to run, and any additional guest ports to forward beyond SSH.
pub struct VmOptions<'a> {
    pub instance_id: &'a str,
    pub machine: &'a Machine,
    pub ports: Vec<VmPort>,
}

#[derive(Error, Debug)]
pub enum VmError {
    #[error(transparent)]
    Context(#[from] ContextError),

    #[error(transparent)]
    Setup(#[from] VmSetupError),

    #[error(transparent)]
    Start(#[from] VmStartError),

    #[error("failed to load ssh keypair")]
    LoadSshKeypair(#[source] SshKeypairError),

    /// The start could not take the instance's lock.
    #[error("failed to take the lock a start of the VM holds: {0}")]
    StartLock(#[from] StartLockError),

    /// Whether the instance's `state.json` is there could not be read.
    #[error("failed to check whether the instance's state exists: {0}")]
    StateExists(#[source] fs::FsError),

    /// The directory a cut setup left could not be removed.
    #[error("failed to remove what a setup that did not end left: {0}")]
    RemoveHalfMade(#[source] fs::FsError),

    /// The connect to the QMP socket failed in a way that says neither that
    /// QEMU runs nor that it is gone.
    #[error("failed to ask the QMP socket {path} whether QEMU runs: {source}")]
    QemuSocket {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to serialize or deserialize state")]
    StateSerde(#[source] serde_json::Error),

    #[error("failed to read state")]
    StateRead(#[source] fs::FsError),

    #[error("failed to write state")]
    StateWrite(#[source] fs::FsError),

    #[error("failed to remove instance dir")]
    RemoveDir(#[source] fs::FsError),

    #[error("failed to read pid")]
    ReadPid(#[source] FsError),

    #[error("failed to parse pid")]
    ParsePid(#[source] ParseIntError),

    #[error("failed to kill pid")]
    KillPid(#[source] nix::errno::Errno),
}

/// A configured (and usually running) VM instance. Serialized to
/// `<instance_dir>/state.json` so that re-running with the same `instance_id`
/// picks up the same overlay, keypair, and forwarded SSH port.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Vm {
    pub id: String,
    pub dir: PathBuf,
    pub arch: Arch,
    pub linux: Linux,
    /// Default SSH login user (e.g. `debian`); image-dependent.
    pub user: String,
    /// Host-side TCP port forwarded to the guest's port 22. Chosen once at
    /// setup time via [`get_free_tcp_port`](crate::utils::get_free_tcp_port)
    /// and persisted so reruns stay reachable at the same address.
    pub ssh_port: u16,
    pub memory_size: Option<MemorySize>,
    pub cpu_count: Option<CpuCount>,
    /// Virtual size of the overlay qcow2, applied at first-create time by
    /// `setup_overlay`. `None` falls back to the crate default.
    pub disk_size: Option<DiskSize>,
    pub ports: Vec<VmPort>,
    pub graphics: Option<bool>,
    pub kvm: Option<bool>,
    /// Image-supplied shell snippet to run over SSH after the guest's port 22
    /// opens, before the caller drives the VM. Lets per-image defaults drain
    /// first-boot races (cloud-init `packages:`, mirror refreshers) that
    /// hold OS-level package locks. Idempotent on re-runs.
    pub ready_check: Option<String>,
}

impl Vm {
    /// Ensure a VM is set up, running, and accepting SSH.
    ///
    /// Idempotent: if `<instance_dir>/state.json` already exists it is loaded
    /// instead of rebuilt, and qemu is only spawned if none answers on the
    /// instance's QMP socket. Blocks until `127.0.0.1:<ssh_port>` answers.
    ///
    /// A directory with no `state.json` is what a setup that was cut left:
    /// it is removed and the VM made again. One start of an instance runs at
    /// a time, across processes, under a lock on a file of the instance's;
    /// another waits its turn, and then finds the VM the first one made.
    pub async fn run(ctx: &mut BaseContext, options: VmOptions<'_>) -> Result<Vm, VmError> {
        let mut ctx = Context::create(ctx)?;

        let VmOptions {
            instance_id,
            machine,
            ports,
        } = options;

        let _lock = StartLock::take(&ctx.paths().instance_lock(instance_id)).await?;

        let instance_dir = ctx.paths().instance_dir(instance_id);
        let instance = match Vm::load_or_clear(&instance_dir).await? {
            Some(instance) => instance,
            None => {
                let setup_options = VmSetupOptions {
                    instance_id,
                    machine,
                    ports,
                };
                let inst = Vm::setup(&mut ctx, setup_options).await?;
                inst.save().await?;
                inst
            }
        };

        if !instance.is_qemu_running().await? {
            instance.start(&mut ctx).await?;

            loop {
                if instance.is_ssh_open() {
                    break;
                }

                sleep(Duration::from_millis(100)).await;
            }
        }

        Ok(instance)
    }

    fn paths(&self) -> VmPaths<'_> {
        VmPaths::new(&self.dir)
    }

    async fn setup(ctx: &mut Context, options: VmSetupOptions<'_>) -> Result<Self, VmError> {
        Ok(setup_instance(ctx, options).await?)
    }

    /// The VM an instance directory holds. Where it holds none, clears the
    /// directory away and returns `None`.
    ///
    /// `state.json` alone says a setup ended: [`save`](Self::save) writes it
    /// last, under another name that is then renamed, so a process that is
    /// cut leaves it whole or not at all. Whatever else the directory holds
    /// without it is what a setup that was cut left, a part-written overlay
    /// among it, and is removed here so that the setup to come starts from
    /// nothing. Call it under the instance's [`StartLock`], or the files
    /// removed may be those of a setup still going.
    ///
    /// Note(cc): this holds for a process that is cut, and not for a machine
    /// that goes down. Nothing syncs the instance's files, so such a machine
    /// can come back with a `state.json` beside an overlay that is not
    /// whole, or with an empty `state.json`, which fails here by name. The
    /// trigger to close it: a dev VM that is kept across the machine's
    /// restarts.
    async fn load_or_clear(instance_dir: &Path) -> Result<Option<Self>, VmError> {
        let state_path = VmPaths::new(instance_dir).state();
        let made = fs::path_exists(&state_path)
            .await
            .map_err(VmError::StateExists)?;
        if !made {
            fs::remove_path(instance_dir)
                .await
                .map_err(VmError::RemoveHalfMade)?;
            return Ok(None);
        }
        let state_str = fs::read_file_to_string(state_path)
            .await
            .map_err(VmError::StateRead)?;
        let instance = serde_json::from_str(&state_str).map_err(VmError::StateSerde)?;
        Ok(Some(instance))
    }

    async fn save(&self) -> Result<(), VmError> {
        let state_path = self.paths().state();
        let state = serde_json::to_string_pretty(self).map_err(VmError::StateSerde)?;
        fs::write_file_atomic(state_path, state.as_bytes())
            .await
            .map_err(VmError::StateWrite)?;
        Ok(())
    }

    /// Delete the instance directory (overlay, OVMF vars, cloud-init, keypair,
    /// state). The caller is responsible for [`stop`](Self::stop)ping qemu
    /// first; removing a running instance's dir is undefined behaviour.
    pub async fn remove(self) -> Result<(), VmError> {
        fs::remove_dir(self.dir).await.map_err(VmError::RemoveDir)?;
        Ok(())
    }

    async fn start(&self, ctx: &mut Context) -> Result<(), VmError> {
        Ok(instance_start(ctx.executables(), self).await?)
    }

    /// Whether this instance's QEMU process is there: whether something
    /// answers on its QMP socket, which QEMU listens on for as long as it
    /// runs.
    ///
    /// `qemu.pid` does not say so. It outlives its process, as the socket's
    /// file does, and its number may by then be another process's. A
    /// connect to a socket file nobody listens on is refused, whoever left
    /// it.
    async fn is_qemu_running(&self) -> Result<bool, VmError> {
        let path = self.paths().qemu_qmp_socket_path();
        match UnixStream::connect(&path).await {
            Ok(_) => Ok(true),
            // A listener whose queue is full is a listener still.
            Err(source) if source.kind() == ErrorKind::WouldBlock => Ok(true),
            Err(source)
                if matches!(
                    source.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) =>
            {
                Ok(false)
            }
            Err(source) => Err(VmError::QemuSocket { path, source }),
        }
    }

    fn is_ssh_open(&self) -> bool {
        is_tcp_port_open(self.ssh_port)
    }

    /// Kill the qemu process via `SIGKILL` on the pid stored in `qemu.pid`.
    /// Does nothing where no QEMU of this instance runs: the pid a dead one
    /// left may be another process's by now.
    ///
    /// Note(cc): this is an unconditional hard kill - no `SIGTERM` grace
    /// period, no QMP `system_powerdown`. Fine for the dev workflow (overlay
    /// disk absorbs the damage), but worth revisiting if guests ever carry
    /// state worth flushing.
    pub async fn stop(&self) -> Result<(), VmError> {
        if !self.is_qemu_running().await? {
            return Ok(());
        }
        let pid_str = fs::read_file_to_string(&self.paths().qemu_pid_path())
            .await
            .map_err(VmError::ReadPid)?;
        // QEMU ends the number with a newline.
        let pid_int: i32 = FromStr::from_str(pid_str.trim()).map_err(VmError::ParsePid)?;
        let pid = Pid::from_raw(pid_int);
        kill(pid, Some(Signal::SIGKILL)).map_err(VmError::KillPid)?;
        Ok(())
    }

    /// Load (or create on first call) the instance's ed25519 SSH keypair from
    /// `<dir>/id_ed25519[.pub]`. Matches the public key seeded into the guest
    /// by cloud-init, so SSH connections authenticate out of the box.
    pub async fn ssh_keypair(&self) -> Result<SshKeypair, VmError> {
        SshKeypair::load_or_create(&self.dir)
            .await
            .map_err(VmError::LoadSshKeypair)
    }
}

/// A host→guest TCP forward translated into a QEMU `hostfwd` rule. An omitted
/// `host_ip` binds `0.0.0.0`; an omitted `host_port` reuses `vm_port`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VmPort {
    pub host_ip: Option<Ipv4Addr>,
    pub host_port: Option<u16>,
    pub vm_port: u16,
}

impl Display for VmPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut wrote_left = false;
        if let Some(ip) = self.host_ip {
            write!(f, "{}", ip)?;
            wrote_left = true;
        }
        if let Some(port) = self.host_port {
            if wrote_left {
                write!(f, ":")?;
            }
            write!(f, "{}", port)?;
            wrote_left = true;
        }
        if wrote_left {
            write!(f, "->")?;
        }
        write!(f, "{}/tcp", self.vm_port)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Stdio};

    use super::*;

    /// A VM as a setup that ended would describe it, in `dir`.
    fn vm_in(dir: &Path) -> Vm {
        Vm {
            id: "machine".to_owned(),
            dir: dir.to_path_buf(),
            arch: Arch::X86_64,
            linux: Linux::Debian { version: 13 },
            user: "debian".to_owned(),
            ssh_port: 2222,
            memory_size: None,
            cpu_count: None,
            disk_size: None,
            ports: Vec::new(),
            graphics: None,
            kvm: None,
            ready_check: None,
        }
    }

    /// What a setup leaves when it is cut after the overlay and before the
    /// state is saved.
    #[tokio::test]
    async fn an_instance_directory_whose_setup_did_not_end_is_not_loaded_as_a_vm() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let dir = scratch.path().join("machine");
        std::fs::create_dir(&dir).expect("the instance directory");
        std::fs::write(VmPaths::new(&dir).overlay_image_path(), b"half an overlay")
            .expect("a part-written overlay");

        let loaded = Vm::load_or_clear(&dir).await.expect("read the directory");

        assert!(loaded.is_none(), "a half-made instance was loaded as a VM");
        assert!(
            !dir.exists(),
            "what the cut setup left is still there for the next setup to trip on"
        );
    }

    #[tokio::test]
    async fn an_instance_directory_that_is_not_there_holds_no_vm() {
        let scratch = tempfile::tempdir().expect("a scratch directory");

        let loaded = Vm::load_or_clear(&scratch.path().join("machine"))
            .await
            .expect("read the directory");

        assert!(loaded.is_none());
    }

    #[tokio::test]
    async fn an_instance_whose_state_was_saved_is_loaded_with_its_files_left() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let dir = scratch.path().join("machine");
        std::fs::create_dir(&dir).expect("the instance directory");
        let overlay = VmPaths::new(&dir).overlay_image_path();
        std::fs::write(&overlay, b"an overlay").expect("the overlay");
        vm_in(&dir).save().await.expect("save the state");

        let loaded = Vm::load_or_clear(&dir)
            .await
            .expect("read the directory")
            .expect("a VM whose setup ended is loaded");

        assert_eq!(loaded.ssh_port, 2222);
        assert!(overlay.exists(), "a made VM lost its overlay");
    }

    /// A machine that went down with its VM up leaves both the pid file and
    /// the socket's file. The pid here is of a process that ended and was
    /// waited for.
    #[tokio::test]
    async fn a_pid_file_whose_process_is_gone_does_not_count_as_a_running_vm() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let vm = vm_in(scratch.path());
        let mut gone = Command::new("true").spawn().expect("start a process");
        let pid = gone.id();
        gone.wait().expect("the process ended");
        std::fs::write(vm.paths().qemu_pid_path(), pid.to_string()).expect("the pid file");
        drop(UnixListener::bind(vm.paths().qemu_qmp_socket_path()).expect("the socket"));
        assert!(
            vm.paths().qemu_qmp_socket_path().exists(),
            "the socket's file outlives its listener, as it does a QEMU that was killed"
        );

        assert!(!vm.is_qemu_running().await.expect("ask whether QEMU runs"));
    }

    /// The pid of a live process that is not this VM's QEMU, as a pid file
    /// holds once its number is given out again. `stop` must leave that
    /// process be.
    #[tokio::test]
    async fn a_pid_file_that_names_another_live_process_does_not_count_as_a_running_vm() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let vm = vm_in(scratch.path());
        // Ends when its stdin does, which is when this test lets go of it.
        let mut other = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("start a process");
        std::fs::write(vm.paths().qemu_pid_path(), other.id().to_string()).expect("the pid file");

        let running = vm.is_qemu_running().await.expect("ask whether QEMU runs");
        let stopped = vm.stop().await;
        let still_there = other.try_wait().expect("ask after the process").is_none();
        other.kill().expect("end the process");
        other.wait().expect("the process ended");

        assert!(!running, "another process's pid counted as this VM's QEMU");
        stopped.expect("stopping a VM that does not run");
        assert!(
            still_there,
            "`stop` killed the process a stale pid file names"
        );
    }

    /// A process stands in for QEMU, with a listener on the QMP socket and
    /// its pid in the file as QEMU writes it, a newline after the number.
    #[tokio::test]
    async fn stop_kills_the_running_qemu_its_pid_file_names() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let vm = vm_in(scratch.path());
        let _socket = UnixListener::bind(vm.paths().qemu_qmp_socket_path()).expect("the socket");
        // Ends when its stdin does, should `stop` leave it.
        let mut qemu = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("start a process");
        std::fs::write(vm.paths().qemu_pid_path(), format!("{}\n", qemu.id()))
            .expect("the pid file");

        let stopped = vm.stop().await;
        drop(qemu.stdin.take());
        let status = qemu.wait().expect("the process ended");

        stopped.expect("stop the VM");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(Signal::SIGKILL as i32),
            "the process ended, and not by `stop`"
        );
    }

    /// A listener on the QMP socket stands in for QEMU.
    #[tokio::test]
    async fn a_vm_whose_qmp_socket_answers_counts_as_running() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let vm = vm_in(scratch.path());
        let _qemu = UnixListener::bind(vm.paths().qemu_qmp_socket_path()).expect("the socket");

        assert!(vm.is_qemu_running().await.expect("ask whether QEMU runs"));
    }
}
