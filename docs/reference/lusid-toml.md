# `lusid.toml` reference

The project config file. Lists every managed machine, where its plan lives, and any params to forward.

## Minimal example

```toml
[machines.my-laptop]
hostname = "laptop"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./plans/laptop.lusid"
set = "my-project"
```

## Full example

```toml
log = "info"   # default log level; overridden by --log / LUSID_LOG

[machines.web-a]
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./web-server.lusid"
set = "my-project"
params = { greeting = "Hello from web-a!" }
remote = { host = "web-a.example.com", user = "deploy", port = 22 }

[machines.workstation]
hostname = "tower"
arch = "x86-64"
os = { type = "linux", linux = "arch" }
user = { name = "me", home = "/home/me", primary_group = "me" }
plan = "./workstation.lusid"
set = "my-project"
vm = { cpu_count = 4, memory_size = 4294967296, graphics = true }
```

## Top-level keys

| Key | Type | Default | What |
| --- | --- | --- | --- |
| `log` | string | `"error"` | Log level for `lusid` and `lusid-apply`. |
| `[machines.<id>]` | table | required | One entry per managed machine. The `<id>` is the name `lusid check`, `lusid preview`, `lusid apply` and `lusid ssh` take, and names the machine's dev VM. It is one name: not empty, not `.` or `..`, and with no `/`. A file with any other `<id>` does not load, and every command over it is refused, naming the id. |

## `[machines.<id>]` keys

