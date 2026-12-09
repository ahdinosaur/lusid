//! Spawn qemu for a prepared [`Vm`]. Assembles the argv via [`Qemu`] and
//! launches it daemonized, and returns once it has detached; the pid ends
//! up in `<instance_dir>/qemu.pid` where [`Vm::stop`](super::Vm::stop) can
//! find it later. A QEMU that ends before it detaches is an error, with
//! what it wrote to its stderr.
//!
//! OVMF firmware boots the overlay's ESP via the UEFI removable-media fallback
//! path (`\EFI\BOOT\BOOTX64.EFI`), so the guest's own bootloader picks up the
//! kernel and initramfs from its `/boot`. This survives in-guest kernel
//! upgrades, which is the whole point of doing it this way.
//!
//! Defaults when the [`Vm`]'s optional fields are `None`: 8 GiB memory, 2
//! CPUs, KVM on. `graphics` is the entry's, read at each start, and on where
//! the entry says nothing. The SSH forward is always prepended to the
//! caller-supplied `ports` so it survives any reordering.

use lusid_system::{CpuCount, MemorySize};
use std::net::Ipv4Addr;
use thiserror::Error;

use crate::{
    instance::{Vm, VmPort},
    paths::ExecutablePaths,
    qemu::{Qemu, QemuError},
    share,
};

