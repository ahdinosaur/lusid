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
   cloud-init reads at first boot: the hostname, the public key, and the
   login where the caller gives one ("The login"). It asks for no package:
   each image ships its SSH server, and a name one system lacks ends
   cloud-init in error.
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

A VM with a share ("The share") has its `virtiofsd` started before step 4,
and the share mounted in the guest after step 5, at every run.

[`Vm::stop`] kills qemu via `SIGKILL` on the pid in `qemu.pid`, and does
nothing where no QEMU of the instance runs; [`Vm::remove`] deletes the whole
instance directory. Each ends the daemon of the VM's share where one runs.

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

## The share

A VM's share is one directory of this machine that the guest mounts at the path it has here, read-only. The caller picks it with `VmOptions::share`, an absolute path, and `None` is a VM that mounts nothing. [`share.rs`](src/share.rs) has the daemon and the mount.

- **The mechanism is virtiofs.** One `virtiofsd` serves the directory over a socket in the instance's directory, and QEMU is given that socket and a `vhost-user-fs-pci` device with the tag `share`. The guest's memory is shared with the daemon, which every VM's is (`Qemu::memory`).
- **The daemon is started before QEMU**, at each start of the VM, as the user who starts it. A start waits until the daemon listens, and a daemon that ends first fails the start with what it wrote. It leads a process group of its own and outlives `lusid`, as QEMU does.
- **Its command line** is `daemon_args`, a pure function: `--shared-dir`, `--socket-path`, `--readonly`, `--cache never`, `--translate-uid map:1000:<uid>:1` and `--translate-gid map:1000:<gid>:1`, the uid and gid being those of the user who starts the VM.
  - `--readonly` refuses every write on this machine's side, so a root in the guest that mounts the share again as writable writes nothing.
  - The translation shows this user's files as those of the guest's uid and gid 1000. In Debian 13's image and in Arch's the image's own login is 1000 and 1000, and so is a login the seed names with a primary group the image lacks. A login whose primary group the image holds already, as `users`, has the uid 1000 and that group's gid: it owns the files and reads their group as the number 1000. A file of another group of this machine is the guest's gid 65534's, which Debian names `nogroup` and Arch `nobody`.
  - Under the default `--cache auto` the guest read a file that was renamed over, which is how an editor saves, as it was before, for up to two seconds, and a file written in place at once. Under `never` it reads both at once. `virtiofsd --help` says a shared file is mapped under `never` only with `--allow-mmap`, which is not given: what a program in the guest that maps a file of the share meets was not seen.
- **The daemon ends with its QEMU.** It serves one connection and ends when that closes: a QEMU that is killed, as by the `kill` a refusal names, and a guest that powers off, take it along. [`Vm::stop`] and [`Vm::remove`] end one that is still there, each process of its group.
- **Whether it runs** is read from the process `share/fs.pid` names: it is the daemon where its command line, in `/proc`, holds the instance's socket. A start of a VM ends a daemon that is still there, removes what it left and starts one anew.
- **A VM that runs with its daemon gone is refused** (`VmError::ShareDaemonGone`) before a session is opened: a read of the share in such a guest never returns. The refusal names the VM and the `kill` that stops it. The next run starts the VM again, with a daemon of its own and its disk as it was.
- **The guest mounts the share at every run**, where it is not mounted: `mount -t virtiofs -o ro share <path>`, over a session of the VM's login. `mount_line` is the shell line, a pure function. A guest that was started again inside a running QEMU has lost the mount until the next run.
  - A login whose uid is not 1000 is refused there, since it would not own the files.
  - Where the path lies under the login's home, the login makes the directories above the mount, so they are its own. Elsewhere root makes them.
  - A path that holds files in the guest already is not mounted over: the login's home, `/`, a system directory. The run fails with the path's name.
  - Root's part runs under `sudo -n`, or under `sudo -S` with the login's password on its stdin where the login has one.
  - A guest that does not mount the share fails the run (`ShareError::NotMounted`), with what the mount wrote.
- **The share is fixed when the VM is started**, and kept in `state.json`. QEMU is given it at each start and the guest mounts it at each run, so nothing of it is on the VM's disk.
  - **A VM that is stopped is started with the share [`Vm::run`] is handed**, whatever it was kept with: one where it had none, as a VM an earlier lusid made, none where it had one, or another directory's. Its state is written first, and its disk is left as it is. A VM that is handed no share is started with no daemon and no device, so it mounts nothing.
  - **A VM that runs with another share is refused** (`OtherShare`), with none where one is asked and with one where none is too, before a session is opened. The refusal names the VM, both directories and the `kill` that stops it. The next run starts it with the share asked, and it keeps its disk.
  - A share can be added to a VM as it runs, and taken from it: on QEMU 10.0.13 the QMP commands `chardev-add` and `device_add` of a `vhost-user-fs-pci` gave a Debian 13 guest that was started with none a share it mounted, and `device_del` and `chardev-remove` took it away once the guest had unmounted it, the daemon ending by itself. That is not built: a VM meets another share only when its entry gains or loses a `remote`, or once after an earlier lusid, and a person's one `kill` is less to keep than a QMP client.
  - **A VM boots with a share and without, whichever it was made with.** OVMF keeps its boot entries by PCI path in the VM's NVRAM, and a device QEMU is given moves the ones after it. A Debian 13 VM that was first booted with no share and then started with the share's device ahead of its disks ended in the UEFI shell, with no disk booted. So QEMU is given both disks as devices of their own before the share's device, which keeps their slots, and the overlay with `bootindex=0`, which boots it wherever its slot was at the boot before (`Qemu::virtio_drive`). Both were booted on QEMU 10.0.13 with Debian's OVMF: a Debian 13 VM made with no share and started with one, and a VM an earlier lusid made with one, whose disks moved from slots 6 and 7 to 5 and 6, for a Debian 13 guest and for an Arch one.
  - A `state.json` with no share is a VM that mounts nothing.