| Key | Type | Required | What |
| --- | --- | --- | --- |
| `hostname` | string | yes | The target's `hostname`, which a plan reads as `system.hostname`. The machine of an entry with no `remote` is reached only where this is the hostname of the machine lusid runs on, letter for letter. On Windows that is the name the machine's own `hostname` prints, and not `%COMPUTERNAME%`, which may hold it in capitals. It never picks the machine: a command names it by its `<id>`. |
| `arch` | string | yes | `"x86-64"` or `"aarch64"`. A plan reads it as `system.arch`. |
| `os` | table | yes | The machine's OS, which a plan reads as `system.os`. A preview or an apply ends before any probe where it is not the OS of the machine its worker runs on. See [`os`](#os) below. |
| `user` | table | optional | The user a plan reads as `system.user`. See [`user`](#user) below. |
| `plan` | string (path) | yes | Path to the `.lusid` plan file, relative to `lusid.toml`. The file lies in the project, the directory that holds `lusid.toml`: see [below](#where-a-plan-file-lies). |
| `set` | string | yes | The name of the managed set the machine's runs keep on it. See [`set`](#set) below. |
| `side` | string | optional | `"machine"` or `"user"`: the entry's runs apply one side of the description and leave the other. See [`side`](#side) below. |
| `lock` | string (path) | optional | Path to the machine's lock file, relative to `lusid.toml`. With one, the machine is locked. See [`lock`](#lock) below. |
| `listed` | bool | optional | `true` says the machine is listed: a run that finds no list on the machine is refused. See [`listed` and `kinds`](#listed-and-kinds) below. |
| `kinds` | array of tables | optional | The kinds of change the entry takes, which narrow the machine's list. See [`listed` and `kinds`](#listed-and-kinds) below. |
| `params` | table | optional | Params forwarded to the plan's `setup` function. Schema validated against the plan's `params:`. |
| `remote` | table | optional | SSH connection details. With one, the machine is reached over SSH: see [How a machine is reached](#how-a-machine-is-reached) and [`remote`](#remote). |
| `vm` | table | optional | QEMU options for the machine's dev VM, which `--dev` uses. See [`vm`](#vm). |

A key that is none of these is refused as `lusid.toml` loads. So a misspelled key stops the load, and a misspelled `listed`, as `lisetd = true`, turns off nothing it guards. The error names the entry and the key, except where the misspelling leaves out `hostname`, `arch`, `os` or `plan`, which every entry holds: `plann` for `plan` is refused as a missing `plan`.

### How a machine is reached

An entry says how `lusid preview <id>`, `lusid apply <id>`, `lusid ssh <id>` and the MCP tools that name a machine, `plan_tree`, `plan_preview`, `runs_list`, `run_events` and `operation_output`, reach its machine. `lusid ssh` opens no shell on an entry with no `remote`, which is this machine:

| The entry | How its machine is reached |
| --- | --- |
| Has a `remote` | Over SSH, to `remote.host`, from any machine. The entry's `hostname` is not held against any machine's, so the machine is reached the same way when the command is run on the machine itself. With [`strict = true`](#remote), by sessions of the box's own worker alone. |
| Has no `remote` | It is the machine lusid runs on, and the worker runs there with no SSH. The entry's `hostname` must be that machine's: an entry of another hostname is refused, and nothing is reached. The refusal offers the roads out, less each one a run of the entry would be refused for the entry's system, for its `side`, for its dev VM's login, for its dev VM's image or in this build of lusid: the [CLI reference](./cli.md#preview-machine-and-apply-machine) lists them, and the two that may still end in a refusal of their own. |

- `--dev` on either command rehearses in the machine's dev VM in place of the machine, for an entry of either kind whose `os` is a Linux. A [macOS or a Windows entry](#os) has the second row's way alone. `vm` shapes that VM. The dev VM of an entry with no `remote` mounts the project: see [`--dev`](./cli.md#--dev).
- A machine that is applied on itself and from another machine is two entries with one `hostname` and one `plan`: one with a `remote`, and one with none. The two run as different users: the worker of the entry with a `remote` as root, and the other as whoever runs lusid. A plan reads the [`system`](./system.md) each entry declares, so two entries that declare the same facts give one tree.
- The [CLI reference](./cli.md#preview-machine-and-apply-machine) has the commands and their refusals.

### Where a plan file lies

A plan file is named by its place in the project: its location relative to the directory that holds `lusid.toml`, as `plans/web.lusid`. That name is what an error and the tree of a run call the file, and it is the same on every machine.

- `plan` is resolved by its text alone: each `.` is dropped, and each `..` is taken out with the part before it. `./plans/../web.lusid` is `web.lusid`.
- A `plan` that leads outside the project is refused, and the error names the machine: `plan = "../shared/web.lusid"` names no plan file. So is one that leaves the project and comes back, as `plan = "../<the project's directory>/web.lusid"`: the project's directory has another name in the next clone. Write it as `plan = "./web.lusid"`.
- A `plan` that names the project's own directory, as `plan = "."`, is refused too: it names no file.
- **A `plan` is relative.** An absolute path is refused too, wherever it leads, a file of the project among them: it names the file in one checkout, and through a symlink to the project it reads by how the project was reached.
- A `..` that follows a symlink is refused, since the text and the disk lead to different files there.
- A plan file may be a symlink, or lie below one, with no `..` after it: it is named by its text, and a run that is staged the project, over SSH or in the dev VM of an entry with a `remote`, is staged the file at that name. The dev VM of an entry with no `remote` mounts the project, and a run there is refused where the symlink leads outside the project.
- A nested plan is held to the same rules: see [module forms](./plan-syntax.md#module-forms).

### `set`

```toml
set = "wormfarm"
```

The name of the managed set a run of the entry keeps on its machine: what lusid manages there. Every entry names one, and a file with an entry that names none does not load, naming the entry. Nothing stands in for the name.

- **Write the project's own name**, as `wormfarm`. Where one project keeps two descriptions on one machine, put a word after it, as `wormfarm-nas`. The entry that updates a machine's packages is such a second description, as `wormfarm-update`: see [How to update a machine](../guides/updating-a-machine.md).
- Entries that write one name are one description, whatever plan file or `params` each gives, and whichever way reaches the machine: an entry with a `remote` and one with none for the same machine, or the entry an image is built from and the entry of a box made from it, share a set by writing one name. Entries that write two names keep two sets.
- **Two sets on one machine may hold one thing**, as where two entries of one machine give two plan files and each declares the same file. A thing one description stops naming while the other set still holds it is dropped from the first set and never removed, and the run [says so](./cli.md#output) with the other set's name. Every run reads all the sets of its machine for this, so a set that does not read refuses each run on that machine, by its file's name, until it is mended or moved out of `/var/lib/lusid/sets`.
- **A name is the machine's to keep unique**, as a package's name is. Two projects that reach one machine write two names. Lusid cannot tell two descriptions that were given one name apart, and refuses neither. The one tell is the plan file's name: a preview or an apply whose plan file is another than the one that last wrote the set [says so](./cli.md#output), with both names, before it probes anything.
- The name is one or more of the letters `a` to `z`, digits and `-`, starting with a letter or a digit, as an item's `id` is. A file with any other name does not load, naming the entry and the name.
- Every way in hands it to the worker, as [`lusid-apply --set`](../../lusid-apply/README.md#cli). An apply keeps the set as a file on the machine, `/var/lib/lusid/sets/<name>.json`, which says the name, the plan file that last wrote it, and each thing an apply has applied, with [what lusid did first](./resources.md#what-lusid-did-first) to it, and for a file that it is a link, that it is a secret's, or the SHA-256 of what lusid last wrote. It is root's, and every user can read it. The SHA-256 of a secret's file is in a file beside it, `<name>.secrets`, which root alone reads. A run [says](./cli.md#output) what the set holds that the description has stopped naming, and an apply forgets what lusid only found or changed, and what another set of the machine still holds. An apply that asks removes a file lusid made that the description stopped naming, where it is still what lusid wrote, behind an ask that shows the removal: see [What the description stopped naming](./cli.md#what-the-description-stopped-naming).
- **On a Mac** the machine's sets lie in `/Library/Application Support/lusid/sets`, and every `/var/lib/lusid/sets` on this page reads so there.
- **On Windows** the machine's sets lie in `lusid\sets` under the directory `%ProgramData%` names, `C:\ProgramData` on most machines. No run there needs `sudo`, and none writes a file of secrets.
  - An administrator's run keeps the machine's set there. Its first apply makes `lusid` and `sets`, and each set's file, as the administrators' own: the system and the administrators write them, and every signed-in user reads them.
  - A standard user's run keeps [the user's own set](#side) and reads the machine's.
  - Every user of a Windows machine can make a directory in `%ProgramData%`. So a `lusid` or a `sets` there that another account owns, or can write, refuses every run on the machine by its name, as a set's file does. An administrator removes it, once it is known to hold nothing of lusid's.
- **An apply as a user who is not root needs `sudo`, unless the entry says its runs are the user's side.** [`side`](#side) says that. An entry with no `remote` is applied by whoever runs lusid, and in its dev VM by the VM's login. Such a worker reads the set itself and keeps it as root, under `sudo`, whatever the plan holds: the run authenticates to `sudo` as it starts, and asks for the password where `sudo` wants one, as [A step that needs root](./cli.md#a-step-that-needs-root) says. On a terminal the TUI asks for it in a box. Outside the TUI `lusid` gives none, so on a machine whose `sudo` asks, such an apply waits there ten minutes for a person to attach on a terminal, and then ends with nothing changed, as one that needs approval. Where `sudo` grants the user nothing, the apply ends before anything is probed, by a message that names `/var/lib/lusid/sets` where the set is all the run wanted root for. A preview needs no `sudo` for the set, and runs. It needs `sudo` for one thing beside it: where the description stopped naming a secret's file lusid made, it reads what lusid wrote of the secret, which is in a file only root reads.

### `side`

```toml
side = "user"
```

The side of the description the entry's runs apply: `"machine"` or `"user"`. An entry that says nothing applies both in one run, as a person with `sudo` on a machine of their own does. Its runs keep the machine's set, which is root's, and take root for what needs it. That is the default: an entry with no `side` needs none. Any other word does not load, naming the entry.

A side is for a machine with two accounts, an administrator and a user with no admin rights. Such a machine is applied twice from one description, by two entries that differ in `side` alone: [A machine with two accounts](../guides/apply-modes.md#a-machine-with-two-accounts) has the example.

- **An item's side is read from the plan.** The machine's side is what needs root: an item with `sudo: true`, a package, a refresh of apt's lists, an upgrade of apt's packages, an apt repository, a user, a group, a system unit, a launchd job of the machine's, a Windows service, a scheduled task that starts as the machine does, and a flatpak or a flatpak remote of the system's. The user's side is the rest. A Homebrew package is among it, since `brew` never runs as root, and so are a winget package with no `sudo: true`, which winget installs for the user, and an upgrade of that user's winget packages. You mark nothing beyond `sudo: true`.
- **A run of one side leaves the other**, with no probe and no operation, and refuses nothing for it. It says what it leaves before its first probe: see [Output](./cli.md#output).
- **A run does not wait on the other side.** Where an item of one side requires one of the other, apply the other side first. A run of one side reads the other's items as they stand on the machine: an item whose requirement is not there yet fails, at its probe or at its change, or is applied without it.
- **`side = "machine"`** applies what needs root and keeps the machine's set, in `/var/lib/lusid/sets`, as an entry with no `side` does. Where `sudo` grants the run nothing, as for a person with no admin rights or a wrong password, an apply ends before anything is probed, and the message names each item of the machine's side. So does a preview that probes under `sudo`, as one of a file with `sudo: true` or of a `pacman-upgrade` item. A preview of any other package and of units probes as the user, and runs.
- **`side = "user"`** applies what needs no root:
  - **It starts no `sudo`**, so nobody is asked for a password, whatever the machine's `sudo` grants.
  - **Its set is the user's own**: `sets/<name>.json` under that user's state directory for lusid, which is `$XDG_STATE_HOME/lusid`, or `~/.local/state/lusid`, and on a Mac `~/Library/Application Support/lusid/state`. Each user who applies the entry keeps a set of their own. The worker holds the directory and the set to what it holds the machine's to, with the user in root's place: a real directory or file, the user's own, which nobody else can write.
  - **It is refused what it is asked for that needs root**, before anything is probed, a preview and an apply alike, and lusid exits `1`. That is an item of the machine's side that `--select` names, and an item of the user's side whose `on_change` runs under `sudo`, which is of both sides at once. The message names each.
  - **It reads the machine's sets and writes none.** A thing the user's description stops naming that a set in `/var/lib/lusid/sets` still holds is dropped from the user's set and never removed, and the run says so with that set's name and `(the machine's)`. A run that keeps the machine's set reads no user's set.
  - **It moves no set.** A description that was applied before with no `side` has a set in `/var/lib/lusid/sets`, which stays there, root's. The user's first run starts a new set and reads each thing as found, so nothing lusid made under the old set is removed by a user's run.
- **Each set removes its own.** A thing the description stops naming is removed by a run that keeps the set that recorded it. The machine's side records in the machine's set and the user's in the user's, so neither side's run removes what the other's run recorded. A thing a run with no `side` recorded stays in the machine's set, and a run that keeps that set removes it once the description drops it.
- **A side wins over `--select`.** A selection picks among the atoms of the run's side: an atom of the other side is left though a name names it, or a named atom requires it. The one exception is the refusal of a user's run above.
- **A change set holds its side.** An apply held to the change set of another side's preview, or of a preview with no side, is refused as of another plan, and lusid exits `3`.
- **On Windows the rights lusid is started with say the side**, and an entry needs no `side`. Lusid starts no `sudo` on Windows and has no helper there, so no run takes an administrator's rights in the middle, and none applies both sides.
  - **Started as a standard user**, a run applies the user's side. It keeps the user's own set, `sets\<name>.json` under `%LOCALAPPDATA%\lusid\state`, and reads the machine's sets.
  - **Started as an administrator**, a run applies the machine's side: each item marked `sudo: true`, and each `user` and `windows-service`, which take no mark. It leaves the rest and says so, and keeps the machine's set, in `lusid\sets` under `%ProgramData%`. It has the rights from its start, so it asks for no password and starts no second program.
  - A machine with two accounts is applied twice, as on every system: once from an administrator's session and once from the user's. One entry serves both, since the rights say the side.
  - **A machine with Administrator protection turned on needs a person at its screen** for the machine's side. There an administrator's rights are given for one program at a time, behind a prompt on the screen, so a session over SSH may hold a standard user's rights alone, and lusid then applies the user's side. Lusid does not detect the setting, and nothing of this was read on such a machine.
  - An account in the administrators' group whose program is not elevated is a standard user's here, as Windows itself holds it.
  - An entry's `side` is held to the rights. `side = "machine"` started as a standard user, and `side = "user"` started as an administrator, are each refused by name before anything is probed, and the message says how to start lusid.
- **It is of this machine alone.** Lusid refuses an entry with a `side` by name with a `remote`, under `--dev` and under `--root`, and a worker that is root refuses the user's side: root's run is the machine's. [`preview --write-lock`](./cli.md#--write-lock) of a `side = "user"` entry is refused by name too, before anything is asked: a machine's lock is read as root. A `side = "machine"` entry writes its lock, which is read of the whole description.

### `lock`

```toml
lock = "./locks/web.lock"
```

The machine's [lock file](./lock.md). An entry that names one is a locked machine: every package the lock holds is held to its version there. An entry that names none floats, as before.

- **The file lies in the project**, and is named as a plan file is: see [Where a plan file lies](#where-a-plan-file-lies). A `lock` that is absolute or leads outside the project does not load, naming the entry.
- **The file is written by `lusid preview <machine> --write-lock`**, from what the machine holds: see [Writing a lock](./lock.md#writing-a-lock). That run alone needs no file there.
- **Two entries may name one lock.** The lock an image was built from then serves every entry of a box made from that image, as one `set` does.
- **A lock that is not there refuses the run**, by the file's name, before any worker is started: a preview and an apply, by every way in. So does a file that is no lock. `lusid runs` and `lusid check` read no lock.
- Every way in hands the file to the worker, as [`lusid-apply --lock`](../../lusid-apply/README.md#cli). A way that stages the plan stages the lock at its own place in the project.
- **A Windows entry names no lock.** A lock holds apt's packages and sources, so a [Windows entry](#os) with a `lock` is refused as `lusid.toml` loads, by the entry and the key.

### `listed` and `kinds`

```toml
listed = true
kinds = [
  { key = "file:/etc/caddy/Caddyfile", change = "modified" },
  { key = "apt:caddy", change = "added" },
]
```

What the entry says of the machine's [list](./list.md), the file on the machine that says which kinds of change it takes. Each key is optional, and each stands alone. Neither widens the machine's list, names another file or keeps the list unread.

- **`listed = true` says the machine is listed.** A run that finds no list on the machine is refused by name, before anything of the plan is read: a preview, an apply and a run that only parses. So a box whose list has gone missing takes no change. `listed = false` is as an entry with no `listed`: it turns no list off.
- **`kinds` are the kinds of change the entry takes.** A run is held to the kinds that both the machine's list and `kinds` hold. A kind that `kinds` names and the machine's list does not is still refused.
  - Each kind is a `key` and a `change`, as a [`[[kind]]`](./list.md#kind) of a list is, and is held to the same rules as the file loads: a key written out whole, of a resource type of lusid's, with no `*` or `?` in its name, and a `change` of `added`, `removed` or `modified`. A `lusid.toml` with any other kind does not load, and the error shows the entry's `kinds`.
  - `kinds = []` takes no change.
  - What [no list allows](./list.md#what-no-list-allows) is refused under `kinds` too.
- **On a machine with no list, a run of an entry with `kinds` is held to `kinds` alone.** With `listed = true` beside them the run is refused, since the list is gone.
- **An entry with neither** leaves a run as the machine has it: held to the machine's list where it holds one, and to nothing where it holds none.
- **A build reads neither.** A run [into a root](./cli.md#--root-dir) applies the whole description, as it reads no list.
- Every way in hands both to the worker, as [`lusid-apply --listed` and `--kinds`](../../lusid-apply/README.md#cli). `lusid check` reads neither, and `lusid runs` hands neither on.
- **Both are the sender's words.** They stop a mistake, as the list does. Whoever takes them out of the entry is held to the machine's list alone. The [guide](../guides/listed-machine.md) has when to write each.

### `os`

```toml
os = { type = "linux", linux = "debian", debian = 13 }
os = { type = "linux", linux = "arch" }
os = { type = "linux", linux = "ubuntu", ubuntu = "24.04" }
os = { type = "macos", macos = 15 }
os = { type = "windows", windows = 11 }
```

| Key | Values | Notes |
| --- | --- | --- |
| `type` | `"linux"`, `"macos"`, `"windows"` | A Windows entry is declared and checked, and a build of lusid for Windows applies it on the machine it is on: see below. |
| `linux` | `"debian"`, `"ubuntu"`, `"arch"` | The distro. Required when `type = "linux"`. |
| `debian` | integer | Major version (e.g. 12, 13). Required when `linux = "debian"`. |
| `ubuntu` | string `"YY.MM"` | e.g. `"22.04"`, `"24.04"`. Required when `linux = "ubuntu"`. |
| `macos` | integer | Major version, 11 or later (e.g. 15 for macOS 15.5). Required when `type = "macos"`. |
| `windows` | integer | The release, 10 or later (e.g. 11 for Windows 11). Required when `type = "windows"`. |

Arch is rolling, so no version field.

A macOS entry is one with no `remote`, run on the Mac it declares:

- With a `remote`, under `--dev` or under `--root` it is refused by name before any worker starts. lusid reaches no Mac over SSH, has no dev VM for one and builds no root of one.
- `lusid check` reads its plan as it reads any entry's.
- Its plan names only the resource types that are [for macOS](./resources.md#systems). An item of any other type is a mistake.
- lusid is built on the Mac itself, with [`just build-here`](../installation.md): no release holds a build for a Mac yet.

A Windows entry is one with no `remote`, as a macOS entry is. Today a `lusid` built for Windows previews and applies it on the machine it is on, for a plan of files, directories, registry values, scheduled tasks, local accounts, services and winget packages:

- `lusid check` reads its plan as it reads any entry's, on any machine.
- Its plan names only the resource types that are [for Windows](./resources.md#systems): a [`file` and a `directory`](./resources.md#on-windows), at paths written the Windows way, a [`registry`](./resources.md#resourceregistry) value, a [`scheduled-task`](./resources.md#resourcescheduled-task), a [`user`](./resources.md#a-user-on-windows), a [`windows-service`](./resources.md#resourcewindows-service), a [`winget`](./resources.md#resourcewinget) package and a [`winget-upgrade`](./resources.md#resourcewinget-upgrade) item. An item of any other type is a mistake at that item, and so is an `on_change`.
- With a `remote`, under `--dev` or under `--root` it is refused by name before any worker starts. lusid reaches no Windows machine over SSH, has no dev VM for one and builds no root of one.
- A [`lock`](#lock) and a [`vm`](#vm) are each refused as `lusid.toml` loads, by the entry and the key. A lock holds apt's packages and sources, and a `vm` shapes a dev VM.
- [`listed = true`](#listed-and-kinds) is refused as `lusid.toml` loads too: a Windows machine [holds no list](./list.md#where-it-lies). The entry's `kinds` still hold its runs.
- Its [`user`](#user) holds a `name` and a `home`, and no `primary_group`.
- A build of lusid for Windows [previews and applies the entry](./cli.md#a-build-for-windows) on the machine it is on: the items of [the user's side](#side) as a standard user, with the user's own set kept, and those of the machine's side as an administrator, with the machine's. `lusid runs` there lists and shows the records a worker kept.
- lusid is built on the machine itself: see [How to install lusid on Windows](../installing-on-windows.md).
- `windows` is the release alone, which a worker on the machine reads from the build the machine says: 11 from build 22000 on, and 10 before it. A release of Windows Server has no number of this kind: an entry declares none, and the worker's reading of such a machine refuses it by name.

### `user`

```toml
user = { name = "me", home = "/home/me", primary_group = "me" }
user = { name = "me", home = 'C:\Users\me' }    # a Windows entry
```

The user a plan reads as [`system.user`](./system.md), in a [`lusid check`](./cli.md#check), a preview and an apply alike, by every way in.

| Key | Type | What |
| --- | --- | --- |
| `name` | string | The user's name, as `system.user.name`. |
| `home` | string (path) | The user's home, as `system.user.home`. |
| `primary_group` | string | The user's primary group, as `system.user.primary_group`. Not for a Windows entry. |

- All three are required of a Linux or a macOS entry, and nothing is filled in: no machine is read to find a home or a group from a name. A key that is none of the three is refused.
- `name` and `primary_group` are not empty.
- `home` is held to what a target path in a plan is held to: absolute, with no `.` or `..` part, no empty part, so no `//`, and no `/` at its end. A plan builds the paths it writes from the home, and a home outside that rule would give it none it may write. `/` is taken, and a path a plan builds as `system.user.home + "/x"` is then `//x`, which the plan's read refuses.
- **A Windows entry** writes its `home` the Windows way, and the rule is the Windows one whatever machine reads the file:
  - It starts at a drive's root: a letter, `:` and `\`, as `C:\`. A UNC path, as `\\server\share`, and a device path, as `\\?\C:\x`, are refused.
  - Its parts are joined by one `\`. A `/`, a `.` or `..` part, an empty part, and a `\` at its end are refused. A drive's root alone, `C:\`, is taken.
  - Each part is a name Windows takes as it is written, as a part of a plan's [target path](./resources.md#target-paths) is: none of `< > : " | ? *`, no space or period at its end, and no device's name, as `CON`.
  - Two homes that pass may differ by case alone, as `C:\Users\me` and `c:\users\me`. The rule reads the text, and the text does not say whether they are one directory.
  - It names no `primary_group`: a file on Windows takes no group, so a plan has none to read, and an entry that writes the key is refused. A plan that reads `system.user.primary_group` for such an entry has a mistake at the read.
  - In TOML a literal string, in single quotes, holds each `\` as written.
- A `user` outside these rules is refused as `lusid.toml` loads, before any plan is read, by the key and at its entry, as a missing key is. So it is refused for every verb, and for every machine of the file:

  ```text
  failed to parse machines file /home/me/project/lusid.toml: TOML parse error at line 7, column 1
    |
  7 | [machines.web-a]
    | ^^^^^^^^^^^^^^^^
  a user's `home` "srv/deploy" must be absolute
  ```

- An entry with no `user` gives a plan no `system.user`, and a plan that reads it has a mistake at the read, in a check and in a run. A plan that reads no user needs none declared.
- It is no login. [`remote.user`](#remote) is the user SSH connects as, and no plan reads that one.
- The worker reads it and does not act as it. An operation runs as the user the worker runs as: whoever runs lusid for an entry with no `remote`, and root for one reached over SSH. Under [`--dev`](./cli.md#--dev) it is root for an entry with a `remote`. For one with none it is this `user`, whom the dev VM is made with as its login where it is not root, and the user of the cloud image where none is declared. A change of the name, the home or the primary group has the VM made with the old one refused until it is removed. What an item makes with no owner named is that user's, but for [an administrator's run on Windows](./system.md#the-user-is-read-not-acted-as). Declare the user the plan is written for.

### `remote`

```toml
remote = { host = "web-a.example.com" }
remote = { host = "10.0.0.5", user = "deploy", port = 2222, ssh_key = "~/.ssh/work_ed25519" }
```

| Key | Type | Default | What |
| --- | --- | --- | --- |
| `host` | string | required | Hostname or IP of the SSH target. |
| `port` | integer | `22` | SSH port. |
| `user` | string | `"root"` | SSH user. When not root, lusid wraps `lusid-apply` in `sudo -n` - user must have passwordless sudo. |
| `ssh_key` | string (path) | `~/.ssh/id_ed25519` | Private key to authenticate with. |
| `strict` | boolean | `false` | The machine is a [strict box](../guides/listed-machine.md#a-strict-box): its sshd allows this key one command, the box's own worker. |

- **`strict = true`** has lusid reach the machine by sessions of that one command and nothing else. It stages no worker and no file there, runs nothing under `sudo`, and sends each run to the box's worker on its stdin.
  - `user` is then the login alone. Who the worker runs as is the box's to say, in its forced command.
  - The box's worker and this lusid must speak one version of the stream. A box of another version is refused with both numbers, and is sent nothing.
  - `lusid ssh` to such an entry is refused: a strict box opens no shell.
  - `--dev` and `--root` are as for any entry with a `remote`: a dev VM and a root are no strict box.
- **The key says what the box is, and does not make it so.** A `strict = true` entry of a box that is not strict is refused at its first start, by name, and is sent nothing. An entry without the key of a box that is strict is refused too, and the refusal says to add it.

### `vm`

```toml
vm = { cpu_count = 4, memory_size = 4294967296, graphics = true }
vm = { graphics = false, login_password = "rehearsal" }
```

| Key | Type | Default | What |
| --- | --- | --- | --- |
| `cpu_count` | integer | backend default | Number of vCPUs. |
| `memory_size` | integer (bytes) | backend default | RAM in bytes (e.g. `4294967296` = 4 GiB). |
| `disk_size` | integer (bytes) | backend default | Virtual size of the guest root disk overlay. Raise this when the plan installs a lot of software - cloud images ship with a small partition. |
| `graphics` | bool | `true` | Open a QEMU display window. Set false for a VM with no desktop, and on a machine with no display, where QEMU ends at once with `gtk initialization failed`. Read at each start of the VM. The other keys are read when the VM is made. |
| `login_password` | string | none | A password for the login of the machine's dev VM, whose `sudo` then asks for it. With none, the login's `sudo` asks nothing. See below. |

A key that is none of these is refused as `lusid.toml` loads. So a misspelled key stops the load, and no VM is made as if the key were not written.

A [Windows entry](#os) holds no `vm`: lusid has no dev VM for a Windows machine, so the table is refused as the file loads, by the entry and the key.

#### `login_password`

A dev VM is made with a login whose `sudo` asks nothing, so that a run there asks nobody. `login_password` makes the VM with a login that has this password and a `sudo` that asks for it, to rehearse a machine whose `sudo` asks, as a workstation's does.

- **It is no secret, and never the password of a real machine.** It stands in `lusid.toml` as text, which the project keeps, and in the VM's directory on this machine. It is the throwaway password of a throwaway VM: make one up for it.
- **It is not empty and holds no control character or line break.** One that is either is refused as the file loads, by the key.
- **Whose password it is.** The login of the VM, who is the worker there: the entry's [`user`](#user), or the user of the cloud image where the entry declares none. The login is still reached over SSH by the VM's own key alone.
- **Refused where the worker in the VM is root**: an entry with a [`remote`](#remote), and one that declares the user root. The VM's login starts that worker under `sudo -n`, which a `sudo` that asks refuses. The file does not load, and the error names the machine and the key.
- **Read when the VM is made.** A VM that is there, made with no password where the entry now gives one, with one where it gives none, or with another, is refused before it is started or reached, as a VM made with another login is. The error says how the VM is removed: see [`--dev`](./cli.md#--dev).
- **A run asks for it.** A run in such a VM that has a step under `sudo` asks for the password as it starts, before anything is probed. On a terminal the TUI asks for it in a box. Under the plain log and `--json` `lusid` gives none, so such a run waits there ten minutes for a person to attach, with `lusid runs <machine> --dev <run>` on a terminal, and then ends as one that needs approval. A front end that starts the worker with `--answers` gives it on the worker's stdin, or by the run's road. See [A step that needs root](./cli.md#a-step-that-needs-root).

## ⚠️ Don't put secrets in `params`

`params` values are forwarded to `lusid-apply --params <json>`, which puts them in the process's `argv[]`. Visible via `ps`, and on Linux `/proc/<pid>/cmdline`, to any UID on the target. Who can read them on Windows was not read: take them as no secret there either.

Use [`@resource/secret`](../guides/secrets.md) for sensitive values. It is [not for Windows](./resources.md#systems): lusid has no type for a sensitive value there yet.

## See also

- [Apply modes guide](../guides/apply-modes.md) - when `remote`, `vm`, and `params` matter.
- [How to update a machine](../guides/updating-a-machine.md) - when one machine has two entries, each with a `set` of its own.
- [A listed machine](../guides/listed-machine.md) - when `listed` and `kinds` matter.
- [`lusid` crate README](../../lusid/README.md) - the CLI's view of the config.
