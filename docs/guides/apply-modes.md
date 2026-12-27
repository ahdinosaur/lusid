# Apply modes

lusid has four ways to apply a plan: on this machine, in a machine's dev VM, over SSH, and into a root that no machine is booted from. The command is `lusid apply <machine>` for each, where `<machine>` is its id in `lusid.toml`. Its entry says whether it is this machine or one reached over SSH, `--dev` takes its dev VM instead, and `--root <dir>` takes [a root](#into-a-root). `lusid preview <machine>` reaches the machine the same way, shows what the plan would change there, and changes nothing a plan manages: see [Preview first](#preview-first).

## Local

Apply to the host you're sitting at: an entry with no `remote`.

```sh
lusid --config ./lusid.toml apply my-laptop
```

You name the machine by its id. An entry with no `remote` is the machine lusid runs on, so its `hostname` must be this machine's, as `hostname` prints it. Where it is not, lusid refuses the entry and reaches nothing. `lusid ssh` opens no shell on this machine, so it refuses such an entry too, unless `--dev` is given.

Use this for the machine in front of you - laptop dotfiles, dev workstation, the box you're SSH'd into for a one-off change.

An apply here keeps the machine's managed set as root, so it takes `sudo` whatever the plan holds. With no admin rights on the machine, or to keep only your own home, give the entry [`side = "user"`](../reference/lusid-toml.md#side): its runs start no `sudo`, keep a set of your own under your state directory, and apply only what needs no root.

### A machine with two accounts

A machine with an administrator and a user who has no admin rights is applied twice from one description. Write two entries that differ in their id and their `side`:

```toml
# lusid.toml
[machines.desk-machine]
hostname = "desk"
arch = "aarch64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./desk.lusid"
set = "desk"
side = "machine"

[machines.desk]
hostname = "desk"
arch = "aarch64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./desk.lusid"
set = "desk"
side = "user"
```

```sh
lusid --config ./lusid.toml apply desk-machine   # as the administrator
lusid --config ./lusid.toml apply desk           # as the user
```

- The administrator's run applies the machine's side: each item that needs root, such as a package, a system unit or a file with `sudo: true`. It leaves the rest.
- The user's run applies the user's side: everything else. It starts no `sudo` and leaves what needs root.
- Each run says what it leaves before it probes anything, as `[side] the machine's side: 3 atom(s) left to the user's side, of the plan's 7`, and the terminal UI marks each such atom `left to the user's side`.
- Apply the machine's side first where the user's items rest on it, as dotfiles for a program a package installs. A run does not wait on the other side.
- Each keeps a set of its own, so each removes only what it made. A second apply of either side changes nothing.

