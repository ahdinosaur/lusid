use std::fmt::{Debug, Write};
use std::process::{ExitStatus, Stdio};
use std::{ffi::OsStr, net::Ipv4Addr, path::Path};

use thiserror::Error;
use tokio::process::Command;

use crate::instance::VmPort;

#[derive(Error, Debug)]
pub enum QemuError {
    /// QEMU could not be started, or what it wrote could not be read.
    #[error("failed to start QEMU or read what it wrote: {0}")]
    Io(#[from] std::io::Error),

    /// QEMU ended before it detached, so the VM never came up: as where
    /// it opens a display and finds none, which an entry mends with
    /// `vm = { graphics = false }`. What it wrote says why.
    #[error("QEMU ended before the VM came up, {status}, and wrote to its stderr: {}", said(.stderr))]
    Ended { status: ExitStatus, stderr: String },
}

fn said(stderr: &str) -> &str {
    if stderr.is_empty() { "nothing" } else { stderr }
}

pub struct Qemu {
    command: Command,
}

impl Debug for Qemu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.command.fmt(f)
    }
}

impl Qemu {
    /// Create a new emulator for a specific QEMU binary path.
    pub fn new<S: AsRef<OsStr>>(qemu_binary: S) -> Qemu {
        let command = Command::new(qemu_binary);
        Qemu { command }
    }

    pub fn easy(&mut self) -> &mut Self {
        // Disable HPET to decrease idle CPU usage: -machine hpet=off
        self.command.args(["-machine", "hpet=off"]);

        // Enable virtio balloon with free-page-reporting.
        self.command
            .args(["-device", "virtio-balloon,free-page-reporting=on"]);

        self
    }

    // Enable KVM accelerator.
    pub fn kvm(&mut self, enabled: bool) -> &mut Self {
        if enabled {
            self.command.args(["-accel", "kvm"]).args(["-cpu", "host"]);
        }
        self
    }

    /// Set env var for QEMU process.
    #[allow(dead_code)]
    pub fn env(&mut self, k: &str, v: &str) -> &mut Self {
        self.command.env(k, v);
        self
    }

    /// Set CPU count: -smp <n>
    pub fn cpu_count(&mut self, cpus: impl ToString) -> &mut Self {
        self.command.args(["-smp", &cpus.to_string()]);
        self
    }

    /// Configure memory: -m <GB> and memfd NUMA backend for that size.
    pub fn memory(&mut self, memory_in_gb: u64) -> &mut Self {
        self.command
            .args(["-m", &format!("{memory_in_gb}G")])
            .args([
                "-object",
                &format!("memory-backend-memfd,id=mem0,merge=on,share=on,size={memory_in_gb}G"),
            ])
            .args(["-numa", "node,memdev=mem0"]);

        self
    }

    /// Add a virtio drive with explicit node name, format and file path,
    /// as a drive and the device that holds it. A drive with a `bootindex`
    /// is one the firmware is told to boot, the lowest index first.
    ///
    /// The device is named here, and not left to `if=virtio`, for two
    /// things `-drive` alone cannot say:
    ///
    /// - **Its place.** QEMU gives a device named with `-device` its PCI
    ///   slot in the order of the command line, and one `if=virtio` makes
    ///   only after all of those. So a disk added here before the share's
    ///   device ([`share`](Self::share)) has one slot with a share and
    ///   without.
    /// - **`bootindex`.** OVMF keeps its boot entries by PCI path in the
    ///   VM's NVRAM. A disk whose slot moved is in none of them, and with
    ///   no `bootindex` such a VM ended in the UEFI shell, with no disk
    ///   booted. With it the VM boots wherever the disk's slot was before.
    ///
    /// Seen with Debian's QEMU 1:10.0.13+ds-0+deb13u1 and its OVMF, over a
    /// Debian 13 guest: a VM first booted with its disks in slots 5 and 6
    /// and then started with them in 6 and 7, and the other way about.
    pub fn virtio_drive(
        &mut self,
        node_name: &str,
        format: &str,
        file: &Path,
        bootindex: Option<u8>,
    ) -> &mut Self {
        let file = file.display();
        let bootindex = bootindex
            .map(|index| format!(",bootindex={index}"))
            .unwrap_or_default();
        self.command
            .args([
                "-drive",
                &format!(
                    "if=none,id={node_name}-drive,node-name={node_name},format={format},file={file}"
                ),
            ])
            .args([
                "-device",
                &format!("virtio-blk-pci,drive={node_name}-drive{bootindex}"),
            ]);

        self
    }

    /// Add UEFI pflash code and vars drives.
    pub fn plash_drives(&mut self, code_path: &Path, vars_path: &Path) -> &mut Self {
        let code_path = code_path.display();
        let vars_path = vars_path.display();
        self.command
            .args([
                "-drive",
                &format!("if=pflash,format=raw,unit=0,file={code_path},readonly=on",),
            ])
            .args([
                "-drive",
                &format!("if=pflash,format=qcow2,unit=1,file={vars_path}"),
            ]);

        self
    }

    /// QMP over UNIX socket.
    pub fn qmp_socket(&mut self, qmp_socket_path: &Path) -> &mut Self {
        let qmp_socket_path = qmp_socket_path.display();
        self.command
            .args(["-qmp", &format!("unix:{qmp_socket_path},server,wait=off")]);
        self
    }