#[derive(Error, Debug)]
pub enum VmStartError {
    #[error(transparent)]
    Qemu(#[from] QemuError),
}

/// What ran of a start: a VM's settings, for the log.
struct Started {
    memory_in_gb: u64,
    cpus: CpuCount,
    graphics: bool,
    kvm: bool,
}

/// The QEMU of `instance` as it is started, but for `-daemonize`. A VM
/// with a share is given the socket its daemon listens on, and a device
/// the guest mounts by the daemon's tag. A VM with none is given neither.
fn qemu_of(
    executables: &ExecutablePaths,
    instance: &Vm,
    graphics: Option<bool>,
) -> (Qemu, Started) {
    let Vm {
        id: _instance_id,
        dir: _instance_dir,
        arch: _,
        linux: _,
        user: _,
        home: _,
        primary_group: _,
        login_password: _,
        ssh_port,
        memory_size,
        cpu_count,
        disk_size: _,
        ports,
        kvm,
        ready_check: _,
        share,
    } = instance;
    let paths = instance.paths();

    let other_ports = ports.clone();
    let mut ports = vec![VmPort {
        host_ip: Some(Ipv4Addr::LOCALHOST),
        host_port: Some(*ssh_port),
        vm_port: 22,
    }];
    ports.extend(other_ports);

    let memory_size = memory_size.unwrap_or_else(|| MemorySize::new(8 * 1024 * 1024 * 1024));
    let memory_size_in_gb: u64 = u64::from(memory_size) / 1024 / 1024 / 1024;
    let cpu_count = cpu_count.unwrap_or_else(|| CpuCount::new(2));
    let graphics = graphics.unwrap_or(true);
    let kvm = kvm.unwrap_or(true);

    let mut qemu = Qemu::new(executables.qemu());

    qemu.easy()
        .cpu_count(cpu_count.to_string())
        .memory(memory_size_in_gb)
        .plash_drives(paths.ovmf_code_system_path(), &paths.ovmf_vars_path());

    qemu.qmp_socket(&paths.qemu_qmp_socket_path())
        .kvm(kvm)
        .pid_file(paths.qemu_pid_path())
        .graphics(graphics)
        .ports(&ports);

    // The overlay is the disk the firmware boots, by its `bootindex`, and
    // both disks come before the share's device, so that each has one PCI
    // slot whether or not the VM has a share: `Qemu::virtio_drive` says
    // what a disk whose slot moved did to a boot. A VM is started with the
    // share asked for now, which may not be the one it was made with.
    qemu.virtio_drive(
        "overlay-disk",
        "qcow2",
        &paths.overlay_image_path(),
        Some(0),
    )
    .virtio_drive("cloud-init", "raw", &paths.cloud_init_image_path(), None);

    if share.is_some() {
        qemu.share(&paths.share_socket_path(), share::TAG);
    }

    let started = Started {
        memory_in_gb: memory_size_in_gb,
        cpus: cpu_count,
        graphics,
        kvm,
    };
    (qemu, started)
}

pub(super) async fn instance_start(
    executables: &ExecutablePaths,
    instance: &Vm,
    graphics: Option<bool>,
) -> Result<(), VmStartError> {
    let (qemu, started) = qemu_of(executables, instance, graphics);

    tracing::debug!(cmd = ?qemu, "spawning QEMU");

    qemu.start().await?;

    tracing::info!(
        arch=?instance.arch,
        memory_gb=started.memory_in_gb,
        cpus=%started.cpus,
        ssh_port=%instance.ssh_port,
        graphics=started.graphics,
        kvm=started.kvm,
        share=?instance.share,
        "VM process started"
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use lusid_system::Arch;

    use super::*;
    use crate::instance::VmPaths;
    use crate::paths::Places;

    /// The programs of a VM, each a path that no test here runs.
    fn executables() -> ExecutablePaths {
        let dir = tempfile::tempdir().expect("a scratch directory");
        for program in ["qemu-system-x86_64", "qemu-img", "mkisofs"] {
            let file = dir.path().join(program);
            std::fs::write(&file, "").expect("a stand-in");
            std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .expect("make the stand-in executable");
        }
        let places = Places {
            path: Some(dir.path().as_os_str().to_owned()),
            virtiofsd: Vec::new(),
        };
        ExecutablePaths::on(Arch::X86_64, &places, false).expect("each program is there")
    }

    fn args_of(share: Option<&str>) -> Vec<String> {
        let mut vm = crate::instance::tests::vm_in(Path::new("/data/vm/instances/desk"));
        vm.share = share.map(PathBuf::from);
        qemu_of(&executables(), &vm, Some(false)).0.args()
    }

    /// The device's tag is the one the guest's mount names, and the socket
    /// the one the daemon is told to listen on.
    #[test]
    fn the_qemu_of_a_vm_with_a_share_has_the_daemon_s_socket_and_a_virtiofs_device_with_the_daemon_s_tag()
     {
        let args = args_of(Some("/home/mikey/repos/desk"));

        let socket = VmPaths::new(Path::new("/data/vm/instances/desk")).share_socket_path();
        assert_eq!(socket, Path::new("/data/vm/instances/desk/share/fs.sock"));
        let given = |flag: &str, value: &str| {
            args.windows(2)
                .any(|pair| pair[0] == flag && pair[1] == value)
        };
        assert!(
            given(
                "-chardev",
                "socket,id=share0,path=/data/vm/instances/desk/share/fs.sock"
            ),
            "{args:?}"
        );
        assert!(
            given("-device", "vhost-user-fs-pci,chardev=share0,tag=share"),
            "{args:?}"
        );
        assert_eq!(share::TAG, "share");
        // The device reads the guest's memory, which is shared.
        assert!(
            args.iter()
                .any(|arg| arg.contains("memory-backend-memfd") && arg.contains("share=on")),
            "{args:?}"
        );
    }

    /// A VM is started with the share asked for now, so one made with
    /// none may gain the device, and one made with one may lose it. Its
    /// disks keep their place on the command line before the device, which
    /// is their PCI slot, and the firmware is told which one to boot.
    #[test]
    fn the_disks_of_a_vm_are_given_before_the_share_s_device_and_alike_with_no_share_and_the_overlay_is_the_one_the_firmware_boots()
     {
        let disks = |args: &[String]| -> Vec<String> {
            args.iter()
                .filter(|arg| arg.starts_with("if=none,") || arg.starts_with("virtio-blk-pci,"))
                .cloned()
                .collect()
        };
        let with = args_of(Some("/home/mikey/repos/desk"));
        let without = args_of(None);

        assert_eq!(
            disks(&with),
            [
                "if=none,id=overlay-disk-drive,node-name=overlay-disk,format=qcow2,\
                 file=/data/vm/instances/desk/overlay.qcow2",
                "virtio-blk-pci,drive=overlay-disk-drive,bootindex=0",
                "if=none,id=cloud-init-drive,node-name=cloud-init,format=raw,\
                 file=/data/vm/instances/desk/cloud-init.iso",
                "virtio-blk-pci,drive=cloud-init-drive",
            ]
        );
        assert_eq!(disks(&with), disks(&without));
        let place = |start: &str| {
            with.iter()
                .rposition(|arg| arg.starts_with(start))
                .expect("the argument is there")
        };
        assert!(
            place("virtio-blk-pci,") < place("vhost-user-fs-pci,"),
            "{with:?}"
        );
        assert!(
            !with.iter().any(|arg| arg.contains("if=virtio")),
            "a disk whose device QEMU places itself: {with:?}"
        );
    }

    #[test]
    fn the_qemu_of_a_vm_with_no_share_has_neither_a_socket_nor_a_virtiofs_device() {
        let args = args_of(None);

        assert!(
            !args
                .iter()
                .any(|arg| arg == "-chardev" || arg.contains("vhost-user-fs")),
            "{args:?}"
        );
    }
}
