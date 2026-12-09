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
};

#[derive(Error, Debug)]
pub enum VmStartError {
    #[error(transparent)]
    Qemu(#[from] QemuError),
}

pub(super) async fn instance_start(
    executables: &ExecutablePaths,
    instance: &Vm,
    graphics: Option<bool>,
) -> Result<(), VmStartError> {
    let Vm {
        id: _instance_id,
        dir: _instance_dir,
        arch,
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

    // Note(cc): the overlay must come before the cloud-init ISO. OVMF picks
    // a boot device by scanning attached drives in PCI bus order; we want it
    // to find the overlay's ESP first. cloud-init.iso has no EFI bootloader
    // (it's a plain Rock Ridge / Joliet ISO from `mkisofs -RJ`), so OVMF
    // would skip it regardless - but the order is still load-bearing if the
    // ISO ever grows an El-Torito EFI entry.
    qemu.virtio_drive("overlay-disk", "qcow2", &paths.overlay_image_path())
        .virtio_drive("cloud-init", "raw", &paths.cloud_init_image_path());

    tracing::debug!(cmd = ?qemu, "spawning QEMU");

    qemu.start().await?;

    tracing::info!(
        arch=?arch,
        memory_gb=memory_size_in_gb,
        cpus=%cpu_count,
        ssh_port=%ssh_port,
        graphics=graphics,
        kvm=kvm,
        "VM process started"
    );

    Ok(())
}
