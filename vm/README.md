# lusid-vm

Local QEMU VMs for developing lusid plans before deploying to real hardware.

[`Vm::run`] takes a [`Machine`] spec + instance id and returns a running VM
reachable over SSH at `127.0.0.1:<ssh_port>`. Behind that single call:

1. **Image** ([`image/`](src/image)) - look the machine's `(arch, os)` up in
   the compiled-in [`images.toml`](images.toml); download + SHA-validate the
   qcow2 and sums file into `cache_dir/vm/images/`.
2. **Setup** ([`instance/setup/`](src/instance/setup)) - create `overlay.qcow2`
   backed by the cached image, copy OVMF UEFI vars into a per-VM qcow2,
   mint an ed25519 SSH keypair, and produce a cloud-init seed ISO that
   injects the hostname, the public key, and `openssh` at first boot, and
   the login where the caller gives one ("The login").
3. **Save** - serialize [`Vm`] to `<instance_dir>/state.json` so future calls
   with the same `instance_id` skip setup. It is written last, and whole or
   not at all where the process is cut, and it alone says the setup ended.
4. **Start** ([`instance/start.rs`](src/instance/start.rs)) - assemble and
   daemonize `qemu-system-<arch>` via [`qemu/mod.rs`](src/qemu/mod.rs):
   UEFI pflash, overlay + cloud-init virtio drives, QMP socket, KVM +
   `-cpu host`, user-mode NIC with hostfwd for `ssh_port → 22` plus any
   caller-supplied [`VmPort`]s. OVMF boots the overlay's ESP via the UEFI
   removable-media fallback (`\EFI\BOOT\BOOTX64.EFI`), so the guest's own
   bootloader picks up its kernel and initramfs - in-guest kernel upgrades
   "just work" on the next boot.
5. **Wait** - poll `127.0.0.1:<ssh_port>` until SSH accepts TCP.

[`Vm::stop`] kills qemu via `SIGKILL` on the pid in `qemu.pid`, and does
nothing where no QEMU of the instance runs; [`Vm::remove`] deletes the whole
instance directory.

## The login

A VM's login is the user a session is opened as. The caller picks it with `VmOptions::login`.

- **`None` is the image's own login**, the `user` of the image's row in [`images.toml`](images.toml). The seed says nothing of a user, and cloud-init makes the image's default one and gives it the key.
- **A login the caller gives** is a name, a home and a primary group. The seed names it under cloud-init's `user` key, with a `sudo` rule that asks nothing, and lists the group under `groups`. `user` overrides the image's default user key by key, so the login keeps the shell, the locked password and the other groups the image gives its own, and the image's own login is not made. The key at the top level goes to the default user, so to this one. `user_data` in [`instance/setup/cloud_init.rs`](src/instance/setup/cloud_init.rs) is the seed's text, a pure function.
- **The login is fixed when the VM is made**: the seed is read at the first boot. `state.json` keeps the name, and the home and the group of a login the caller gave. A VM kept with a name alone was made with an image's own login, and is read as `<name>`, `/home/<name>` and the group `<name>`.
- **[`Vm::run`] refuses a VM kept with another login** than the one it is handed, by the name, the home or the primary group, before it starts or reaches the VM (`OtherLogin`). The refusal names the VM, both logins, the `kill` that ends its QEMU where it runs, and the directory to remove. It never remakes a VM unasked, since the disk goes with it.
- **A home that is in the image already is left whose it was.** `useradd` makes a home that is not there, with its parents, and does not take over one that is.

## What a start reads of an instance

- **A VM exists** where its `state.json` does. A directory without one is what
  a setup that was cut left, a part-written overlay among it. The next
  [`Vm::run`] removes it and makes the VM again. This holds for a process
  that is cut. A machine that goes down during a setup, or just after one, is
  not held: nothing syncs the instance's files.
- **A VM is running** where something answers on its QMP socket, `qmp.sock`,
  which QEMU listens on for as long as it runs. `qemu.pid` does not say so: a
  QEMU that was killed, or a machine that went down, leaves the file, and its
  number may by then be another process's. The socket's file is left too, and
  a connect to it is refused.
- **One start at a time.** [`Vm::run`] holds a lock on
  `<data_dir>/vm/locks/<id>` from before it looks to after the VM answers. A
  second start of the same instance, from any process, waits for the first
  and then finds the VM it made. The lock is the kernel's, so it goes with
  the process that holds it, however that ends. The file is never removed.

## File layout

- Cached, shared across instances: `<cache_dir>/vm/images/{arch}_{os}.{qcow2,shaNsums}`
- Per-instance, disposable: `<data_dir>/vm/instances/<id>/` - see
  [`instance/paths.rs`](src/instance/paths.rs) for the full list.
- Per-instance, kept: `<data_dir>/vm/locks/<id>`, the empty file a start locks.

## Dependencies

External binaries looked up on `PATH` at context init (missing any fails
fast with a clear error - see [`ExecutablePaths`](src/paths.rs)):

- `qemu-system-x86_64`, `qemu-system-aarch64`, `qemu-img` (qemu)
- `mkisofs` (genisoimage)

OVMF firmware is read from `/usr/share/OVMF/OVMF_{CODE,VARS}_4M.fd`.

### Debian

```shell
sudo apt install qemu-system ovmf genisoimage
sudo usermod -aG kvm $USER
```

## References

- [`cubic-vm/cubic`](https://github.com/cubic-vm/cubic), MIT / Apache-2.0, Copyright (c) 2025 Roger Knecht
- [`archlinux/vmexec`](https://gitlab.archlinux.org/archlinux/vmexec), MIT, Copyright (c) 2025 Sven-Hendrik Haase - source of the OVMF-vars-to-qcow2 recipe (cited inline in the setup module).