- **A guest of each image mounts it**, Debian's and Arch's: each was booted with a share, and its kernel has virtiofs built in, so the guest loads no module. An image added to `images.toml` is booted with a share first, for its login's uid and its kernel.
- **No `virtiofsd` is refused by name**, before a setup, with the package and each place that was looked in ("Dependencies"). Only a VM with a share looks for it.
- **The guest reads the whole directory**, as the user who started the VM reads it. What must not enter a guest must not lie in the share: the caller sees to that.

Seen with Debian's `virtiofsd` 1.13.2-1+deb13u1 and `qemu-system-x86` 1:10.0.13+ds-0+deb13u1 on Linux 6.12, a Debian 13 guest on Linux 6.12, and an Arch guest on its `linux` 7.3.6.arch1-2 with cloud-init 26.2.

## Another user of the machine

An instance's directory is under the data directory, which may be one another user of the machine can enter: lusid sets no mode on it or on a directory above it. This section holds for a user who can enter the directory and cannot write in it, as under a umask that leaves a new directory to its owner to write. Three things are kept from that user, and the last line says what is not.

- **The private key.** Its file is its owner's alone from its first byte (`SshKeypair::save` in `lusid-ssh`).
- **The VM's SSH port.** A session into a VM is held to no host key, so whoever listens on `127.0.0.1:<ssh_port>` is taken for the VM, and is handed what a run stages. QEMU listens there from before it detaches until it ends, and nobody else can listen there meanwhile. Where another process holds the port first, QEMU ends before it detaches, with `Could not set up host forwarding rule`, and the start fails with those words before anything connects. Seen with Debian's `qemu-system-x86` 1:10.0.13+ds-0+deb13u1 on Linux 6.12, for a holder on `127.0.0.1` and on every address.
- **The share.** Whoever connects to the daemon's socket first reads the share. The socket, the daemon's pid file and its log lie in `<instance_dir>/share/`, which lusid makes its owner's alone, mode `0700`, before the daemon is started.
- **What is not held.** A QEMU that ends by itself between its start and the connect leaves the port to whoever takes it next. Another user cannot signal it; a machine that runs out of memory may end it. The window is open to every session into the VM, the one that mounts the share among them (`mount` in [`share.rs`](src/share.rs)): it is held to no host key either, and writes the login's password to the server where the VM's login has one.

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

## A VM kept under a former id

A caller that changes how it names its VMs says so with `VmOptions::formerly`: the id of before, and the directory a VM kept there mounts where it is the one asked for (`FormerId`). `lusid` named a dev VM by its machine's id alone, and now names it by its project too, so two projects with one machine id each have a VM.

- **A VM kept under the former id is found**: [`Vm::run`] moves it to the id it is asked for, where no VM is there yet, by one rename of its directory, and writes its state after. Every file of it goes along, its disk and its key among them. Both ids' locks are held, so a lusid that still names the VM by the former id waits.
- **Whose it is.** A VM kept there that mounts the directory the caller names is the caller's, and so is one that mounts nothing: nothing says who made that one, and the first project that asks for the id takes it, as every project found it before. One that mounts another directory is another project's, and is left for that project's run.
- **One that runs is refused** (`RunsUnderFormerId`), before anything is started or made: its QEMU and its daemon were started with the directory's name. The refusal names the VM, the id it is asked for by, the `kill` that stops it and the directory it is moved to. The next run moves it, and it keeps its disk.
- **A VM is read where it lies.** Its directory is the one its `state.json` is read in, and its id that directory's name, whatever the state holds of either. So a move that was cut between the rename and the state's write leaves a VM that reads whole.
- **What is asked now does not say whose it is.** A VM kept under the former id that mounts the caller's directory is moved where the caller now asks for no share too, as for an entry that has gained a `remote` since, and is then started with none.

## File layout

- Cached, shared across instances: `<cache_dir>/vm/images/{arch}_{os}.{qcow2,shaNsums}`
- Per-instance, disposable: `<data_dir>/vm/instances/<id>/` - see
  [`instance/paths.rs`](src/instance/paths.rs) for the full list.
- Per-instance, kept: `<data_dir>/vm/locks/<id>`, the empty file a start locks.

## Dependencies

External binaries looked up at context init, before a setup. A missing one
is refused by its name (see [`ExecutablePaths`](src/paths.rs)). On the
`PATH`:

- `qemu-system-<arch>` for the VM's arch alone: `qemu-system-x86_64` for an
  x86-64 VM, `qemu-system-aarch64` for an aarch64 one. A kept VM is
  started with the QEMU of the arch it was made with.
- `qemu-img` (qemu)
- `mkisofs` (genisoimage)

For a VM with a share alone:

- `virtiofsd`, on the `PATH`, then at `/usr/libexec/virtiofsd`, where
  Debian's package puts it, on no `PATH`, then at `/usr/lib/virtiofsd`,
  where Arch's does (`Places::of_this_machine`). The refusal names each
  place.

OVMF firmware is read from `/usr/share/OVMF/OVMF_{CODE,VARS}_4M.fd`.

### Debian

```shell
sudo apt install qemu-system ovmf genisoimage virtiofsd
sudo usermod -aG kvm $USER
```

## References

- [`cubic-vm/cubic`](https://github.com/cubic-vm/cubic), MIT / Apache-2.0, Copyright (c) 2025 Roger Knecht
- [`archlinux/vmexec`](https://gitlab.archlinux.org/archlinux/vmexec), MIT, Copyright (c) 2025 Sven-Hendrik Haase - source of the OVMF-vars-to-qcow2 recipe (cited inline in the setup module).
