# lusid-vm

Local QEMU VMs for developing lusid plans before deploying to real hardware.

[`Vm::run`] takes a [`Machine`] spec + instance id and returns a running VM
reachable over SSH at `127.0.0.1:<ssh_port>`. Behind that single call:

1. **Image** ([`image/`](src/image)) - look the machine's `(arch, os)` up in
   the compiled-in [`images.toml`](images.toml); download + SHA-validate the
   qcow2 and sums file into `cache_dir/vm/images/`, fetch a cached file
   again where the check fails, and sync the cache.
2. **Setup** ([`instance/setup/`](src/instance/setup)) - create `overlay.qcow2`
   backed by the cached image, copy OVMF UEFI vars into a per-VM qcow2,
   mint an ed25519 SSH keypair, and produce a cloud-init seed ISO that
   injects the hostname, the public key, and `openssh` at first boot, and
   the login where the caller gives one ("The login").
3. **Save** - sync what the setup wrote to the disk, then serialize [`Vm`]
   to `<instance_dir>/state.json` so future calls with the same `instance_id`
   skip setup. It is written last, synced, and whole or not at all, and it
   alone says the setup ended.
4. **Start** ([`instance/start.rs`](src/instance/start.rs)) - assemble and
   daemonize `qemu-system-<arch>` via [`qemu/mod.rs`](src/qemu/mod.rs):
   UEFI pflash, overlay + cloud-init virtio drives, QMP socket, KVM +
   `-cpu host`, user-mode NIC with hostfwd for `ssh_port → 22` plus any
   caller-supplied [`VmPort`]s. OVMF boots the overlay's ESP via the UEFI
   removable-media fallback (`\EFI\BOOT\BOOTX64.EFI`), so the guest's own
   bootloader picks up its kernel and initramfs - in-guest kernel upgrades
   "just work" on the next boot. The start waits for QEMU to detach. A QEMU
   that ends first, as one with `graphics` on that finds no display, ends
   the start with an error that holds what it wrote to its stderr, as
   `gtk initialization failed`. So does one that cannot use `/dev/kvm`,
   KVM being on, with `failed to initialize kvm`.
5. **Wait** - poll `127.0.0.1:<ssh_port>` until SSH accepts TCP, for as long
   as QEMU answers on its QMP socket. A QEMU that ends once it has detached
   ends the wait with an error, with none of its words: a QEMU that has
   detached writes its stderr to `/dev/null`.

[`Vm::stop`] kills qemu via `SIGKILL` on the pid in `qemu.pid`, and does
nothing where no QEMU of the instance runs; [`Vm::remove`] deletes the whole
instance directory.

## The login

A VM's login is the user a session is opened as. The caller picks it with `VmOptions::login`.

- **`None` is the image's own login**, the `user` of the image's row in [`images.toml`](images.toml). The seed says nothing of a user, and cloud-init makes the image's default one and gives it the key.
- **A login the caller gives** is a name, a home and a primary group. The seed names it under cloud-init's `user` key, with a `sudo` rule that asks nothing where the entry gives the login no password, and lists the group under `groups`. `user` overrides the image's default user key by key, so the login keeps the shell, the other groups and, with no password given, the locked password the image gives its own, and the image's own login is not made. The key at the top level goes to the default user, so to this one. `user_data` in [`instance/setup/cloud_init.rs`](src/instance/setup/cloud_init.rs) is the seed's text, a pure function.
- **The login is fixed when the VM is made**: the seed is read at the first boot. `state.json` keeps the name, and the home and the group of a login the caller gave. A VM kept with a name alone was made with an image's own login, and is read as `<name>`, `/home/<name>` and the group `<name>`.
- **[`Vm::run`] refuses a VM kept with another login** than the one it is handed, by the name, the home or the primary group, before it starts or reaches the VM (`OtherLogin`). The refusal names the VM, both logins, the `kill` that ends its QEMU where it runs, and the directory to remove. It never remakes a VM unasked, since the disk goes with it.
- **A login is given a password by the entry**, as `login_password` of the machine's `vm`, which the setup reads itself. The seed's `user` then holds the password as `plain_text_passwd`, `lock_passwd: false` and the `sudo` rule `ALL=(ALL) ALL`, which asks for it, in the place of the rule that asks nothing. For the image's own login the `user` holds those three keys and no name, so the image's default user is made with them. The password is no secret: it is in the project's `lusid.toml`, and here in the seed and in `state.json`. The seed says nothing of SSH passwords, so whether the VM's SSH server takes one stays as the image has it, and `lusid` logs in by the VM's own key alone. The keys are cloud-init's, from its module reference, "Users and Groups", and were run on cloud-init 25.1.4 in Debian 13's image and on 26.2 in Arch's: `sudo -n true` exits 1 with `sudo: a password is required`, and `sudo -S true` with the password exits 0. The image's own login with a password was run on Debian alone.
- **[`Vm::run`] refuses a VM kept with another password** than its entry gives now, or with one where the entry gives none, or with none where it gives one (`OtherLoginPassword`), as it refuses another login, and with the same way out. The refusal holds no password. A `state.json` with no password is a VM whose login has none.
- **The caller refuses a password where its worker would be root.** This crate gives any login the password its entry holds. `lusid` refuses such an entry as it loads `lusid.toml`.
- **A home that is in the image already is left whose it was.** `useradd` makes a home that is not there, with its parents, and does not take over one that is.

