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
//!    caller gives one in the place of the image's own. A share the caller
//!    gives is kept in the state.
//! 2. **Save** - sync what the setup wrote to the disk, then serialize
//!    [`Vm`] to `<instance_dir>/state.json`, written last, synced, and whole
//!    or not at all. That file alone says the setup ended.
//! 3. **Start** - for a VM with a share, start the `virtiofsd` that serves
//!    it first, and wait until it listens. Then spawn `qemu-system-<arch>`
//!    daemonized, with the overlay and
//!    cloud-init ISO as virtio drives, the overlay as the one the firmware
//!    boots, UEFI pflash, a QMP socket, and a
//!    user-mode NIC forwarding the guest's port 22 to a freshly-picked host
//!    port (plus any caller-supplied [`VmPort`]s). OVMF boots the overlay's
//!    ESP via the UEFI removable-media fallback path, so the guest's own
//!    bootloader (GRUB, systemd-boot, ...) handles kernel + initramfs. The
//!    start returns once QEMU has detached. A QEMU that ends first, as one
//!    that opens a display and finds none, is an error that holds what it
//!    wrote to its stderr.
//! 4. **Wait** - poll `127.0.0.1:<ssh_port>` until SSH answers, for as long
//!    as QEMU answers on its QMP socket. A QEMU that ends once it has
//!    detached is an error with none of its words, which it wrote to
//!    `/dev/null`.
//! 5. **Mount** - for a VM with a share, at each run: over SSH as the VM's
//!    login, mount the share in the guest where it is not mounted, at the
//!    path it has on this machine, read-only. A guest that does not mount
//!    it is an error.
//! 6. **Stop** - `SIGKILL` the qemu pid stored in `<instance_dir>/qemu.pid`,
//!    and nothing where no QEMU of the instance runs. The share's daemon is
//!    ended where one runs.
//!
//! Subsequent runs with the same `instance_id` skip setup and only re-`start`
//! if qemu isn't already running. A VM that was made with another login than
//! the caller asks for now is refused ([`OtherLogin`]): the login is fixed
//! when the VM is made. So is its password, the entry's `vm.login_password`
//! ([`OtherLoginPassword`]). Its share is fixed when the VM is started: a VM
//! that is stopped is started with the share asked for now, and one that
//! runs with another is refused ([`OtherShare`]). The crate README, "The
//! share", has what a share is and what is refused.
//!
//! ## What a start reads of an instance
//!
//! - **A VM exists** where its `state.json` does and holds bytes. A directory
//!   without one is what a setup that was cut left: the next run removes it
//!   and makes the VM again.
//! - **This holds across a machine that goes down**, as across a process
//!   that is cut. The save syncs every file of the instance, then the state
//!   under another name, and gives the state its name last. So a machine
//!   that goes down in a setup, or just after one, comes back with no
//!   `state.json`, or with a whole one beside an overlay, a seed and a key
//!   that are whole. The overlay's backing image, in the cache, is synced
//!   before the overlay is made. No test takes a machine down: this rests on
//!   what `fsync` promises.
//! - **An empty `state.json` is read as none**, and the VM made again. The
//!   save cannot leave one. A save that syncs nothing can, where the machine
//!   goes down just after it, and so can a disk that did not keep what it
//!   was told to. A state that holds
//!   bytes and does not parse is refused and nothing is removed: it may be
//!   a newer lusid's, with a VM's disk beside it.
//! - **The VM's directory and id are where it is read**, whatever its state
//!   holds of either. A VM kept under the id its caller named it by before
//!   ([`FormerId`]) is moved to the id asked for now, by one rename of its
//!   directory under the locks of both ids, and its state written after.
//!   One that runs is refused ([`RunsUnderFormerId`]), and one that mounts
//!   another directory than the caller says is another's, and left.
//! - **A cached image that fails its check is fetched again**, in the same
//!   setup: a machine that goes down in an image's download can leave the
//!   image's name, or the sums file's, with part of its bytes. The setup
//!   removes and fetches what it did not itself fetch: the sums file alone
//!   where that holds no sum for the image, and otherwise whichever of the
//!   two was cached. So a setup downloads each file once at most, and one
//!   that still fails is refused. While upstream's own image and sums file
//!   disagree, every setup downloads the image once and is refused. The
//!   image fetched may be a newer build, and a VM made over the one removed
//!   then has an overlay over another image. That takes a cache that went
//!   bad after the VM was made, a VM of a lusid that did not sync the sums
//!   file, or two setups at once: nothing locks the cache. The crate's
//!   README has the whole of it.
//! - **The cache of a VM that is made is held.** Once the check passes, the
//!   image, the sums file, `images/` and each directory above it up to the
//!   one that holds the cache directory's name are synced, before the
//!   overlay is made. A directory above that which the same setup made is
//!   not.
//! - **What a guest wrote is the guest's.** A VM that was up when its machine
//!   went down has an overlay as its guest left it, for the guest to mend.
//! - **A VM is running** where something answers on its QMP socket,
//!   `<instance_dir>/qmp.sock`, which QEMU listens on for as long as it runs.
//!   `qemu.pid` does not say so: it outlives its process, and its number may
//!   by then be another's.
//! - **The daemon of a VM's share runs** where the process
//!   `<instance_dir>/share/fs.pid` names holds the instance's socket in its
//!   command line. A start of a VM begins a daemon anew, and ends one that
//!   is still there. A VM that runs with no daemon is refused
//!   ([`VmError::ShareDaemonGone`]): a read of the share there never
//!   returns.
//! - **One start at a time.** A run holds a lock on `<data_dir>/vm/locks/<id>`
//!   from before it looks to after the VM answers. A second run of the same
//!   instance, from any process, waits for it and then finds the VM the first
//!   one made. The lock goes with the process that holds it.
//!
//! ## Dependencies
//!
//! The QEMU of the VM's arch (`qemu-system-x86_64` or `qemu-system-aarch64`,
//! and not the other), `qemu-img` and `mkisofs` (genisoimage), each on the
//! `PATH`, looked for before a setup. A VM with a share needs `virtiofsd`
//! too, looked for on the `PATH` and then where a distribution's package
//! puts it. A missing one is refused by its name. See the crate README for
//! install instructions.

mod context;
mod image;
mod instance;
mod paths;
mod qemu;
mod share;
mod utils;

pub use instance::{
    FormerId, OtherLogin, OtherLoginPassword, OtherShare, PasswordDiffers, RunsUnderFormerId, Vm,
    VmError, VmOptions,
};
pub use share::ShareError;