On a machine of your own, where you have `sudo`, write one entry with no `side`: one run applies both sides. [The reference](../reference/lusid-toml.md#side) has the rest.

A Windows machine is applied twice too, and one entry with no `side` serves both runs: lusid applies the machine's side where it is started as an administrator, and the user's side where it is started as a standard user. It starts no `sudo` there and asks for no password.

Once a run here has started it goes to its end, whatever becomes of lusid: a terminal that closes leaves it running, and so does `q` in the TUI. lusid says which run it left, and [the reference](../reference/cli.md#a-run-goes-on-without-lusid) says how to come back to it or stop it. Ctrl-C stops the run: the step in flight ends, nothing more is started, and lusid stays to the run's end and exits `130` for a run stopped so. A second Ctrl-C leaves it.

## Dev VM

With `--dev`, boot a local QEMU VM matching the machine spec, and apply there over SSH. This works for an entry of either kind, and the machine itself is not reached. An apply by a worker that is not root keeps the machine's managed set as root, under `sudo`: see [`set`](../reference/lusid-toml.md#set). In a dev VM that is an entry with no `remote`, unless it declares the user root, and the VM's login has a `sudo` that asks nothing unless the entry gives it a password. Where it does, every apply there asks for that password, which the TUI takes in a box and nothing else of `lusid` gives. An apply nobody can type into, as one under `--no-tui`, `--json` or the MCP tool `plan_rehearse`, waits ten minutes for a person to attach with `lusid runs <machine> --dev <run>` on a terminal, and then ends as one that needs approval, with nothing changed. So an agent rehearses alone in a VM whose login has no password: see [A step that needs root](../reference/cli.md#a-step-that-needs-root).

```sh
lusid --config ./lusid.toml apply my-server --dev
```

The first run downloads a cloud image for the machine's `arch` + `os` combination (around 400 MB for Debian, 700 MB for Arch); subsequent runs reuse it. The VM persists between runs - re-applying to the same machine reuses the same VM. A VM is one project's: two projects that each name a machine `my-server` each have a VM, and so do two checkouts of one project. See [`--dev`](../reference/cli.md#--dev) for how a VM is kept.

Open an interactive shell on the VM:

```sh
lusid --config ./lusid.toml ssh my-server --dev
```

This is the iteration loop: change your plan, `lusid apply my-server --dev`, see what happens, repeat - without touching real hardware.

The VM's login has a `sudo` that asks nothing, so a run there asks nobody. To rehearse a machine whose `sudo` asks for a password, give the VM's login one with [`vm = { login_password = "..." }`](../reference/lusid-toml.md#login_password) in the machine's entry: a made-up password for this VM alone, which is no secret. A run there asks for it as it starts, where it has a step that needs root: see [A step that needs root](../reference/cli.md#a-step-that-needs-root).

An agent runs the same loop through [`lusid mcp`](../reference/cli.md#mcp). Its tool `plan_rehearse` applies the plan in the machine's dev VM with nobody asked, and runs it nowhere else. Where the VM is not up, the server boots it, and the tool says that it is booting until it is ready: see [the reference](../reference/cli.md#plan_rehearse).

What a run in the VM reads of the project goes by the machine's entry, so that the rehearsal reads what the machine's own run would:

- **An entry with no `remote`** is a machine lusid runs on, where a plan reads the project where it stands. Its dev VM mounts the project's directory at the path it has on this machine, and a run reads it there. Nothing of the project is copied.
  - A `linked` file or directory points into the mount. It holds once the run has ended, as on the machine itself, and a second run finds nothing to change.
  - An edit you make here shows through the link at once, with no run between. An edit made while a run goes on is read by that run.
  - The mount is read-only: a rehearsal never writes the project it rehearses. So a program in the VM that writes through a link fails there with `Read-only file system`, where on the machine itself it writes. An editor that saves a lock file into a linked directory is one.
  - The mount holds the project and nothing else of this machine. A plan file or a source that a symlink of the project leads to outside the project is not there in the VM, so lusid refuses the run by name before it boots the VM. Keep the file in the project.
- **An entry with a `remote`** is reached over SSH, so a run in its dev VM is staged a copy of the project, as the server is, and removes that copy at its end. A link into that copy would lead to nothing once the run has ended, so a run there refuses a `linked` file or directory by name, as a run on the server does: use `sourced` in such a plan.

[The reference](../reference/cli.md#--dev) says what the guest reads of the mount and what is refused. A run in the VM goes to its end whatever becomes of lusid, as a run on this machine does. What lusid stages for it, the secrets sealed for the VM and an approved change set among it, the run removes at its end.

### Resources / prerequisites

You need QEMU and mkisofs installed locally, and `virtiofsd` for an entry with no `remote` - see [installation](../installation.md#for-dev-vms-local-qemu).

## Remote

Apply over SSH to a real machine: an entry with a `remote`.

```toml
# lusid.toml
[machines.my-server]
hostname = "my-server"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./server.lusid"
set = "my-project"
remote = { host = "my-server.example.com" }
```

```sh
lusid --config ./lusid.toml apply my-server
lusid --config ./lusid.toml ssh my-server     # interactive shell
```

An entry with a `remote` is reached over SSH from every machine, the one it declares included: its `hostname` is not held against any machine's. A plan still reads it, as `system.hostname`.

Once a run over SSH has started it goes to its end when the SSH session closes, as when lusid is killed. A connection that is cut with no word, as when a laptop sleeps, closes the session only once the server gives the connection up, and a run that has much to write waits until then. lusid says which run it left where it can, and [the reference](../reference/cli.md#a-run-goes-on-without-lusid) says how to come back to it or stop it. What lusid stages for the run on the machine, its secrets among it, the run removes itself at its end.

`remote` accepts:

- `host` (required) - the SSH target.
- `port` (default `22`).
- `user` (default `"root"`).
- `ssh_key` - path to the operator's SSH private key. Defaults to `~/.ssh/id_ed25519` if unset.

When `user` is not `root`, lusid wraps the remote `lusid-apply` invocation in `sudo -n`. The SSH user must have passwordless sudo configured - otherwise the apply blocks on a prompt and fails.

### Host-key verification

Trust-on-first-use against `~/.ssh/known_hosts`. The first connection pins whatever key the server presents (matching OpenSSH's `StrictHostKeyChecking=accept-new`). Subsequent connections refuse mismatches.

> **The first apply assumes the network path between you and the target is clean.** If there's any doubt - applying across the public internet, on captive Wi-Fi, to a fresh cloud VM - verify the target's `/etc/ssh/ssh_host_ed25519_key.pub` out-of-band and seed `~/.ssh/known_hosts` yourself before the first run.

## Preview first

`lusid preview` takes what `lusid apply` takes, except the three flags that say how one is approved, `--yes`, `--change-set` and `--step`:

```sh
lusid --config ./lusid.toml preview my-laptop         # this machine
lusid --config ./lusid.toml preview my-server --dev   # its dev VM
lusid --config ./lusid.toml preview my-server         # over SSH
```

A preview probes everything the plan manages and shows a digest that names the set of changes an apply would make, then each of those changes. It asks nothing and runs no operation.

- On a terminal it draws the terminal UI, which opens on the whole preview: every atom of the plan with what would become of it, the handlers that would fire, the counts and the digest. `n` steps to the next change, and `q` leaves, as Ctrl-C does once the preview has ended.
- With no terminal, or under `--no-tui`, it prints the same as a plain log on stderr.

- It reaches the machine as the apply does, so a preview under `--dev` boots the VM, and a preview over SSH connects and stages lusid's own files on the target.
- A probe reads the machine, with one exception: the probe of a `@resource/command` item runs the command its plan gives as `is_installed`. Write one that only reads.
- One probe fetches. A [`@resource/pacman-upgrade`](../reference/resources.md#what-a-preview-fetches) item's brings pacman's databases into a directory of lusid's own, under `sudo`, and removes it. The machine's own databases stay as they were.
- A change marked `follows a change` is a prediction. The thing was probed before an earlier change of the same plan was made, and an apply probes it again after that change.
- Add `--json` for a program: the change set is then an event of the stream on stdout.

The [CLI reference](../reference/cli.md#preview) has the output, the JSON and the exit codes.

### Apply what was previewed

On a terminal, `lusid apply` does both:

```sh
lusid --config ./lusid.toml apply my-server
```

It previews the plan, shows the whole preview in the terminal UI and asks once. Enter or `y` applies exactly the change set the screen showed, and the terminal UI then shows that run. Esc applies nothing, and exits `130`. A preview that finds nothing to change asks nothing. A handler [an earlier run left owed](../reference/cli.md#canceling-a-run) is something to change, so a preview that finds one asks, and a yes fires it.

Where the apply finds an epoch that is not as the preview found it, it stops before that epoch. The terminal UI then says how the epoch differs, and its footer asks `Preview again?`. A yes previews again and shows what differs from the change set you approved, with the whole preview one key away, on `d`. A yes there applies the new change set. So each round after the first costs a look at what changed, and no second read of the whole plan.

With no terminal, as in a script, keep the stream a preview writes under `--json`, and hand it to the apply of the same machine:

```sh
lusid --config ./lusid.toml preview my-server --json > preview.jsonl
lusid --config ./lusid.toml apply my-server --change-set preview.jsonl
```

The change set in that file is the approval, so this apply needs neither a terminal nor `--yes`. It applies exactly what the preview found, and nothing else.

- The apply probes each epoch again, and applies it only where it is as the change set holds it.
- Where it is not, the run stops before that epoch's first operation, says how the epoch differs from what was approved, and exits `3`. Earlier epochs stay applied. Preview again, and apply that change set.
- A change marked `follows a change` was a prediction, and a prediction that missed stops the run the same way. So a plan whose later epochs rest on earlier ones may take more than one round of preview and apply. A predicted change that turns out not to be needed is no miss: as a new file whose write already gives it the `mode` the plan wants, it is as approved, and the run goes on. Nor is a predicted write of a file that leaves the file as approved and replaces other bytes than the preview read, as where a package of an earlier epoch ships the config file the plan then writes. That is so only after something of the run that can write a file. Where all the run did first was to remove files and empty directories, a file edited since the preview stops the run.
- An atom the preview lists as `[unknown]` could not be probed until an earlier item is applied. Where the apply finds that it would change, nothing approved it. In the terminal UI the apply asks about it, in its footer. With no terminal UI, as in a pipe or under `--no-tui` or `--json`, nobody can answer, so the run ends before that epoch as one that needs approval, and exits `4`: preview again, and apply that change set. A build [inside a root](../reference/cli.md#--root-dir) asks nobody: it applies the change, and says that no approval covered it.
- `--yes` beside `--change-set` is refused: it would approve what the change set does not hold.

An apply is approved in one of four ways, and the [CLI reference](../reference/cli.md#approving-an-apply) says what each approves:

- **One answer to the preview**, on a terminal: a yes approves the whole change set the screen showed, and nothing else.
- **`--yes`**: every epoch is approved unseen, whatever it turns out to hold, and so is each handler [the apply before left owed](../reference/cli.md#canceling-a-run).
- **`--change-set <file>`**: the whole change set a preview gave is approved, and nothing else.
- **`--step`**, on a terminal: no preview, and a prompt before each epoch. A yes approves the changes that prompt showed, and a handler it showed as left owed.

## Into a root

With `--root <dir>`, run the plan inside a root file system that no machine is booted from. This is how an image is built from the plan that changes the live machine: mount the image's root, apply into it, and close the image.

```sh
sudo lusid --config ./lusid.toml preview my-server --root /mnt/image
sudo lusid --config ./lusid.toml apply my-server --root /mnt/image --yes
```

lusid is handed the directory. Mounting the image there and unmounting it are yours. The entry's `remote` and `hostname` are not read, so the same command builds any machine's entry, and the plan reads the hostname and the user the entry declares.

- It needs root's privileges, and lusid raises none: run it under `sudo`. Without them it refuses before it writes anything.
- Nothing is started in a root. A unit is enabled and not started, a package cannot start its service, and a plan that holds a secret, a container or a flatpak is refused by name: leave those to the live machine, with `--select` for the rest.
- A root is no sandbox: the plan's operations run as root there. Enter a root you trust.
- A build ends with lusid: Ctrl-C ends it where it stands, and so does `q` in the TUI. No `lusid runs` follows it.
- After a build the root holds what the plan made and, after an apply, the entry's managed set, which stays in the image, and nothing else of lusid's. [Building an image](./building-an-image.md) says what you seal before you close the image, and where the build's record is kept.

## Which one when

| Use case | Command |
| --- | --- |
| Editing your own laptop's config | `apply <machine>`, an entry with no `remote` |
| Iterating on a plan before deploying it | `apply <machine> --dev` |
| Seeing what an apply would change, before it | `preview <machine>`, with `--dev` for the dev VM |
| Building a machine's image from its plan | `apply <machine> --root <dir>`, as root |
| Configuring a real server (cloud, homelab, SBC) | `apply <machine>`, an entry with a `remote` |
| Seeing what an earlier run did, and how it ended | `runs <machine>`, then `runs <machine> <run>`, with `--dev` for the dev VM |
| Coming back to a run that is still going | `runs <machine> <run>`, which follows it to its end and exits as it ended |
| Quick shell on the target | `ssh <machine>`, with `--dev` for the dev VM |
| One-off CI run that applies to a fresh ephemeral box | `apply <machine>`, an entry with a `remote` |
| Applying exactly what was reviewed, with no terminal | `preview --json`, then `apply --change-set` |