    /// Add user-mode NIC with model 'virtio' and hostfwd rules based on VmPort.
    pub fn ports(&mut self, ports: &[VmPort]) -> &mut Self {
        let hostfwd: String = ports.iter().fold(String::new(), |mut s, p| {
            let _ = write!(
                s,
                ",hostfwd=:{}:{}-:{}",
                p.host_ip.unwrap_or(Ipv4Addr::UNSPECIFIED),
                p.host_port.unwrap_or(p.vm_port),
                p.vm_port
            );
            s
        });
        self.command
            .args(["-nic", &format!("user,model=virtio{hostfwd}")]);

        self
    }

    /// Give the guest the directory the daemon behind `socket` serves, as
    /// a virtiofs device the guest mounts by `tag`. The daemon listens on
    /// the socket before QEMU is started, and the guest's memory is shared
    /// with it, which [`memory`](Self::memory) sets up.
    pub fn share(&mut self, socket: &Path, tag: &str) -> &mut Self {
        let socket = socket.display();
        self.command
            .args(["-chardev", &format!("socket,id=share0,path={socket}")])
            .args([
                "-device",
                &format!("vhost-user-fs-pci,chardev=share0,tag={tag}"),
            ]);
        self
    }

    /// The arguments QEMU is started with, but the `-daemonize` that
    /// [`start`](Self::start) adds.
    #[cfg(test)]
    pub fn args(&self) -> Vec<String> {
        self.command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    pub fn pid_file<P: AsRef<Path>>(&mut self, path: P) -> &mut Self {
        self.command.arg("-pidfile").arg(path.as_ref());
        self
    }

    pub fn graphics(&mut self, enabled: bool) -> &mut Self {
        if !enabled {
            // `-display none` instead of `-nographic`: the latter redirects serial
            // to stdio and conflicts with `-daemonize`.
            self.command.args(["-display", "none"]);
        }
        self
    }

    /// Start QEMU, and return once it has detached. Under `-daemonize`
    /// the process started here ends once the VM is set up, with success,
    /// or ends with failure where QEMU could not set it up, as where it
    /// opens a display and finds none. Its stdout is discarded: ours may be
    /// a stream a program reads (`lusid --json`), where a line of QEMU's
    /// would be read as an event. Its stderr is read here whole: a QEMU
    /// that ended gives it as [`QemuError::Ended`], and one that detached
    /// has it logged as a warning. A QEMU that detached has pointed its
    /// own stderr at `/dev/null`, so the read ends with the process
    /// started here.
    ///
    /// Note(cc): that rests on what Debian's `qemu-system-x86`
    /// 1:10.0.13+ds-0+deb13u1 was seen to do, its daemon's fds 0 to 2 being
    /// `/dev/null` once it detached, and not on its source, which is GPL.
    /// A QEMU that kept the pipe open would hold the start here. Trigger:
    /// a start that does not return once `qemu.pid` names a live QEMU.
    pub async fn start(self) -> Result<(), QemuError> {
        let mut command = self.command;

        command.arg("-daemonize");
        command.stdout(Stdio::null());
        command.stderr(Stdio::piped());

        let output = command.spawn()?.wait_with_output().await?;
        let stderr = String::from_utf8_lossy(&output.stderr)
            .trim_end()
            .to_owned();

        if !output.status.success() {
            return Err(QemuError::Ended {
                status: output.status,
                stderr,
            });
        }
        if !stderr.is_empty() {
            tracing::warn!(stderr = %stderr, "QEMU wrote to its stderr as it started the VM");
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;

    /// The test's budget for a start, so that a start that hangs fails as
    /// a hang. The start itself waits on no clock.
    const BUDGET: Duration = Duration::from_secs(300);

    /// QEMU is started before the worker, by a `lusid` whose stdout may be
    /// a stream a program reads (`lusid apply <machine> --dev --json`). So
    /// nothing QEMU prints may land there.
    // Rests on `/proc`, which Linux alone has.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn spawned_qemu_is_not_given_our_stdout() {
        // A shell stands in for QEMU, and exits 0 only when its stdout is
        // `/dev/null`. `-daemonize`, which `start` adds, is its `$1`, and
        // it does not read it.
        let mut qemu = Qemu::new("sh");
        qemu.command.args([
            "-c",
            r#"[ "$(readlink /proc/$$/fd/1)" = /dev/null ]"#,
            "qemu",
        ]);

        timeout(BUDGET, qemu.start())
            .await
            .expect("the start returned")
            .expect("the stand-in's stdout is /dev/null");
    }

    /// A QEMU with a display to open and none to find ends at once, with
    /// `gtk initialization failed`. The start ends with it, and with what
    /// it wrote.
    #[tokio::test]
    async fn the_start_of_a_vm_ends_once_its_qemu_has_ended_before_it_detached_with_what_qemu_wrote_to_its_stderr()
     {
        let mut qemu = Qemu::new("sh");
        qemu.command.args([
            "-c",
            "echo 'qemu-system-x86_64: some warning' >&2; echo 'gtk initialization failed' >&2; exit 1",
            "qemu",
        ]);

        let error = timeout(BUDGET, qemu.start())
            .await
            .expect("the start returned")
            .expect_err("the stand-in ended");

        let QemuError::Ended { status, stderr } = &error else {
            panic!("not an end of QEMU: {error:?}");
        };
        assert_eq!(status.code(), Some(1));
        assert_eq!(
            stderr,
            "qemu-system-x86_64: some warning\ngtk initialization failed"
        );
        assert!(
            error.to_string().ends_with("gtk initialization failed"),
            "the error ends with QEMU's last words: {error}"
        );
    }
}