## Another user of the machine

An instance's directory is under the data directory, which may be one another user of the machine can enter: lusid sets no mode on it or on a directory above it. This section holds for a user who can enter the directory and cannot write in it, as under a umask that leaves a new directory to its owner to write. Two things are kept from that user, and the last line says what is not.

- **The private key.** Its file is its owner's alone from its first byte (`SshKeypair::save` in `lusid-ssh`).
- **The VM's SSH port.** A session into a VM is held to no host key, so whoever listens on `127.0.0.1:<ssh_port>` is taken for the VM, and is handed what a run stages. QEMU listens there from before it detaches until it ends, and nobody else can listen there meanwhile. Where another process holds the port first, QEMU ends before it detaches, with `Could not set up host forwarding rule`, and the start fails with those words before anything connects. Seen with Debian's `qemu-system-x86` 1:10.0.13+ds-0+deb13u1 on Linux 6.12, for a holder on `127.0.0.1` and on every address.
- **What is not held.** A QEMU that ends by itself between its start and the connect leaves the port to whoever takes it next. Another user cannot signal it; a machine that runs out of memory may end it.

## What a start reads of an instance

- **A VM exists** where its `state.json` does and holds bytes. A directory
  without one is what a setup that was cut left, a part-written overlay among
  it. The next [`Vm::run`] removes it and makes the VM again.
- **This holds across a machine that goes down**, as across a process that is
  cut. The save syncs every file of the instance (`sync_dir_all` in
  `lusid-fs`), then writes the state under another name, syncs it, gives it
  its name and syncs the directory (`write_file_durable`). So the name
  `state.json` reaches the disk after the bytes of every file beside it: a
  machine that goes down in a setup, or just after one, comes back with no
  `state.json`, or with a whole one beside an overlay, a seed and a key that
  are whole, or without the instance's directory, which is no VM. The
  overlay's backing image sits in the cache, which is synced before the
  overlay is made, as below. A setup waits on the disk
  for these, once for each VM made, and a start of a VM that is there waits
  for none. No test takes a machine down: this rests on what `fsync`
  promises, and on a disk that keeps what it said it wrote.
- **An empty `state.json` is read as none**, and the VM made again. The save
  cannot leave one. A save that syncs nothing can, where the machine goes
  down just after it, and so can a disk that did not keep what it was told
  to. The files beside it are no more known to be whole. A state that holds bytes and does not parse is
  refused, and nothing is removed: it may be a newer lusid's, with a VM's
  disk beside it.
- **A cached image that fails its check is fetched again**, in the same
  setup. A machine that goes down in an image's download can leave the
  image's name, or the sums file's, with part of its bytes. Every setup
  checks the image against the sums file, and where the check fails it
  removes and fetches what it did not itself fetch: the sums file alone
  where that holds no sum for the image, and otherwise whichever of the two
  was cached. A file the setup fetched is upstream's as it stands, so a
  setup downloads each file once at most, and one that still fails is
  refused by the check's name. While upstream's own image and sums file
  disagree, every setup downloads the image once and is refused: nothing
  bounds that across setups but that each is someone's start of a dev VM.
  Upstream's URLs are its latest build, so the image fetched may be a newer
  one, and a VM made over the image that was removed then has an overlay
  over another image. That takes a cached image or sums file that went bad
  after the VM was made: by a hand, by a disk, by a machine that went down
  on a VM made by a lusid that did not sync the sums file, or by a second
  setup running at once, since nothing locks the cache.
- **The cache of a VM that is made is held.** Once the check passes, the
  fetch syncs the image, the sums file, `images/` and each directory above
  it up to the one that holds `<cache_dir>`'s name, before the overlay is
  made. A directory above that which the same setup made is not synced.
- **What a guest wrote is the guest's.** A VM that was up when its machine
  went down has an overlay as its guest left it, for the guest to mend.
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

External binaries looked up on `PATH` at context init, before a setup. A
missing one is refused by its name (see [`ExecutablePaths`](src/paths.rs)):

- `qemu-system-<arch>` for the VM's arch alone: `qemu-system-x86_64` for an
  x86-64 VM, `qemu-system-aarch64` for an aarch64 one. A kept VM is
  started with the QEMU of the arch it was made with.
- `qemu-img` (qemu)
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
