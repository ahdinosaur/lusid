//! QEMU-based VM provisioning for local development of lusid plans.
//!
//! Given a [`Machine`](lusid_machine::Machine) spec (OS, arch, hostname) and an
//! instance id, [`Vm::run`] boots a UEFI Linux guest under QEMU and returns a
//! [`Vm`] whose `ssh_port` is reachable on `127.0.0.1`. From there the caller
//! drives it via [`lusid_ssh`].
//!
//! ## Lifecycle
//!
//! 1. **Setup** (first run only) - download + hash-validate the guest image
//!    ([`image`]), build a qcow2 overlay on top of it, convert OVMF UEFI vars to
//!    qcow2, mint an ed25519 SSH keypair, and produce a cloud-init ISO seeding
//!    hostname + authorized key + `openssh` package, and the login where the
//!    caller gives one in the place of the image's own.
//! 2. **Save** - serialize [`Vm`] to `<instance_dir>/state.json`, written
//!    last, and whole or not at all where the process is cut. That file
//!    alone says the setup ended.
//! 3. **Start** - spawn `qemu-system-*` daemonized, with the overlay and
//!    cloud-init ISO as virtio drives, UEFI pflash, a QMP socket, and a
//!    user-mode NIC forwarding the guest's port 22 to a freshly-picked host
//!    port (plus any caller-supplied [`VmPort`]s). OVMF boots the overlay's
//!    ESP via the UEFI removable-media fallback path, so the guest's own
//!    bootloader (GRUB, systemd-boot, ...) handles kernel + initramfs.
//! 4. **Wait** - poll `127.0.0.1:<ssh_port>` until SSH answers.
//! 5. **Stop** - `SIGKILL` the qemu pid stored in `<instance_dir>/qemu.pid`,
//!    and nothing where no QEMU of the instance runs.
//!
//! Subsequent runs with the same `instance_id` skip setup and only re-`start`
//! if qemu isn't already running. A VM that was made with another login than
//! the caller asks for now is refused ([`OtherLogin`]): the login is fixed
//! when the VM is made.
//!
//! ## What a start reads of an instance
//!
//! - **A VM exists** where its `state.json` does. A directory without one is
//!   what a setup that was cut left: the next run removes it and makes the VM
//!   again. This holds for a process that is cut. A machine that goes down
//!   during a setup, or just after one, is not held: nothing syncs the
//!   instance's files.
//! - **A VM is running** where something answers on its QMP socket,
//!   `<instance_dir>/qmp.sock`, which QEMU listens on for as long as it runs.
//!   `qemu.pid` does not say so: it outlives its process, and its number may
//!   by then be another's.
//! - **One start at a time.** A run holds a lock on `<data_dir>/vm/locks/<id>`
//!   from before it looks to after the VM answers. A second run of the same
//!   instance, from any process, waits for it and then finds the VM the first
//!   one made. The lock goes with the process that holds it.
//!
//! ## Dependencies (must be on `PATH`)
//!
//! `qemu-system-x86_64`, `qemu-system-aarch64`, `qemu-img`, `mkisofs`
//! (genisoimage). See the crate README for install instructions.

mod context;
mod image;
mod instance;
mod paths;
mod qemu;
mod utils;

pub use instance::{OtherLogin, Vm, VmError, VmOptions};
