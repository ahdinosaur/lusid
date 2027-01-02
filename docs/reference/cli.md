# CLI reference

```
lusid [--config <path>] <subcommand>
```

## Global flags

| Flag | Env | Default | What |
| --- | --- | --- | --- |
| `--config <path>` | `LUSID_CONFIG` | `./lusid.toml` | Path to the project config. |
| `--log <level>` | `LUSID_LOG` | `error` | Log level: `error`, `warn`, `info`, `debug`, `trace`. |
| `--secrets-dir <path>` | `LUSID_SECRETS_DIR` | `<root>/secrets` | Override the secrets directory. |
| `--identity <path>` | `LUSID_IDENTITY` | `~/.ssh/id_ed25519` if present | SSH private key for decrypting project secrets. Required by `preview` and `apply` where the machine has secrets, and by `secrets cat`, `secrets edit`, `secrets rekey`; ignored by `check`, `runs`, `secrets ls` and `secrets check`. A project whose secrets directory holds no `lusid-secrets.toml` has no secrets, by every way in: a `preview` and an `apply` of it read no identity and decrypt nothing, and an item that names a secret fails at that item, by the secret's name. |
| `--no-tui` | `LUSID_NO_TUI` | off | Print a plain log on stderr where the TUI would be drawn. See [Output](#output). |

The TOML `log = "..."` in `lusid.toml` is overridden by `--log` / `LUSID_LOG`.

## A build that holds the local mode alone

A `lusid` built for macOS or for Windows holds the local mode alone: a run on the machine it runs on, under an entry with no `remote`. It holds no SSH client and no dev VM, and the way into a root that is not booted rests on Linux.

Every command and every flag is listed and read as on Linux, so a command line means one thing on every system. What the build does not hold is refused by name, before anything is reached, and lusid exits `1`:

| Asked for | Refused |
| --- | --- |
| [`lusid ssh`](#ssh-machine) | As the command, before its machine is looked up. |
| [`--dev`](#--dev), on `preview`, `apply` and `runs` | As the machine's dev VM. |
| [`--root <dir>`](#--root-dir), on `preview` and `apply` | As a root that is not booted. |
| A machine whose entry has a [`remote`](./lusid-toml.md#remote), strict or not | As a machine reached over SSH. |

- A refused way names the machine and the way, and no flag, since an [MCP tool](#mcp) gives the same text in its tool error, where a cancel tool puts its own words before it: one called with `dev` set to `true`, one that names an entry with a `remote`, and every call of `plan_rehearse` and of `dev_run_cancel`. The server lists the same tools on every system. The text names the system the build is for:

  ```
  machine "my-server" would be reached in its dev VM, which this build of lusid does not hold: it was built for macOS, and a build for macOS holds the local mode alone, a run on the machine lusid runs on, under an entry with no `remote`. A build for Linux reaches a machine every way
  ```

- `lusid ssh` is refused as itself:

  ```
  the command was refused before its machine was read: `lusid ssh` is not in this build of lusid: it was built for macOS, and a build for macOS holds the local mode alone, a run on the machine lusid runs on, under an entry with no `remote`. A build for Linux reaches a machine every way
  ```

- `--help` of the build, of `lusid` and of each command, ends with a line that names what it refuses. A build for Linux holds everything, and its help has no such line.
- The build embeds one worker, the one built for its own system and architecture. A build for Linux embeds the Linux worker of each architecture.

### A build for macOS

A build for macOS holds the whole local mode: each command but `ssh` runs, on the Mac lusid is on.

### A build for Windows

A build for Windows starts a run on the machine it is on, and reads the machine's records. Of the local mode it holds each command but `secrets edit`, and each flag but `--write-lock`:

| Command | What a build for Windows does |
| --- | --- |
| [`check`](#check) | Reads the plans, as on every system. |
| [`machines list`](#machines-list) | Lists the machines. |
| [`notices`](#notices) | Prints the build's notices, as on every system. |
| [`secrets ls`, `check`, `cat` and `rekey`](#secrets-subcommand) | Each as on every system. `cat` and `rekey` look for the default identity under `HOME`, which a session over OpenSSH there has: in a session with none, name the identity with `--identity`. |
| `secrets edit` | Refused: it has no temporary file that its user alone reads. lusid exits `1`. |
| [`preview --write-lock`](#--write-lock) | Refused: a lock holds apt's packages and sources, so [a Windows entry names none](./lusid-toml.md#lock). lusid exits `1`. |
| [`preview` and `apply`](#preview-machine-and-apply-machine) | Each starts a run on this machine, which [goes on without lusid](#a-run-goes-on-without-lusid). A standard user's run is of [the user's side](./lusid-toml.md#side), and one started as an administrator of the machine's: neither asks for a password. A [`file` and a `directory`](./resources.md#on-windows), a [`registry`](./resources.md#resourceregistry) value, a [`scheduled-task`](./resources.md#resourcescheduled-task), a [`user`](./resources.md#a-user-on-windows), a [`windows-service`](./resources.md#resourcewindows-service), a [`winget`](./resources.md#resourcewinget) package and a [`winget-upgrade`](./resources.md#resourcewinget-upgrade) item are for Windows, and an item of another type is a mistake at that item. |
| [`runs`](#runs-machine) | Lists the runs the machine keeps a record of, and shows or follows one, as on every system. The terminal UI answers the asks of a run it follows, and `--cancel` [stops a run](#canceling-a-run). |
| [`mcp`](#mcp) | The server starts and lists every tool. A tool that starts a run starts it as `preview` and `apply` do, and a tool that reads a machine's records starts the worker that reads. `run_cancel` asks, and then tells the run to stop as `--cancel` does. Any tool called with `dev` is a tool error that holds the refusal of its way, and so are `plan_rehearse` and `dev_run_cancel`: the dev VM. |
| `ssh`, `--dev`, `--root` and an entry with a `remote` | Refused as the table above has it. |

- An entry whose `hostname` is another machine's is refused as that first, as on every system.
- `--help` goes on after that line, and names `secrets edit`.
- The terminal UI takes no character typed by an Alt code, in its filter or anywhere else: Windows sends one as a key's release, and the screen acts on a key as it goes down.
- The worker lusid starts is unpacked into `%LOCALAPPDATA%\lusid\cache\lusid-apply\<version>\<arch>\`, as `lusid-apply-<digest>.exe`, a name that holds a digest of its bytes. Whoever can write that file runs as the person who starts lusid. So lusid holds the directory and the file to the account it runs as, by each one's owner and access list, and starts no worker from one that an account other than that one, the system and the administrators holds any right to: it names the directory or the file and the account, and exits `1`. Removing the directory mends it, and lusid makes it again.
- A worker that is running is never written over. A second lusid finds the file there, holds it to its account and to the bytes it embeds, and starts it.
- A plan file and a source are named with `/` between their parts, as on every system: `plans/web.lusid`, whichever separator the machine writes a path with.

## `machines list`

Print every machine declared in `lusid.toml` as a table, in the order of their ids.

```sh
lusid --config ./lusid.toml machines list
lusid --config ./lusid.toml machines list --json
```

With `--json`, stdout is one JSON array and nothing else, an object per machine, with the table's columns as its fields:

```json
[
  {
    "id": "web",
    "plan": "plans/web.lusid",
    "hostname": "web-a",
    "arch": "x86-64",
    "os": { "type": "linux", "linux": "debian", "debian": 13 },
    "remote": { "user": "root", "host": "web-a.lan", "port": 22 }
  }
]
```

- `id` is the machine's `[machines.<id>]` in `lusid.toml`.
- `plan` is the plan file's name, its place in the project, as a plan error and a run's `RunStarted` give it. It is the same however `--config` names the project, and on every machine.
- `os` is in the shape `lusid.toml` gives it.
- `remote` is `null` for a machine with no `remote` block. Otherwise its `user` and `port` are what lusid reaches it over SSH with, the defaults `root` and `22` where `lusid.toml` gives none.

The array is printed on one line. A config that does not load exits `1`, with the error on stderr and nothing on stdout.

## `check`

Say whether the project's plans are sound, with no machine reached.

```sh
lusid --config ./lusid.toml check
lusid --config ./lusid.toml check my-server
lusid --config ./lusid.toml check --json
```

- With no machine named, the plan of every machine in `lusid.toml` is checked, in the order of their ids. With one, by its id, that machine's plan alone. An id that `lusid.toml` does not hold is refused by its name.
- A plan is read on the machine lusid runs on, as far as a parse goes: it loads, its params and its `host-path` sources validate, its items expand to atoms, atoms of one key agree, and the epochs order. Nothing is probed.
- No machine is reached and no worker is started, whatever the entry holds: no SSH connection, no VM, and nothing staged. So a check keeps no [record](#the-record-of-a-run).
- What a plan reads as [`system`](./system.md#where-it-comes-from) is what the machine's entry declares, as in a run: its `hostname`, its `arch`, its `os`, and its [`user`](./lusid-toml.md#user) where it declares one. Nothing is read off the machine lusid runs on. A plan that reads `system.user` for an entry that declares no `user` has a mistake, at the read.
- A plan that names a resource type the entry's `os` is [not for](./resources.md#systems) has a mistake, at the item's `module`, which names the type, the `type` of the declared `os` and the systems the type is for: `` `@resource/apt` is not for macos: it is for linux ``. The entry's `os` alone is read for it.
- A `host-path` source is a file on the machine lusid runs on, so one that is not there yet, as a program still to be built, is a mistake.
- No secret is decrypted, so `--identity` is not read. Nor is any directory of lusid's own: a check runs with no home set.
- A project that declares no machine is refused, since a check of it would read no plan.

Stdout holds one line for each machine, written as that machine's plan is checked:

```
[mistake] db (plan): plans/db.lusid:7:5: <error>
[sound] web: plans/web.lusid: 12 atom(s) in 3 epoch(s)
```

- A sound plan's line holds the machine, its plan file by [its name](./lusid-toml.md#where-a-plan-file-lies), and how many atoms it reads to, in how many epochs.
- A mistake's line holds the machine, the kind of the mistake in a word, as [the plain log](#output) has it after `run failed`, and the error. A plan error says where it is, as `<file>:<line>:<column>`, or its file alone where the error points nowhere in it. A `host-path` error says where the plan writes its source in the same way. It has no place where its source is written in no file.
- It never says `no changes`: a check looks at no machine.

With `--json`, stdout is one JSON object on one line, and nothing else:

```json
{
  "sound": false,
  "machines": [
    {
      "id": "db",
      "plan": "plans/db.lusid",
      "system": {
        "hostname": "db-a",
        "arch": "x86-64",
        "os": { "type": "linux", "linux": "debian", "debian": 13 },
        "user": { "name": "deploy", "home": "/srv/deploy", "primary_group": "deploy" }
      },
      "sound": false,
      "error": {
        "kind": "Plan",
        "file": "plans/db.lusid",
        "span": { "start": { "line": 7, "column": 5 }, "end": { "line": 7, "column": 12 } },
        "message": "<error>"
      }
    },
    {
      "id": "web",
      "plan": "plans/web.lusid",
      "system": {
        "hostname": "web-a",
        "arch": "x86-64",
        "os": { "type": "linux", "linux": "debian", "debian": 13 }
      },
      "sound": true,
      "atoms": 12,
      "epochs": 3
    }
  ]
}
```

- `sound` at the top says whether every plan checked is sound.
- `machines` holds each machine checked, in the order of their ids. `id` is its `[machines.<id>]`, and `plan` its plan file's name.
- `system` is what the plan was given as `system`. It has no `user` for an entry that declares none.
- A sound plan has `atoms` and `epochs`, the counts of its line.
- A mistake has `error`, in the shape the final event of [a run's stream](#--json) gives a failed run's error: its `kind`, the fields of that kind, and its `message`. A plan error's `file` is the plan file's name and its `span` the place, each line and column counted from 1, with `span` `null` where the error points nowhere in the file. A `host-path` error has the same two, both `null` where the error has no place.

`check` exits `0` where every plan it checked is sound, and `1` where one has a mistake, with the machines named on stderr. It exits `1` with nothing on stdout where it checked nothing: a config that does not load, a machine `lusid.toml` does not hold, a project that declares no machine.

A check reads the project where it is. So does a run in the dev VM of an entry with no `remote`, through [the VM's mount](#--dev): it reads what a run on this machine reads, but for a file that a symlink leads to outside the project, which [is refused there](#--dev). A run over SSH, and a run in the dev VM of an entry with a `remote`, reads a copy of it that lusid stages on the machine, and what the copy holds is read off the plan as a check reads it: the plan file's directory, and every nested plan and `host-path` source of the project outside that directory, each at its place in the project. A file the plan reads through a symlink is copied too, at the place the plan's text gives it, the symlink's own name in it: a nested plan or a source below a symlinked directory, and a plan file or a source that is itself a symlink. So such a run finds the files a check found, a relative `host-path` among the machine's `params` included, but for one thing that is sound in a check and missing in that run:

- A symlink inside a directory source that no path of the plan goes through. The copy of a directory leaves out every symlink in it, where a run on this machine copies the symlink itself. Where the plan names a source below such a symlink too, the copy of the directory holds that source alone at the symlink's place.

A file or a directory with `state: "linked"` is a mistake in the check of an entry with a `remote`, of the kind `host-path`, at the item's `source`: every run of such an entry reads a copy that it removes at its end, and [refuses the item](#what-a-run-in-a-dev-vm-or-over-ssh-is-staged). For an entry with no `remote` the item is sound: its run reads the project where it stands, or in the dev VM's mount. A build into a [root](#--root-dir) is not held to this: it reads a copy of the project too, on the run's own `/run`, and its worker is told of no staged directory, so it makes the link whatever the entry holds, and the link leads to nothing in the root. Use `sourced` in a plan that is built into a root.

A `host-path` source under the secrets directory is staged as any other source of the project is, and its file is marked as a secret there as it is on this machine: its content is on the stream, and so in the record, as its length alone. The secrets the run decrypts are staged beside the staged project, or apart from the project a dev VM mounts, so the run is told where the project holds the secrets directory. Where the secrets directory lies outside the project, a source under it is a source outside the project, which [no plan reads](./plan-syntax.md#module-forms). A secrets directory whose path holds a `..` after a symlink, as `--secrets-dir` or `LUSID_SECRETS_DIR` gives it, starts no such run: lusid ends with an error that names the path, before it stages anything on the machine.

What becomes of a plan a check calls a mistake goes by the mistake:

- **A `..` that follows a symlink starts no run.** The copy holds no symlink, so the run would take the `..` out by the text and read another file than the path names here. A run that reads a dev VM's mount would end on the same mistake, as a run on this machine does. lusid ends before it reaches the machine or brings up a dev VM, with the error a check gives, on stderr: the plan file, the place and the symlink's name. It exits `1`, and nothing is on stdout, under `--json` too. That holds for a `module` and for a `host-path`, in the machine's plan file and in a nested plan. The MCP tool [`plan_rehearse`](#plan_rehearse) ends the same way, before it boots its dev VM: its tool error holds the same error.
- **A `linked` item of an entry with a `remote` stops no run before its worker starts.** The plan reads but for that item, so all that it reads of the project is staged, and its run [refuses the item](#what-a-run-in-a-dev-vm-or-over-ssh-is-staged) once it has read the plan on the machine, before any probe.
- **Any other mistake stops no run before its worker starts.** Its plan file's directory alone is staged, or nothing of the project where a dev VM mounts it, and its run reads the plan on the machine and says what it finds there. The run reads the `system` a check reads, so a mistake that rests on the plan and the entry alone, as a read of `system.user` for an entry that declares no user, ends the run as it ends the check.
- **A `..` that follows a symlink, after another mistake.** A read stops at its first mistake, so where that is a mistake of another kind, nothing has read the paths after it. Should the plan then read on the machine, a run that was staged a copy reads those paths by their text, in a copy of the plan file's directory with every symlink left out: a `..` that follows a symlink here is taken out with the part before it, and a file reached through a symlink is not there. A plan that a check calls sound has no such path.

## `preview <machine>` and `apply <machine>`

The verb, then the machine: its id in `lusid.toml`, the `<id>` of its `[machines.<id>]`.

```sh
lusid --config ./lusid.toml preview my-server
lusid --config ./lusid.toml apply my-server
```

`preview` shows what the machine's plan would change there and changes nothing a plan manages: see [`preview`](#preview). `apply` applies the plan. On a terminal it previews first, shows the whole preview and asks once: see [Approving an apply](#approving-an-apply).

An entry may say a [`side`](./lusid-toml.md#side), for a machine with two accounts. A preview and an apply of such an entry are told its side alike: each covers the items of that side, leaves each item of the other with no probe, and [says so](#output) before its first probe. The preview's change set holds the side, so an apply is held only to a preview of its own side. No flag tells a run a side: the entry does, and on Windows [the rights lusid is started with](./lusid-toml.md#side) do, for an entry with no `side` too.

How the machine is reached is read from its entry, so the command is the same for a machine wherever it is:

| The entry | The run |
| --- | --- |
| Has a [`remote`](./lusid-toml.md#remote) | Reaches the machine [over SSH](#over-ssh), and [goes on without lusid](#a-run-goes-on-without-lusid) once it has started. |
| Has a `remote` that says `strict = true` | Reaches the machine over SSH [as a strict box](#a-strict-box): the run is sent to the box's own worker, and nothing is staged. It goes on without lusid too. |
| Has no `remote` | Runs on this machine, as a child of lusid, and [goes on without it](#a-run-goes-on-without-lusid). The entry's `hostname` must be this machine's. |

- An entry with no `remote` whose `hostname` is not this machine's is refused, since nothing says how to reach it. Nothing is reached, and lusid exits `1`. The error names both hostnames, says why lusid took the machine to be this one, and offers the roads out. It leaves out a road that a run of the entry would be refused for the entry's system, for its `side`, for its dev VM's login, for its dev VM's image or in this build of lusid:
  - **A [`remote`](./lusid-toml.md#remote) in the entry, or the machine's dev VM with `--dev`**, for a Linux entry with no [`side`](./lusid-toml.md#side), in a build for Linux. A macOS or a Windows entry is applied on its own machine alone, a run of an entry with a `side` is refused every way but this machine's, and a [build for macOS or for Windows](#a-build-that-holds-the-local-mode-alone) holds neither. An entry whose [`vm`](./lusid-toml.md#vm) gives a `login_password` is offered no `remote`: with both it does not load. The dev VM is offered only where lusid has an image of the entry's `arch` and `os`, version and all, which [`vm/images.toml`](../../vm/images.toml) lists: lusid makes no dev VM for any other entry, and a run under `--dev` of one is refused.
  - **This machine's hostname in the entry, where it is this machine**, for an entry whose `os` is of the system this lusid was built for. A run of an entry of another system would end here before any probe, as this list says of an entry's `os`.
  - **A lusid run on that machine**, for every entry that is offered neither a `remote` nor the dev VM.

  Two of the roads it offers may still end in a refusal of their own. The dev VM is offered to an entry whose project holds the identity, whose run under `--dev` is refused [by that](#--dev). This machine's hostname is offered to an entry that declares another version or distribution of this machine's system, whose run ends at its `os`.

  The text names no flag, since the [MCP tools](#mcp) that reach a machine give it too, in their tool error. For a Linux entry with no `side` that lusid has an image for, in a build for Linux:

  ```
  machine "my-server" is not this machine: its entry has no `remote`, so lusid takes it to be the machine lusid runs on, but its hostname is my-server and this machine's is laptop. Give its entry a `remote` to reach it from here, use its dev VM in its place, or set its `hostname` to laptop if it is this machine
  ```

  For such an entry that lusid has no image for, in the same build:

  ```
  machine "my-server" is not this machine: its entry has no `remote`, so lusid takes it to be the machine lusid runs on, but its hostname is my-server and this machine's is laptop. Give its entry a `remote` to reach it from here, or set its `hostname` to laptop if it is this machine
  ```

  For a macOS entry, on a Mac:

  ```
  machine "my-mac" is not this machine: its entry has no `remote`, so lusid takes it to be the machine lusid runs on, but its hostname is my-mac and this machine's is laptop. Run lusid on that Mac, or set its `hostname` to laptop if it is this machine
  ```

  For the same entry, in a build for Linux:

  ```
  machine "my-mac" is not this machine: its entry has no `remote`, so lusid takes it to be the machine lusid runs on, but its hostname is my-mac and this machine's is laptop. Run lusid on that Mac
  ```

- An entry whose [`os`](./lusid-toml.md#os) is macOS or Windows has the last row's way alone. With a `remote`, under `--dev` or under `--root` it is refused before anything is reached, and lusid exits `1`. So are `lusid ssh` and `lusid runs` for such an entry with a `remote` or under `--dev`, an MCP tool that names such an entry with a `remote` or with `dev`, and `plan_rehearse` for any such entry. The error names the entry's system and the way that was asked for. A [build for macOS or for Windows](#a-build-that-holds-the-local-mode-alone) refuses each of these ways first, for any entry, with its own text:

  ```
  machine "my-mac" declares macOS, and lusid has no dev VM for a Mac: lusid applies a Mac's description only on that Mac. Run lusid there, under an entry with no `remote`
  ```

- An entry with a `remote` is reached over SSH from every machine, the one it declares included: its `hostname` is held against no machine's. So one entry is reached one way, wherever the command is run.
- The plan reads what the entry declares as its [`system`](./system.md), by every way in, as a [`check`](#check) does. The entry's `os` is held against the machine: where the machine the worker runs on has another OS, the run ends before any probe, as failed with the kind `Environment`, and lusid exits `2`. The final line names both:

  ```
  run failed (environment): this machine's OS is linux-arch, and its entry declares linux-debian-13: the plan is read for the declared OS, so nothing was probed. Set the entry's `os` to this machine's, or run the plan on the machine it declares
  ```

- An id that `lusid.toml` does not hold is refused by its name, before a `--change-set` file is read or any machine is reached, and lusid exits `1`.
- An entry that names a [`lock`](./lusid-toml.md#lock) is a locked machine, by every way in. A Windows entry names none: one that does is refused as `lusid.toml` loads. The lock file is read first: one that is not there, or is no lock, is refused by the file's name before any machine is reached or any worker started, and lusid exits `1`. The run then holds the machine's packages to the lock, as [the lock's page](./lock.md#what-a-lock-holds-a-machine-to) says. Where a package is installed ahead of the lock, the run ends before any probe, as failed with the kind `Environment`, and lusid exits `2`. The final line names each package and the two roads out:

  ```
  run failed (environment): 1 package(s) of this machine are ahead of its lock: curl (amd64) is installed at 8.15.0-1, and the lock holds 8.14.1-2. Lusid never takes a package back to an earlier version, so nothing was changed. There are two roads out. Write the lock again, so that it holds what the machine has. Or put each package back by hand, to the version the lock holds, and run again
  ```

  A locked machine is refused two things more, each before any probe: a source of apt's that the lock does not hold, which ends the run with the kind `Environment` and exit `2`, and a fetch of the plan that is not pinned, which is a plan error and exit `1`. See [What a locked machine refuses](./lock.md#what-a-locked-machine-refuses).

| Flag | On | What |
| --- | --- | --- |
| [`--dev`](#--dev) | both | Rehearse in the machine's dev VM, in place of the machine. |
| [`--root <dir>`](#--root-dir) | both | Run inside a root that no machine is booted from, in place of the machine. |
| [`--select <name>`](#selecting-a-part-of-a-plan) | both | Cover a part of the plan. May be given more than once. |
| [`--json`](#--json) | both | Write the worker's event stream on stdout, and nothing else there. |
| `--yes` / `-y` | `apply` | Preview nothing, and approve every epoch, unseen. See [Approving an apply](#approving-an-apply). |
| `--step` | `apply` | Preview nothing, and ask in the TUI before each epoch. See [Approving an apply](#approving-an-apply). |
| [`--change-set <file>`](#--change-set-file) | `apply` | Apply exactly the change set a `preview --json` of the same machine wrote. |

What either writes is under [Output](#output), and what it exits with under [Exit codes](#exit-codes).

### A run goes on without lusid

A run belongs to its worker, on this machine, in a dev VM and over SSH, and lusid watches it. This section is of those three ways in: a run [inside a root](#--root-dir) is lusid's own, and ends with it. Once the run has started, it goes to its end when lusid goes: lusid is killed, its terminal is closed, the program that reads `--json` or the plain log goes away, or the SSH session to the run's machine closes. [Its record](#the-record-of-a-run) holds the rest, and ends with the final event.

- **Ctrl-C stops the run, on `apply` and on `preview`.** It is a person's stop, and no going away. The first Ctrl-C tells the run to stop, as [`runs <machine> <run> --cancel`](#canceling-a-run) does: the step the run has out ends, nothing more is started, and the run ends as aborted. lusid stays on the run until then, and exits `130`. A run that had nothing more to start ends as it would have, and lusid exits as it ended. A preview changes nothing, and is stopped the same way.
  - **A second Ctrl-C leaves the run**, as `q` does, and lusid exits `6`. The run is told all the same, and stops when the step it has out has ended, which may be long. A second Ctrl-C that comes before the cancel is written waits for it, and lusid then leaves. So does a terminal that closes, and `SIGTERM`. The cancel waits on no step of the run, but on reaching its machine: on another one lusid opens a session and puts its worker there first, which a slow connection makes long. A third Ctrl-C leaves at once, and the cancel may then not be written. With the plain log and under `--json` lusid says so on stderr:

    ```
    lusid leaves the run once the cancel on its way is written or refused. Ctrl-C again leaves at once, and the cancel may then not be written.
    ```

  - **With the plain log and under `--json`** lusid says so on stderr, once the cancel is written:

    ```
    Ctrl-C told the run to stop: it starts nothing more once what it has out has ended, and lusid stays to its end. Ctrl-C again leaves the run.
    ```

    A cancel that could not be sent is said there too, with why: the run then goes on, and Ctrl-C again leaves it. Where a second Ctrl-C waits on the cancel, neither line says that lusid stays or that Ctrl-C again leaves, since lusid leaves.
  - **In the TUI** the screen asks nothing before it sends. While the run is in flight the footer reads `Ctrl-C stop the run · q leave, the run goes on`, and after a Ctrl-C it says that the run was told to stop. The screen stays up to the run's end, and past it until it is left, as after any run. Ctrl-C stops the run at an ask and at the password's box too. A cancel that could not be sent is shown with why, and Ctrl-C sends one again.
  - **Every other road is a front end that goes away**, and leaves the run going: `q` in the TUI, a terminal that closes, `SIGTERM`, a lost connection, and a reader of `--json` or of the plain log that goes. The run has a session of its own, with no terminal, from its first instant, so nothing a terminal sends reaches it.
  - **Ctrl-C on [`runs <machine> <run>`](#runs-machine)** leaves a run lusid came back to, and cancels nothing. And a signal that ends [`lusid mcp`](#mcp) leaves its runs: no person is at its terminal.
- **A Ctrl-C in the first instant of a run on this machine** reaches the run too, before it has its session, and ends it before it has begun anything. lusid then says nothing of a run it leaves, and exits `130`.
- **On Windows** a run goes on without lusid too, by what Windows has in place of a session:
  - **The run leaves its console**, so a Ctrl-C there and a console that closes do not reach it.
  - **The run is started outside the job lusid is in**, where that job lets a process leave it. A job is how Windows ends a group of processes together, and OpenSSH for Windows starts a session's commands in one that does let a process leave. So a run started over SSH goes on once the session has closed. In a job that lets none leave, the run is started in it and ends when the job does. lusid then says so in its log, for the nearest job it is in, at the level `warn`: the default level, `error`, does not show the line, and `--log warn` does. One job may lie in another: a run that left the nearest still ends with a job around it that lets none leave, and of that lusid says nothing.

    ```
    lusid is in a job that lets no process leave it, so the run's worker is started in that job: the run goes on past this lusid, and ends where the job ends its processes
    ```

  - **The run holds nothing lusid was started with.** So a program that reads lusid's output to its end, and an SSH session, each wait for lusid alone.
  - **Ctrl-C stops the run**, as above: the first one tells the run to stop and lusid stays to its end, and a second leaves it. No signal reaches a run that has left its console, so the stop is the cancel that [`runs <machine> <run> --cancel`](#canceling-a-run) writes. A Ctrl-Break and a console that closes end lusid as they end any program, and the run goes on.
  - **A run that is ended from outside did not end.** Windows ends a process with no word to it, as the Task Manager does. A run ended so writes no final event, and [`runs <machine>`](#runs-machine) lists it as one that did not end. Stop a run with Ctrl-C or with `--cancel`.
  - **A reader that goes away is met at the next line.** lusid leaves the run as it writes a line nobody takes, and not before: Windows does not say that a pipe's other end has closed.
- **lusid says which run it leaves.** Where it goes before the run has ended, it prints one line on stderr, with the run's name, and for a run on this machine the worker's process, and exits `6`. Where a signal ended lusid the line is as below, and else it is a line of lusid's log, with the log's time and level before it:

  ```
  left the run 20261206-023643-123-apply of my-laptop in flight (lusid was ended by SIGHUP): it goes on with nobody watching, as process 48211. `lusid runs my-laptop 20261206-023643-123-apply` follows it, and with `--cancel` stops it.
  ```

  For a run in a dev VM or over SSH the line names no process, and its command holds `--dev` for a dev VM:

  ```
  left the run 20261206-023643-123-apply of my-server in flight (the terminal UI was left): it goes on with nobody watching. `lusid runs my-server 20261206-023643-123-apply` follows it, and with `--cancel` stops it.
  ```

- **A connection that goes quiet.** A run goes on once its session has closed. A connection that is cut with no word, as when a laptop sleeps or a network drops, is closed only once the server gives it up. The run does not wait on it: past the line that names it, a run writes nothing into its session but its log, and a log line the session does not take is dropped. A run that asks while its connection is quiet does wait, at its ask, where the lusid that started it drew the TUI, and for ten minutes at most. A question gives up after ten minutes, whoever is watching: the time counts from when the run asked, by the run's own clock, and neither a screen that still shows the question nor the server's settings lengthen it. The run then ends as one that needs approval, and lusid exits `4`. The TUI shows the time a question has left beside it, as `unanswered, this question gives up in 9m 58s`, and tells the run nothing until it is answered. No flag or setting changes the ten minutes. Started by a lusid that draws no TUI, nobody is there, and the run ends so at once, but at the ask for [the password `sudo` wants](#a-step-that-needs-root), where it waits those ten minutes for a person to attach. What follows was run over SSH to OpenSSH 10.0 on Debian 13, with the connection cut by dropping its packets on the server's side.
  - **The machine is held while the run waits.** `runs <machine>` lists the run as `in flight`, and another `apply` on the machine, as the same user, is refused with `ApplyInFlight`. Once the run gives the ask up, the server gives the connection up or lusid's close of it gets through, whichever comes first, the run ends as one that needs approval.
  - **Ten minutes at most, whatever the server's settings.** A run left at its ask ends as one that needs approval ten minutes after it asked, cut or not, which a test holds on the worker's clock and no run over SSH measured. With a run cut at its ask and left cut, with `ClientAliveInterval 0` and `TCPKeepAlive yes` on the server, an `apply` started 55 seconds after the cut was refused with `ApplyInFlight`, and one started five seconds after the run's end, over a connection of its own, ran to its end. The server still held the cut session then: left to itself it gives such a connection up by the kernel's TCP keepalive, two hours with no word and then nine probes 75 seconds apart. A server that gives a quiet session up sooner ends the wait sooner: with `ClientAliveInterval 5` and `ClientAliveCountMax 3` in its `sshd_config`, a run ended 19 seconds after the cut. lusid sets nothing on the server.
  - **A connection that comes back within lusid's minute carries the answer.** A run cut at its ask for 30 seconds went on to its end once the connection was back and the ask was answered, and lusid exited `0`.
  - **A laptop that sleeps at an ask of another machine's run loses it ten minutes after the run asked.** The run's clock is its own machine's, so a run over SSH gives the ask up then, whatever the laptop does. Where the connection outlived the sleep, the laptop wakes to a run that needs approval, and where it did not, to a session that closed. A laptop that wakes before the ten minutes are up still has the ask, where the connection outlived the sleep. Not run. A fresh preview and apply carry on from a run that needs approval. A run on the laptop itself keeps its ask through any sleep: the run's clock does not count the time its machine is suspended, so after one the question stands for that much longer than the time the screen shows.
  - **A lusid that is stopped at an ask loses it the same way.** One stopped from outside, as by `kill -STOP`, holds its run's stdin open and writes nothing, and its run gives the ask up ten minutes after it asked. Brought back, it shows a run that needs approval. Ctrl-Z does not do this: in the TUI it is a key.
  - **A TUI left open at an ask holds its run for those ten minutes and no longer**, however long its lusid lives and however good its connection. The screen then shows a run that needs approval. A cancel ends the wait sooner.
  - **A cancel ends the wait.** `runs <machine> <run> --cancel`, over a connection of its own, ended a run that waited at its ask as aborted, at once. Who may cancel is under [Canceling a run](#canceling-a-run).
  - **A run past its ask goes to its end**, and removes what was staged for it: it did so in each run, with either setting of the server's. A reading worker watches its stdout, and so ends once the server gives its session up, where that comes before the run's end: read from the server's source, and not run with a connection cut. With `sshd`'s own settings, a session whose last lines the server could not send was given up 15 to 16 minutes after they were written, once the server's TCP stopped trying to send them.
  - **The lusid on the other end gives the session up within a minute.** It asks a server that has said nothing for 15 seconds whether it is there, and gives the session up once three asks in a row went unanswered, 15 seconds after the third: a minute after the server's last word, whatever the server's settings. Until then it shows the run as it last saw it, the ask included. Then its header reads `session closed: how the run goes is not known here`, and on `q` it says it left the run, that how the run goes is not known here, and the command that says, and exits `6`. A cut at the ask was given up 40 to 45 seconds after the cut, and one past the ask 50 to 55 seconds after it, the run then going on to succeed. A run still at its ask goes on waiting until lusid's close gets through, the server gives the connection up or its ten minutes run out. In the run cut at its ask, healed 94 seconds after the cut, the close got through and the run ended as one that needs approval 13 seconds after the heal: a cut longer than lusid's minute carries no answer. After a cut long enough that lusid's TCP has stopped trying to send its close, the run's ten minutes end the wait, as above.
- **A program that reads lusid and goes away.** Where `--json`'s stdout or the plain log's stderr is a pipe, lusid leaves the run as soon as nothing holds the pipe's other end, whether or not the run has a line to write then. A run can write none for as long as a command takes, and lusid does not wait for the next. On Windows it does: it leaves as it writes the next line, as above. A reader that goes once it was shown the run's end changes nothing: lusid exits as the run ended. A file and a terminal have no reader that goes, and over a socket lusid leaves once a write to it fails.
- **A session that closes under lusid.** Where the SSH session to a run's machine closes with neither an exit status nor a signal of the worker, as a connection that is lost or given up as quiet does, lusid has left that run too, and exits `6`. The close says nothing of the run, which may have ended meanwhile, so lusid says neither that it goes on nor that it failed. The plain log has no line that starts with `run `, the TUI's header reads `session closed: how the run goes is not known here`, and the line lusid leaves on names the command that says:

  ```
  left the run 20261206-023643-123-apply of my-server (the session to its machine closed with no word of how its worker ended): how the run goes is not known here. `lusid runs my-server 20261206-023643-123-apply` says.
  ```

- **Coming back to it.** [`runs <machine>`](#runs-machine) lists the run as `in flight` until it ends. `runs <machine> <run>`, the command lusid's line holds, follows it: it shows what the run has written, then each event as it comes, and exits as the run ends. On a terminal it draws [the TUI](#a-run-on-a-terminal), as the run's own command did. Leaving that command before it has shown the run's end exits `6` too, with a line that says which run it stopped following.
- **Stopping a run.** Ctrl-C on the `apply` or the `preview` that started the run tells it to stop, as above. [`runs <machine> <run> --cancel`](#canceling-a-run) does from anywhere else, by every way in, with `--dev` for a run in a dev VM. So does `x` in the TUI of `runs <machine> <run>`, once it has asked. The run starts nothing more, and ends as aborted, with a final event that says where it stood. Nothing it changed is put back.
- **A signal stops it the same way, on Linux and macOS.** `SIGTERM` or `SIGINT` to the worker's own process, as `kill 48211`, is a cancel too: the run ends as aborted, with its final event. A signal that reaches the run's commands as well, as one sent to the worker's whole process group is, ends the command that is out: that operation fails, and the run ends as failed. A second signal to the worker changes nothing. A worker that is killed outright, as by `kill -9`, writes none: the listing then says `did not end`, an operation it had started may run on to its own end, and a run in a dev VM or over SSH leaves what lusid staged for it, which the next run on the machine removes. On Windows a run takes no signal: Ctrl-C and `--cancel` stop it, as above.
- **Finding the process.** The line lusid printed names it, for a run on this machine. `pgrep -af lusid-apply` lists every worker with its command line: a run's holds `--carry-on`, and the project's directory after `--root`. On Windows `Get-Process lusid-apply-*`, in PowerShell, lists each worker, with no command line.
- **An ask with nobody there ends the run as one that needs approval.** A run under `--step`, or one that asks about [a change the preview could not know](#a-change-the-preview-could-not-know), ends so at the first ask after lusid has gone, before that epoch's first operation. It is no abort: nobody said no. A run that asks for [the password `sudo` wants](#a-step-that-needs-root) waits ten minutes first, for a person to attach.
- **One apply at a time.** An `apply` started while an apply is in flight on the machine, as the same user, is refused before it reads the plan: it exits `2`, and its error has the kind `ApplyInFlight` and names the run in flight. A `preview` runs beside an apply. In a dev VM and over SSH each run reads [files staged for it alone](#what-a-run-in-a-dev-vm-or-over-ssh-is-staged), so a run that starts takes nothing from one in flight.
- **In a script.** A shell goes on to its next command after a Ctrl-C at lusid, since lusid is not ended by the signal: it exits `130` once the run it stopped has ended, or `6` where it left the run. Check the exit code.
- **Ctrl-Z and `Ctrl-\`, outside the TUI, on Linux and macOS.** Ctrl-Z stops lusid and not the run, which goes to its end: lusid reads a run through its record, and the run waits on nothing lusid reads. Once `fg` lets lusid go on, it shows the run from where it stopped reading. A run that asks about a change ends as one that needs approval, as with any lusid that draws no TUI: nobody is there to answer. In the TUI Ctrl-Z is a key and stops nothing. A lusid that draws the TUI and is stopped from outside at an ask leaves its run waiting until the question's ten minutes are up: see "A connection that goes quiet". What the worker logged while lusid was stopped, past what a pipe holds, is lost. `Ctrl-\` ends lusid with no line, and the run goes on.
- **`sudo`.** The run has no terminal, whoever watches it, so a `sudo` in it does not find the time stamp a `sudo -v` made on a terminal. A run with a step under `sudo` authenticates itself, once, as it starts: where `sudo` wants a password it asks for one, and where `sudo` wants none it asks nothing. See [A step that needs root](#a-step-that-needs-root).
- **The worker's log.** What the worker logs after lusid has gone is lost. Its events are in the record.

#### A command that asks on the terminal

A run has no terminal. A command in it that opens one fails at once, by its own error, as `cat: /dev/tty: No such device or address`, and the run ends as failed, with a final event. So does a `sudo` that a command of the plan starts itself, where it wants a password: `sudo: a terminal is required to read the password`. Only lusid's own steps, and an AUR build, are given the password the run holds, as [A step that needs root](#a-step-that-needs-root) says: a command of the plan is handed no helper of lusid's, and `sudo` hands none on to a command it runs. So give every command what it needs with no prompt, as `sudo -n` and `--noconfirm` do.

#### A step that needs root

This section is of Linux and macOS. On Windows a run starts no `sudo` and asks for no password: the rights lusid is started with say [the run's side](./lusid-toml.md#side), and an administrator's run holds what it needs from its start.

Every step of a run that lusid itself raises to root is `sudo -A`: a probe or a change of an item with `sudo: true`, each change of a package, a user, a group or a system unit, the probe of a [`pacman-upgrade`](./resources.md#resourcepacman-upgrade) item, which fetches pacman's databases into a directory of lusid's own, and two things a worker that is not root does, on this machine or in a dev VM: the keeping of [the machine's managed set](./lusid-toml.md#set) by an apply, and the read of what lusid wrote of a secret's file the description [stopped naming](#what-the-description-stopped-naming), by an apply and by a preview. An AUR build is the exception: `paru` calls `sudo` itself. With `-A`, `sudo` reads no terminal. Where it wants a password it runs a helper, which is the worker's own binary, with its prompt, and where it wants none it runs no helper and the step runs.

**A run authenticates once, as it starts.** A run that has such a step starts `sudo -A true` before its first probe, so before any change and before any ask about a change. A preview has such a step where an item with `sudo: true` is probed, where a [`pacman-upgrade`](./resources.md#what-a-preview-fetches) item is probed, or where it reads what is at a file it would [remove](#what-the-description-stopped-naming) whose item had `sudo: true`, and an apply where anything of the list above is in what it covers, though nothing of it turns out to change, or where it is to [remove](#what-the-description-stopped-naming) a file whose item had `sudo: true`. So every apply by a worker that is not root has one, whatever its plan holds: it keeps its set as root. And so has a preview by such a worker where the description stopped naming a secret's file lusid made, whatever that item's `sudo`: what lusid wrote of the secret is in a file only root reads ([A type's undo](./resources.md#a-types-undo)). A run with no such step starts no `sudo`.

**An apply whose set cannot be kept does not go on.** Where `sudo` grants a worker that is not root nothing, as for a user who may not use it, or does not grant the start that keeps the set, the apply ends as failed before anything is probed or changed, and lusid exits `2`. Where the set is all the run wanted root for, the error names `/var/lib/lusid/sets` and holds what `sudo` said:

```text
run failed (environment): the run's managed set cannot be read or kept: the set /var/lib/lusid/sets/dotfiles.json cannot be kept: the sets' directory /var/lib/lusid/sets is root's alone to write, and this worker (uid 1000) did not come to write there as root under sudo. A user with no admin rights keeps a set of their own, of what needs no root, by `side = "user"` in the machine's entry. What came of sudo: the run has a step that needs root, and sudo did not grant it, before anything was probed or changed. sudo asked for the password once and granted nothing: the password was wrong, or this user may not run a command as root. sudo said:
me is not in the sudoers file.
```

**A run of the user's side starts no `sudo`.** An entry with [`side = "user"`](./lusid-toml.md#side) keeps its set under the user's own state directory, so nothing of such a run is raised to root and nobody is asked for a password. It leaves each item of the list above, which is the machine's side, and says so. One that `--select` asks by name for such an item is refused before anything is probed, a preview and an apply alike, and lusid exits `1`:

```text
run failed (plan): plan.lusid: this run is the user's side (`--side user`), which starts no sudo, and it was asked for what needs root: tools/curl in plan.lusid (apt:curl). Nothing was probed. An item that needs root is the machine's side, which this run leaves unless `--select` names it: take it out of those names. An `on_change` operation under sudo is of no run of the user's side: take it off the item
```

**A run as root is refused a `brew`, a `brew-refresh` and a `brew-upgrade` item.** Homebrew refuses root, so its packages are applied by a run as the user who owns Homebrew. A run whose worker is root, as one started under `sudo`, ends before anything is probed where it covers a [`brew`](./resources.md#resourcebrew), a [`brew-refresh`](./resources.md#resourcebrew-refresh) or a [`brew-upgrade`](./resources.md#resourcebrew-upgrade) item, a preview and an apply alike, and lusid exits `1`:

```text
run failed (plan): plan.lusid: this run's worker is root, and the plan holds what never runs as root: tools in plan.lusid (brew:formula/wget). Nothing was probed. Homebrew refuses root, so a `brew`, a `brew-refresh` and a `brew-upgrade` item are applied by a run as the user who owns Homebrew: start lusid as that user, or name the rest of the plan with `--select`
```

**A run of the machine's side names what `sudo` did not grant.** An entry with [`side = "machine"`](./lusid-toml.md#side) applies what needs root. Where `sudo` grants the run nothing, as for a person with no admin rights or a wrong password, an apply ends before anything is probed, and lusid exits `2`. So does a preview that has a probe under `sudo`, as of a file with `sudo: true`. A preview whose probes all run as the user starts no `sudo`, and runs:

```text
run failed (environment): this run was told to apply the machine's side (`--side machine`), which needs root, and sudo did not grant it: tools/curl in plan.lusid (apt:curl). Nothing was probed. The machine's side is an administrator's to apply. A user with no admin rights applies the user's side, by `side = "user"` in the machine's entry. What came of sudo: the run has a step that needs root, and sudo did not grant it, before anything was probed or changed. sudo asked for the password once and granted nothing: the password was wrong, or this user may not run a command as root. sudo said:
me is not in the sudoers file.
```

A preview keeps no set, and runs, but where the description stopped naming a secret's file lusid made: it reads what lusid wrote of the secret as root, and where `sudo` grants nothing it is refused by a message that names the file that holds it, `/var/lib/lusid/sets/<name>.secrets`.

- **Where `sudo` wants no password**, as on a server and in a dev VM, nothing is asked, and nothing of it is in the run's stream. An agent works alone there.
- **Where `sudo` wants one**, the run asks for it: its stream holds the event `SudoAsks`, with `sudo`'s own prompt, and the plain log the line `[sudo asks] for a password: [sudo] password for me:`, with a line after it that says how to give one. The password is given by a front end that answers, on the run's road or on the stdin of a worker it started with `--answers`, as one line of JSON that holds the ask's token. [`lusid-apply`](../../lusid-apply/README.md#the-passwords-ask) has the line.
- **You are asked no more by that run.** `sudo` keeps what it granted for the run's worker for as long as the machine's `timestamp_timeout` says, fifteen minutes as Debian builds `sudo` and five as Arch does, counted from the last `sudo` the worker started. A step that comes after `sudo` has let the grant go, as the one after a command that ran longer than that, finds `sudo` asking again, and the run answers it from memory: the worker holds the password `sudo` took until the run ends, and gives it to each later `sudo` of the run that asks. So a run asks a person at its start alone, and never part way through, however long it runs.
- **`--yes` is no password.** It answers every ask about a change, and not this one.
- **A run that nobody can type into waits for a person.** The plain log, `--json` and the MCP tools show no ask a person could answer, so a run under one of them that `sudo` asks for a password has nobody there. It waits at the ask, with nothing probed and nothing changed, for a person to attach on a terminal:

  ```sh
  lusid runs my-laptop 20261206-023643-123-apply
  ```

  - That command draws [the screen of the run](#runs-machine), with the box below, and the password typed there lets the run go on. The first lusid shows the rest of the run as it comes, and exits as the run ends.
  - **The plain log says so once**, in the line after the ask, with the command for this run. The plain log of a record, as `runs <machine> <run> --no-tui` prints it, leaves the line out: the run may be long over. `--json` passes the stream on, the `SudoAsks` in it, and says nothing more: the run's name is in the stream's `RunStarted`.

    ```text
    [sudo asks] for a password: [sudo] password for me:
    [sudo asks] this log gives no password: the run waits 10 minutes, until 2026-12-06T02:46:43Z, for a person to give it at a terminal, with `lusid runs my-laptop 20261206-023643-123-apply`, and then ends as one that needs approval
    ```

  - **It waits ten minutes**, the time [every question of a run has](#a-run-goes-on-without-lusid), and no flag or setting changes it. The time counts from the ask and from nothing else: a screen that shows the box shows the time left, and a box left open gives up with it. The plain log's line says when that is, by the clock of the run's machine. A password that was wrong is asked for again, in a question with ten minutes of its own.
  - **Then the run ends as one that needs approval**, before anything is probed or changed, and lusid exits `4`:

    ```text
    run needs approval at epoch 1: sudo asked for a password, and nobody gave it: a run waits 10 minutes at that ask for a person to attach
    ```

  - **An apply that waits holds the machine.** It is in flight, so another `apply` there, as the same user, is refused and names it. [`runs <machine> <run> --cancel`](#canceling-a-run) ends the wait at once, and the run ends as aborted.
  - A preview waits as an apply does: `preview <machine> --no-tui` asks before its first probe under `sudo`.
  - **An agent works alone only where `sudo` asks nothing**: on a server, and in a dev VM whose login has no password. Each MCP tool says what it does where `sudo` asks: [`plan_preview`](#tools), [`change_set_apply`](#change_set_apply), [`plan_rehearse`](#plan_rehearse) and [`run_events`](#tools).

- **On a terminal, the TUI asks for it in a box.** A pane `sudo asks for a password` comes up above the pages, with `sudo`'s own prompt, and the header reads `awaiting the sudo password`.
  - What you type is not shown: the box draws a `•` for each character.
  - Enter gives the password to the run. Esc refuses, and the run ends as aborted, with nothing changed, and lusid exits `130`.
  - A letter is typed while the box is up, whatever it does elsewhere: `q` there is a letter of the password, and leaves nothing. Backspace takes the last one back. Ctrl-C does what it does on the rest of the screen: it stops a run that this `apply` or `preview` started, and leaves one lusid came back to. Any other key does nothing.
  - After a wrong password the box comes back empty and says `that password was wrong, and sudo asks again`.
  - [`apply` on a terminal](#on-a-terminal) asks once for its two runs. Where its preview has a step under `sudo`, as one with a `pacman-upgrade` item has, the box comes up as the preview starts, ahead of the ask about the changes. Else it comes up after the yes, as the apply starts.
  - The screen of [a run lusid came back to](#a-run-on-a-terminal) shows the box too, where the run stands at that ask.
- **A wrong password is asked again.** `sudo` asks again after a wrong password, and the run asks again with it: a second `SudoAsks`, with a token of its own, that says it follows a wrong password, and in the plain log the line `[sudo asks] again, the password it was given was wrong: [sudo] password for me:`. The right password then lets the run go on. A wrong password is kept out of every event, record and log as the right one is.
- **`sudo` says how often**, and lusid holds no number for it: three times unless the machine's sudoers sets another `passwd_tries`. Once `sudo` has had enough, the run ends as failed, before anything is probed or changed, and lusid exits `2`. The error says how many passwords `sudo` was given, and what `sudo` said:

  ```text
  run failed (environment): the run has a step that needs root, and sudo did not grant it, before anything was probed or changed. sudo asked for the password 3 times and granted nothing: the password was wrong each time, or this user may not run a command as root. sudo said:
  Sorry, try again.
  Sorry, try again.
  sudo: 3 incorrect password attempts
  ```

- **A refusal** ends the run as aborted, as a no to any ask does, and lusid exits `130`.
- **The password is in no event, no record and no log.** The worker hands it to `sudo` and to nothing else, and from then on replaces it with `<redacted>` wherever a command of the run prints it: see [Where plaintext lives](../guides/secrets.md#where-plaintext-lives).
- **What `sudo` must grant** for this: `true`, as the user the worker runs as. A worker that is not root needs one command more granted, the worker's own binary: an apply starts it to keep the set, and an apply or a preview starts it to read what lusid wrote of a dropped secret's file. The run authenticates with that command and not with `sudo -v`, which asks wherever one rule of the user asks, though another grants everything with no password. On Linux the worker names its binary as `/proc/<the worker's pid>/exe`. On macOS it names the path it was started from, which for a run on this machine is `~/Library/Caches/lusid/lusid-apply/<lusid's version>/<arch>/lusid-apply`.

The helper asks a person only at that start. At a later step whose `sudo` asks again, it gives the password the run holds, once for each `sudo`. An AUR build's own `sudo` is answered the same way: `paru` starts it, so it finds nothing of what the run's worker was granted, and lusid starts `paru` with the helper named and has it start `sudo` with `-A`. The `sudo` that `paru` starts before the build and through it runs `true`, as the run's start does, and not `sudo -v`, so it is granted wherever the run's start was.

The run gives the password only to what it started itself: the helper of its own `sudo`, and of a `sudo` that `paru` starts.

- **Another program that runs as you is given nothing**, though it asks as the helper does, and neither is a `sudo` it starts with lusid's helper named. Its helper prints the lines below. [Where plaintext lives](../guides/secrets.md#where-plaintext-lives) says how the run tells what it started, and what gets past that in a dev VM whose login has a password.
- **The helper asks at a socket**, a file in a directory only you can enter, which the run makes and removes.
  - On Linux the directory is under lusid's runtime directory: `$XDG_RUNTIME_DIR/lusid`, or `/run/user/<uid>/lusid` where the variable is not set. It is outside your home and outside `/tmp`, so a sandboxed app or a container that was handed either does not reach the socket.
  - On macOS it is under your own directory for temporary files.
- **On Linux such a run needs the runtime directory.** A login session makes the directory it lies in. Where there is none, as for a user that a systemd unit runs as and that never logged in, the run ends as it starts, with nothing probed or changed, and the error names the path and `XDG_RUNTIME_DIR`. Start the run from a login session of that user, or name a directory of that user's alone in `XDG_RUNTIME_DIR`, of a path short enough for a socket: about 80 characters.
- **A worker that is killed outright leaves the socket and its directory.** They hold no password and nothing answers there. On Linux they go with the runtime directory.

A `sudo` that does not take the password the run holds asks its helper a second time, and is given nothing: the run hands one `sudo` no password twice, and asks nobody. That step fails with what the helper and `sudo` wrote, and nothing waits:

```text
Sorry, try again.
lusid-apply: sudo asked for a password, and the run of lusid that started it gave none: it wrote no password. A run gives the password it holds once to each sudo, and none once it has ended (sudo's prompt: `[sudo] password for me:`)
sudo: no password was provided
sudo: 1 incorrect password attempt
```

A run whose `sudo` asked nothing as it started holds no password. Where a later `sudo` of such a run asks, as on a machine that grants `true` with no password and asks for another command, the helper says `a run of lusid has none to give`, and `sudo` says `sudo: a password is required`.

A probe that fails so is a [failed probe](#a-probe-that-fails): an apply ends there, and a preview marks the atom and goes on. A change fails at its operation, whose error names the command and whose output holds those lines.

#### What a run in a dev VM or over SSH is staged

lusid copies what one run reads onto the run's machine, into a directory of that run's own, and the run removes the directory at its end. The project is among it over SSH and in the dev VM of an entry with a `remote`. In the dev VM of an entry with no `remote` the run reads the project where [the VM mounts it](#--dev), and the directory holds nothing of it.

- **Where.** `stage/<user>/runs/<start>` beside the worker: under `/var/lib/lusid` over SSH and in a dev VM [whose worker is root](#--dev), and in the home of the VM's login in any other dev VM. `<user>` is the SSH user, or the VM's login, and `<start>` names the one start, so no two runs share it.
- **Whose.** `stage/<user>` is that user's alone, and over SSH the stage that holds it is root's. Two SSH users of one machine each stage in their own, so both can stage at once, and neither takes anything the other staged. An apply still does not begin beside an apply in flight, whoever started it.
- **What.** The plan directory and what the plan reads of the project outside it, except in a dev VM that mounts the project, which is staged neither. The plan's secrets where it has any, re-encrypted for the machine, the change set of an apply held to one, and in a dev VM the VM's own key.
- **Held from its making.** lusid keeps a small process on the machine for as long as its connection is open, which makes the directory and holds it until that connection closes. The run holds it too once it has begun. So the machine knows whose each directory is, and one that nobody holds is removed.
- **Its end.** The run removes the directory once it has ended, however it ended, with lusid there or not. lusid removes nothing of a run's. A run that reads a mount removes this directory alone, and no file of the mount.
- **A lusid that is ended before its run began** leaves nothing: Ctrl-C in the middle of an upload, a lost connection, or a lusid that was killed. The directory is removed once the connection has closed, with the secrets that were staged in it. A start that failed removes its directory at once.
- **A run that was killed** removes nothing. The next run to start on the machine removes what was staged for it.
- **A `linked` file or directory** is refused by a run that was staged the project: its link would lead to its source in that directory, which is gone at the run's end. An apply, a preview and a parse each end as failed once the plan is read, before any probe, with the exit code `1`. The error's kind is `host-path`, placed at the item's `source` in the plan file, and its message names the item's `path` and says to use `sourced`. Use `sourced` in a plan that runs over SSH, or in the dev VM of an entry with a `remote`. In a dev VM that mounts the project the link points into the mount, and holds.
- **What a run says of a source** names no such directory. A run names a file or a directory a plan reads by its place in the project, as `files/motd`, so two runs of one project say the same of it. The message of a probe or an operation that failed may still hold the path it read.

### `--dev`

A build of lusid for macOS or for Windows [refuses it](#a-build-that-holds-the-local-mode-alone).

```sh
lusid --config ./lusid.toml preview my-server --dev
lusid --config ./lusid.toml apply my-server --dev
```

With `--dev` the run goes to the machine's dev VM, in place of the machine: a QEMU VM on this machine that matches the entry, which lusid reaches over SSH. The VM is made where there is none, booted where it is not running, and left running, so a later run reuses it. Cloud images are cached under `~/.cache/lusid/vm/images/`. The machine itself is not reached, whatever its entry holds, so `--dev` rehearses a plan for a Linux machine with a `remote` and for one with none. A macOS or a Windows entry has no dev VM, and is [refused by name](#preview-machine-and-apply-machine).

The worker in the VM is who the entry's own way would have it be, so that what passes in the rehearsal passes on the machine:

| The entry | The worker in its VM |
| --- | --- |
| Has a [`remote`](./lusid-toml.md#remote) | Root, as [over SSH](#over-ssh), whatever [`user`](./lusid-toml.md#user) it declares. |
| Has no `remote`, and declares the `user` root | Root. |
| Has no `remote`, and declares another `user` | That user, as on the machine itself. |
| Has no `remote` and no `user` | The user of the cloud image: `debian` or `arch`. |

- **Where the worker is root**, lusid logs in to the VM as the image's user and starts the worker under `sudo -n`, as it does over SSH for an SSH user who is not root. It puts the worker at `/var/lib/lusid/lusid-apply`, and stages under `/var/lib/lusid/stage/<login>`. The VM holds no user the entry declares.
- **Where the worker is the declared user**, the VM is made with that user as its login: the name, the home and the primary group as the entry writes them, the VM's own key, and a `sudo` that asks nothing, or one that asks for the login's password where the entry gives one. The rule that asks nothing is in `/etc/sudoers.d/90-cloud-init-users`, and `sudo` takes the last rule that matches. So a plan that lands a rule that asks in a file read before it, as `%wheel ALL=(ALL:ALL) ALL` in `/etc/sudoers.d/10-wheel` with the login in `wheel`, leaves every command granted with nothing asked and `sudo -v` asking, and a run starts no `sudo -v`. A rule that asks in a file read after it, as `99-wheel`, has every command ask, and a run there asks for a password as it starts, which a login made with none cannot give. The image's own user is not made. lusid logs in as the declared user, puts the worker in the declared home and stages its own files there. What a run makes with no owner named is that user's, as on the machine.
- **A VM's login is fixed when the VM is made.** Where a machine's VM was made with another login than its entry gives now, by the name, the home or the primary group, lusid refuses it before it reaches it, and opens no session as the old login. The error names the VM, both users and the VM's directory. No command of lusid stops or removes a VM: end its QEMU process where it runs, with the `kill` the error gives, then remove the directory, and the next `--dev` makes the VM again. What its disk holds goes with it.
  - A VM that an earlier lusid made has the image's user as its login. So it is refused once where its entry has no `remote` and declares a user who is not root. One entry keeps such a VM: the one that declares the image's own user as it is, by its name, the home `/home/<name>` and the primary group `<name>`.
- **A login with a password.** An entry whose worker in the VM is not root may give the VM's login a password, [`vm.login_password`](./lusid-toml.md#login_password): the declared user's, or the image's own user's where the entry declares none. The login's `sudo` then asks for it: `sudo -n true` there exits `1` with `sudo: a password is required`. lusid's own steps in such a VM call no `sudo`, so the worker is put, staged for and started as in any other. A run there with a step that needs root asks for the password as it starts, and where nobody gives it, as under the plain log, waits ten minutes for a person to attach and then ends as one that needs approval: see [A step that needs root](#a-step-that-needs-root). The password is fixed when the VM is made, as the login is: a VM made with none where its entry now gives one, with one where it gives none, or with another, is refused before it is started or reached, and the error says how the VM is removed, as above.
- [`runs <machine> --dev`](#runs-machine), with `--cancel` and without, starts its worker as the run's was, so it reads the records that run kept.
- An item with no `sudo` that writes where only root can passes in such a rehearsal as it passes over SSH.
- A VM that an earlier lusid ran such an entry in keeps those runs' records in the home of its login, where `runs <machine> --dev` no longer reads. Nothing removes them, and a person may.
- **The VM of an entry with no `remote` mounts the project.** Such an entry is a machine lusid runs on, where a plan reads the project where it stands. Its dev VM mounts the project's directory at the path it has on this machine, read-only, by virtiofs. The dev VM of an entry with a `remote` mounts nothing.
  - A run in the VM reads the project there, and is staged no copy of it: a parse, a preview and an apply, from the command line and from [`lusid mcp`](#mcp). Its worker is told the mount as the project's directory. So the run reads what a run on this machine reads, a symlink of the project as it is, and an edit made while the run goes on is read by it. lusid still stages its own files in [the run's directory](#what-a-run-in-a-dev-vm-or-over-ssh-is-staged): the worker beside it, the secrets re-encrypted for the VM's key, and an approved change set. The operator's identity enters no guest.
  - A `linked` file or directory there is a link into the mount, at the path its source has on this machine. It holds once the run has ended, a second run finds it as wanted, and an edit of the source on this machine shows through it with no run between.
  - A program in the VM that writes through such a link fails, the mount being read-only, where on the machine itself it writes: an editor that saves a lock file into a linked directory, say.
  - The mount holds the project and nothing else of this machine. The guest follows a symlink of the project in its own disk, so a plan file or a source that such a link leads to outside the project is not there. A run whose plan reads one is refused before the VM is booted: the error names the file by its place in the project and where it leads, lusid exits `1`, and nothing is on stdout. [`plan_rehearse`](#plan_rehearse) ends the same way, with a tool error. Keep the file in the project. A symlink inside a source directory is not followed for this: the directory is copied with the link as it is, or linked whole, and a link in it that leads outside the project leads nowhere in the VM.
  - The mount is read-only on this machine's side: the program that serves it, `virtiofsd`, refuses every write, so a root in the guest that mounts it again as writable still writes nothing. A write there fails with `Read-only file system`.
  - The guest reads every file of the project, as the user who started the VM reads it: the plans, `lusid.toml`, and the sealed files of the secrets directory where that lies in the project, which the guest cannot open. So the identity lusid would read, `--identity` or `~/.ssh/id_ed25519`, must lie outside the project. Where it lies inside, every command that reaches such a VM is refused by name before a VM is made, started or reached, `runs` and `ssh` among them, and lusid exits `1`.
  - The files of the user who started the VM are the VM login's there, and that user's group is the login's. A file of another group is `nogroup`'s there in a Debian guest, and `nobody`'s in an Arch one. A login whose primary group the image held already, as `users`, owns the files and reads their group as the number `1000`.
  - An edit on this machine is read in the VM at once, a file an editor saved by a rename among it. Nothing tells the guest of a change, so a program there that watches a file sees none.
  - A program in the VM that maps a file of the mount as shared fails with `No such device`. A private mapping reads, as a plain read does.
  - The directories above the mount are the login's where the path lies under the login's home, and root's elsewhere. A path that holds files in the VM already, as the login's home or `/`, is not mounted over, and the boot fails by its name.
  - The mount is made at each command that reaches the VM, where it is not there. A guest that was started again inside the VM has lost it until the next one.
  - What a VM mounts is fixed when the VM is started, and nothing of it is on the VM's disk. A VM that is stopped is started with what its entry asks now: with the mount where it had none, as a VM an earlier lusid made or one whose entry lost its `remote`, and with none where its entry gained a `remote`. A VM that runs with another mount than its entry asks, or with none, or with one where none is asked, is refused before it is reached: the error names the VM and both directories and gives the `kill` that stops it, and the next `--dev` starts it with what is asked, its disk kept. So no run of an entry with a `remote` is in a VM that mounts the project.
  - `virtiofsd` is started before QEMU and ends with it: a QEMU that is killed, and a guest that powers off, take it along. A VM that runs with its `virtiofsd` gone is refused, since a read of the mount would hang there: the error gives the `kill` that stops the VM, and the next `--dev` starts it again with its disk kept.
  - A Debian guest and an Arch guest mount it alike.
- **A dev VM is one project's.** lusid keeps a VM under the machine's id and eight hex digits of a digest of the project's directory, as `my-server-1a2b3c4d`, in `vm/instances/` under its data directory (`$XDG_DATA_HOME/lusid`, or `~/.local/share/lusid`). So two projects with one machine id each have a VM, each with its own disk, its own mount and its own managed set, and so do two checkouts of one project. A project whose directory is moved makes its VM again, and the VM of before stays where it was. No command of lusid lists, stops or removes a VM.
  - A VM that an earlier lusid made is kept under the machine's id alone. It is found: the first `--dev` of a project with that machine id moves it to its new name, with its disk, where it mounts that project or nothing. One that mounts another project is that project's, and is left for it. One that runs is refused before it is reached: the error names the VM and gives the `kill` that stops it, and the next `--dev` moves it and starts it, its disk kept. The `kill` ends a run that is in flight in the VM, and nothing of this lusid reads or cancels a run there before it.
- **What it needs on this machine** is in [the installation guide](../installation.md#for-dev-vms-local-qemu): the QEMU of the machine's `arch`, `qemu-img` and `mkisofs`. One that is not on the `PATH` is refused by its name, before a VM is made, and lusid exits `1`. An entry with no `remote` needs `virtiofsd` too, which is looked for on the `PATH`, then at `/usr/libexec/virtiofsd` and `/usr/lib/virtiofsd`, and refused the same way.
- **A QEMU that ends before the VM is up** ends the run, and lusid exits `1`. One that ends as it starts, before it detaches, gives what it wrote: a VM with [`graphics`](./lusid-toml.md#vm) on, its default, opens a window, so with no display QEMU ends at once with `gtk initialization failed`, and an entry for a session with no display sets `vm = { graphics = false }`. A VM is started with KVM, so a QEMU that cannot use `/dev/kvm` ends so too, with `failed to initialize kvm` and why. One that ends later, before the VM answers on SSH, has written its words to `/dev/null` by then: the error says that it ended, and that lusid's log under `--log debug` holds the command QEMU was started with.

A change set is of the machine its preview probed. Hand `apply --dev` the stream of a `preview --dev`, and `apply` that of a `preview`.

### `--root <dir>`

A build of lusid for macOS or for Windows [refuses it](#a-build-that-holds-the-local-mode-alone).

```sh
sudo lusid --config ./lusid.toml preview my-server --root /mnt/image
sudo lusid --config ./lusid.toml apply my-server --root /mnt/image --yes
```

With `--root` the run goes inside the root at `<dir>`, in place of the machine. A root is a directory that holds a root file system no machine is booted from, such as the mounted root of an image. lusid is handed the directory: opening the image and closing it again are yours.

The flag names a way in, as `--dev` does. So the entry's `remote` and its `hostname` are not read, and an entry of any Linux machine is built alike. A macOS or a Windows entry is [refused by name](#preview-machine-and-apply-machine): lusid builds no root of either. The entry gives the plan and what the plan reads as its [`system`](./system.md). `--root` is refused beside `--dev`.

- **What it takes.** Root's privileges, which lusid does not raise: run lusid as root, as under `sudo`, or as root in a user namespace, as under `unshare --user --map-root-user --map-auto` with `XDG_STATE_HOME` set. A lusid that is not root refuses before it stages anything, and exits `1`:

  ```
  entering the root /mnt/image takes root's privileges, and lusid runs as the user id 1000: nothing was staged. Run lusid as root, as under `sudo`, or as root in a user namespace, as under `unshare --user --map-root-user --map-auto`, with XDG_STATE_HOME set to a directory of yours, where the build's record is kept
  ```

  Root in a user namespace is root over your own files alone: what the plan makes as root is yours on the disk, and a file that is root's on the disk is nobody's inside. So it suits a root you made as yourself, as a test's scratch root is. The mounted root of an image, whose files are root's, takes real root. Such a root cannot write `/var/lib/lusid`, where root keeps [a build's record](#the-record-of-a-build), so it sets `XDG_STATE_HOME` or is refused by a message that names the variable.

  This machine needs `unshare`, `nsenter`, `mount` and `umount` of util-linux, `sh`, and `cat`, `chmod`, `cp`, `dirname`, `mkdir` and `rm` of coreutils.
- **What the root has to hold.** A root that lacks one of these is refused, or its run ends as the worker starts, by a message that names what is missing:
  - The directories `/run`, `/proc`, `/sys` and `/dev`, each a directory and no link.
  - An `/etc/passwd` that gives the user with the id 0 a home.
  - An `/usr/sbin`, where `policy-rc.d` goes.
  - The libraries the worker is linked against: a C library, glibc, no older than the one the worker was built against, and `libgcc_s`. The message for these is the loader's own.
  - Programs this machine can run: the worker lusid brings is the one built for the entry's `arch`, and nothing emulates another.
  - The OS the entry declares, in its `/etc/os-release`. The worker reads the root's file and not this machine's, and a root of another OS is [refused by name](#preview-machine-and-apply-machine) before any probe, with exit `2`.
- **How the worker runs.** As root, with the root as its root directory, in mount, process and host-name spaces of its own. `/proc` is that process space's, `/sys` and `/dev` are this machine's, and `/run` is a file system in memory that the run alone has. The worker is told it is [offline](./resources.md#offline): nothing is started, and a plan that holds what cannot be applied there, a secret among it, ends as a plan error that names the item.
- **Its environment** holds nothing of yours. lusid sets `PATH`, to `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`, and `HOME`, to root's home as the root's own `/etc/passwd` gives it. The worker adds `SYSTEMD_OFFLINE=1` and `SYSTEMD_IN_CHROOT=1`. lusid also hands the worker its own two directories, by `XDG_STATE_HOME` and `XDG_CACHE_HOME`, and the worker hands neither on to a command of the plan.
- **The plan reads the entry.** Its `system.hostname` and `system.user` are the entry's, never the hostname of the run's host-name space, which is this machine's, and never root.
- **A resolver file** is where the root's `/etc/resolv.conf` reads one, with what this machine's `/etc/resolv.conf` holds. Each link is followed inside the root, never onto this machine. A root whose link leads under `/proc`, `/sys` or `/dev` is refused by name, and so is one whose `/usr/sbin/policy-rc.d` does: those are this machine's own during the run.
  - Where it leads into `/run`, as in Debian's image, the file is written on the run's own `/run`, and is gone with it. The link is as it was.
  - Where it is a file of the root's own, this machine's is bound over it for the run. The root's file is as it was after, to the byte.
  - Where the root has none, an empty file is made to bind over, and taken out after.
- **No package starts a service.** For the run, `/usr/sbin/policy-rc.d` answers 101, which forbids every action `invoke-rc.d` asks about. lusid's is bound over the root's own, which is as it was after. Where the root has none, an empty file is made to bind over, and taken out after.
- **Where lusid stages.** Under `/run/lusid` inside the root, on the run's own `/run`: the worker, the plan directory and what the plan reads of the project outside it, and the change set of an apply held to one. None of it is written to the root's disk. No secret is staged for decrypting: a root holds no host key.
- **The worker's own directories** are under `/run/lusid` too, and never on the root's disk.
  - Its cache, where an item stages a download, as an `apt-repo` item does, is `/run/lusid/cache/lusid`: in memory, and gone with the run.
  - Its state directory, where it keeps the run's record, is `/run/lusid/state/lusid`, which is a directory of this machine's bound in: [The record of a build](#the-record-of-a-build).
- **After a build the root holds what the plan's operations made, and nothing lusid brought.** An apply leaves one thing of lusid's own beside them, the entry's managed set, `/var/lib/lusid/sets/<name>.json`, with the two directories above it: see [Building an image](../guides/building-an-image.md#the-set-stays-in-the-image). A preview leaves nothing of lusid's in the root. What its probes do is the plan's: a `command` item's `is_installed` runs there. What lusid takes out is this list, and nothing else:
  - The worker, the plan, the `policy-rc.d` and the resolver file of lusid's, every mount, and every process: the run's spaces end with it, and every process started inside them ends there, one that a package's script left behind included. lusid takes out an empty file it made through the `/proc` it mounts for itself outside the root, once it has ended every process the run left, and only where that `/proc` is the one it mounted and the mounts on and under it are as they were before the run: a run reaches that `/proc`, and a mount there may lead lusid onto this machine.
  - `/etc/machine-id`, `/var/lib/systemd/random-seed` and `/var/lib/systemd/credential.secret`, where a script of the run made one: each has to differ on every machine made from the root. One the root held before the run stays, whatever the run did to it, and is yours. Before it takes one out, lusid ends every process the run left. One the run made is taken out only where that `/proc` is as the line above says, no directory on the way to it is a link, and the mounts on the way to any of the three are as they were before the run: a link or a mount on the way may lead out of the root, and one on that `/proc` may hide a process the run left. A mount the run left anywhere else, the root's own `/proc` included, does not stop it. Where lusid leaves one, it says which place, as an error in its log, and the run exits as it ended.

  The run's record with its `begin.lock`, and the worker's cache with each directory made to hold it, need no taking out: neither is ever in the root.

  What an operation of the plan left stays, as on a live machine: apt's lists and archives, and lines in the logs. [Building an image](../guides/building-an-image.md) says what you seal before you close an image.
- **The run is lusid's.** The worker is not told to carry on. A lusid that is ended takes the run's spaces with it, and so the worker, where it stands: Ctrl-C ends a build, and so does a terminal that closes. What lusid made in the root to bind over is taken out then too, and each of the three files the run made, unless what holds the run's spaces is itself killed, as by `SIGKILL` to lusid's process group, or an operation of the plan unmounted what it reaches them through, or left a mount on or under the `/proc` lusid mounts for itself, or left a process lusid could not end: an empty `/usr/sbin/policy-rc.d` or resolver file may then be left, and one of the three files. The record is on this machine however the build ended. In the TUI the footer of a run in flight says so: `q quit, which ends the run`.
- **What an ended build exits with.** Never `6`: no run is left. A TUI that is left while the run is in flight exits `1`, and says `the terminal UI was left before the run had ended`. A signal that ends lusid ends it as the system does, which a shell reads as `128 + n`. A build that runs to its end exits as [any run](#exit-codes).
- **A root is run as root, and is no sandbox.** lusid's own steps follow every link inside the root, so nothing lusid stages, mounts or takes out lands on this machine. What the plan's operations and the root's own programs do, they do as root with this machine's `/dev` and `/sys` in reach, and a link in the root that leads under `/proc`, `/sys` or `/dev` leads a write of theirs onto this machine. Enter a root you would run a program from as root. An operation there reaches this machine's records of the entry's builds too, at `/run/lusid/state`. Nothing follows a run in a root: [`runs`](#runs-machine) takes no `--root`, and no [MCP tool](#mcp) builds into one.
- **A change set** is of the root its preview probed. Hand `apply --root` the stream of a `preview --root` of the same root.
- **A build runs to its end.** A build into a root is a rehearsal of an image, and no run in a dev VM: [`plan_rehearse`](#plan_rehearse) and `--dev` rehearse a machine there, and build into no root. Held to a change set, it does not stop at [a change the preview could not know](#a-change-the-preview-could-not-know): where an apply to a live machine would ask, and end as one that needs approval, a build applies the change and the handlers it fires, asks nobody, and goes on. It never exits `4`.
  - The run says that it applies the change with no approval, and why, before the epoch's first operation. The plain log has a line for the epoch, and the stream the event `UnknownsAppliedOffline`, which names each such atom and each handler it fires:

    ```
    [unapproved] resource 4: applies with no approval, since the machine is not booted: 1 change(s) the preview could not know, of command:check, and the `on_change` of check
    ```

  - Nothing else of the change set is loosened. A change it does not hold that is no unknown still stops the build as [not as approved](#--change-set-file), with exit `3`.
  - A build held to a change set makes the [removals](#what-the-description-stopped-naming) its change set holds, as any such apply does, and a build under `--yes` makes each the root's set gives.
- **Who may build.** An agent runs a build from a shell with no yes of the operator's: `--yes` beside `--root` approves a rehearsal, and what it changes is the root you handed it. Releasing an image made from a root is the operator's to say yes to. No [MCP tool](#mcp) builds into a root.

### Over SSH

An entry with a `remote = { host = "..." }` block is reached over SSH. When the SSH `user` isn't root, lusid wraps the remote `lusid-apply` invocation in `sudo -n`. The user must have passwordless sudo configured.

Host-key verification is trust-on-first-use against `~/.ssh/known_hosts`. See [apply modes](../guides/apply-modes.md#host-key-verification).

#### A strict box

An entry whose `remote` says [`strict = true`](./lusid-toml.md#remote) is a strict box: its sshd allows the key one command, the box's own `lusid-apply --session`, and starts it whatever is asked. [The guide](../guides/listed-machine.md#a-strict-box) has how a box is made one.

- **Every command goes through that one command.** `preview`, `apply`, `runs`, its `--cancel`, and each [MCP tool](#mcp) that reaches the machine open a session of it, and nothing else is started. No tool is refused there.
- **Nothing is staged.** lusid uploads no worker and no file, makes no directory and runs nothing under `sudo`. The run's files go to the box's worker on its stdin: what a run over SSH [is staged](#what-a-run-in-a-dev-vm-or-over-ssh-is-staged), re-encrypted secrets and the change set among them. The worker keeps them in memory, under `/run/lusid`, and removes them at the run's end. So a `linked` item is refused, as in any staged copy, and a project larger than the box's `/run` is not applied.
- **The versions must match.** The box's worker says its version of the stream first. Where it is not this lusid's, lusid sends nothing, exits `1` and names both:

  ```
  the worker of the strict box "web" speaks version 65 of the stream, and this lusid speaks version 66: a strict box takes a sender of its own worker's version alone, so lusid sent it nothing and nothing was changed. Reach it with a lusid of version 65, or make the box again from an image whose worker is of version 66
  ```

- **A box that is not strict is refused by name**, where its entry says it is: it did not answer with a worker's version. lusid sent it nothing, exits `1`, and gives how the command ended and what the box said.
- **A strict box whose entry does not say so is refused too.** lusid's first command there is answered by the box's worker, which finds no session and refuses. lusid exits `1`, says the box is strict, and says to add `strict = true`. Nothing was staged.
- **`lusid ssh` opens no shell on it**, and exits `1` before any connection.
- **`--dev` and `--root` are as for any entry with a `remote`.**

## `runs <machine>`

List the runs a machine keeps a record of, or follow one of them to its end.

```sh
lusid --config ./lusid.toml runs my-server
lusid --config ./lusid.toml runs my-server 20261206-023643-123-apply
lusid --config ./lusid.toml runs my-server 20261206-023643-123-apply --json --from 7
lusid --config ./lusid.toml runs my-server 20261206-023643-123-apply --cancel
```

The machine is reached as its entry says, as for [`preview` and `apply`](#preview-machine-and-apply-machine), and with `--dev` the records are those of its dev VM, which is made, booted and left running as under [`--dev`](#--dev). Reaching it stages lusid's worker there and nothing else: no plan and no secrets. The worker reads [the records](#the-record-of-a-run) of the user it runs as, and runs no plan. A read is no run: it keeps no record of its own, and it takes nothing from a run in flight on the machine.

With no run named, every run a record is kept of is listed on stdout, newest first:

```
╭─────────────────────────────┬─────────┬─────────────────┬───────────┬──────────────────────────┬────────────────────────────╮
│ run                         ┆ kind    ┆ plan            ┆ selection ┆ began                    ┆ ended                      │
╞═════════════════════════════╪═════════╪═════════════════╪═══════════╪══════════════════════════╪════════════════════════════╡
│ 20261206-024105-007-preview ┆ preview ┆ plans/web.lusid ┆ web/nginx ┆ 2026-12-06T02:41:05.007Z ┆ failed (selection)         │
├╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌┼╌╌╌╌╌╌╌╌╌┼╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌┼╌╌╌╌╌╌╌╌╌╌╌┼╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌┼╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌┤
│ 20261206-023643-123-apply   ┆ apply   ┆ plans/web.lusid ┆ -         ┆ 2026-12-06T02:36:43.123Z ┆ succeeded: changes applied │
╰─────────────────────────────┴─────────┴─────────────────┴───────────┴──────────────────────────┴────────────────────────────╯
```

| Column | What |
| --- | --- |
| `run` | The run's name, which `runs <machine> <run>` takes. |
| `kind` | `apply`, `preview` or `parse`. |
| `plan` | The plan file the run was given, by its name. |
| `selection` | The names its `--select` gave, and `-` for the whole plan. |
| `began` | When the run began, in UTC. |
| `ended` | How the run ended, in the words the plain log ends a run with. |

What `ended` holds:

| It reads | The run |
| --- | --- |
| `succeeded` | A preview or a parse that succeeded. |
| `succeeded: changes applied`, `succeeded: no changes` | An apply that succeeded, and whether it changed anything. |
| `failed (<kind>)` | Failed, with the kind of its error, as `failed (plan)`. |
| `aborted at epoch <n>` | Was told no at an ask, or was [canceled](#canceling-a-run). |
| `needs approval at epoch <n>` | Asked, and nobody was there to answer: at once, for an ask about a change, and after ten minutes for [the password `sudo` wants](#a-step-that-needs-root). |
| `in flight` | Is still going: its record holds no final event, and its worker still holds the record. |
| `did not end` | Has no final event in its record, and no worker holds it: the worker was killed, its machine went down while it ran, or it could not write the record to the end. Nothing more will be written to it. A run that ended keeps its final event through a machine that goes down after it ended: the record is synced to the disk once that event is written. |
| `unread: <why>` | Has a record this lusid cannot read, as one another version of lusid wrote. |

Under `--json` the listing is one JSON object on one line:

```json
{"runs":[{"run":"20261206-023643-123-apply","began":"2026-12-06T02:36:43.123Z","started":{"run":"20261206-023643-123-apply","kind":"Apply","plan":"plans/web.lusid","selection":[],"change_set":null},"ended":{"at":"2026-12-06T02:36:44.902Z","ending":{"Succeeded":{"had_changes":true}}},"in_flight":false,"unread":null}]}
```

- `runs` holds one object for each record, newest first.
- `run` is the run's name. Its last word is what the run is.
- `began` is when the record's first line was written.
- `started` is what the run said of itself as it began: the payload of the `RunStarted` event of [its stream](#--json), with its `kind`, its `plan`, its `selection` and its `change_set`.
- `ended` is `null` for a run that has not ended. Else its `at` is when the final event was written, and its `ending` is that event's payload, as the stream holds it: `Succeeded`, `Failed` with the error, `Aborted` or `NeedsApproval`.
- `in_flight` is `true` for a run that has not ended and whose worker still holds its record. A run with no `ended` that is not in flight did not end: its worker was killed, its machine went down while it ran, or it could not write the record to the end.
- `unread` is `null` for a record that reads. Else it says why the record does not, and `began`, `started` and `ended` are `null`.
- A record that holds no first line, or no second, has `null` for what that line would say.

With a run named, that run is shown from its record, as its live run was shown, in the mode [Output](#output) gives: [the TUI](#a-run-on-a-terminal) on a terminal, else the plain log on stderr, or under `--json` the lines of the record on stdout, byte for byte as the run wrote them.

- **A run in flight is followed.** What its record holds is shown, then each event as the run writes it, up to the final event. A run that is over is shown whole, at once. So one command shows a run whenever it is asked.
- **Following changes nothing.** The run is its worker's, and a follower only reads its record. Any number may follow one run at once, and each may leave and come back. Leaving is ending the command, as with Ctrl-C, or with `q` in the TUI.
- **It exits as the run ended**, with the code the run's worker exited with, which is what the run's own `apply` or `preview` gives where it stays to the end: see [Exit codes](#exit-codes). One run parts from that: a run that succeeded whose final event was written and then could not be synced to the disk exited `2`, and this exits `0`, by its record. After the line of a run that did not succeed, lusid's log says why it exits as it does.
- **A follower that leaves says which run it stopped following, and exits `6`.** lusid exits as the run ended only once it has shown how the run ended: the plain log's last line is printed, under `--json` the final event is passed on, or the TUI has read the final event. Where it stops watching before that, with the record still there to read, it prints one line on stderr and exits `6`, the code of a lusid that [left a run it started](#a-run-goes-on-without-lusid), which no run ends with:

  ```
  stopped following the run 20261206-023643-123-apply of my-laptop (lusid was ended by SIGINT): how the run ended was not read here. `lusid runs my-laptop 20261206-023643-123-apply` follows it.
  ```

  - What stops the watching: a signal that ends lusid, `SIGINT`, `SIGHUP` or `SIGTERM`, as Ctrl-C sends; the TUI being left, with `q` or Ctrl-C; the program that reads its `--json` or its plain log going away; an SSH session to the run's machine that is lost; and the worker that reads the record for lusid ending with no word of its own, as one a signal ended. The command the line holds reads the run's end after each.
  - The line is one of lusid's log, with the log's time and level before it, and holds `--dev` for a run in a dev VM. It says nothing of whether the run is in flight, which a follower does not know: [the listing](#runs-machine) says that. Where stderr has gone too, as for a plain log whose reader went away, the code alone says it.
  - A refusal is no leaving. It keeps its code and its words, since coming back gets the same refusal: a run with no record, a record this lusid cannot read, a `--from` past a run's end. So does a command that never comes to follow, as one whose machine cannot be reached.
  - Once lusid has shown how the run ended, it exits as the run ended, whatever comes after.
  - On this machine a follower that leaves ends the worker that read the record for it, and waits for it to end. A follower that is killed outright ends nothing, and that worker ends by itself once nobody reads what it writes: at once on this machine, but on Windows at the run's next line or its end, and over SSH once the server has closed the session, which it has not while a connection has only gone quiet. Such a worker holds nothing of the run.
- **A run that did not end.** Its record holds no final event, and no worker holds it. It is shown as far as the last whole line of its record. The plain log then says `run did not end: its record holds no final event`, with a `[left owed]` line after it where the run left a handler owed, and under `--json` the last line is no final event. lusid exits `1`, and its error says the run did not end.
- **`--from <seq>`, under `--json`.** Start at the line whose sequence number is `<seq>`, for a reader that has the lines before it. Every line from that one on is written, none missing and none twice. The stream's first line, the version, is written ahead of it, so stdout opens with line `0` and goes on at `<seq>`: check the version before you read on, as [under `--json`](#--json). `--from 0` and `--from 1` are the stream from its start.
  - A run in flight that has not written line `<seq>` yet is waited on.
  - A `<seq>` past the final event of a run that has ended is refused, with exit code `2`: the error names the line the run ended at. Where the run was in flight as the command began, and ended before it reached `<seq>`, stdout holds the version line and nothing else.
  - The plain log takes no `--from`: it is made of the stream from its start.
- The plain log ends with the line the live run's ended with.
- A run is named as the listing names it. A text that is no run's name, as one that holds a `/`, is refused before any machine is reached, with exit code `2`.
- A run the machine keeps no record of is refused by its name, with exit code `1`: none was kept under it, or a later run of its kind dropped it.
- A follower reads the record of a run in flight ten times a second, so a line is shown a moment after the run wrote it.

A listing exits `0` once it is printed, whatever became of the runs it lists. It is the same table on a terminal: no TUI is drawn for it.

### A run on a terminal

On a terminal, with neither `--no-tui` nor `--json`, `runs <machine> <run>` draws the TUI over the run, the screen its own `apply` or `preview` drew. The screen is made of the record alone, so a run that has ended is shown as its live screen was when it ended, and a run in flight is shown as far as it has come and then followed.

- **A run that has ended** has how it ended in the header, as a live run's screen does, and then when: `ended 2026-12-06T02:36:44Z`, the time its final event was written, in UTC. The footer offers `q quit`, and the key that cancels is offered no more.
- **A run in flight** has `q leave, the run goes on` in the footer. `q` and Ctrl-C leave it and cancel nothing: lusid says which run it stopped following, and exits `6`.
- **An ask that stands is answered there**, as on the run's own screen: Enter or `y` is a yes, and Esc is a no, which ends the run as aborted. Where the run asks for [the password `sudo` wants](#a-step-that-needs-root), the box comes up there as on the run's own screen. An ask stands only while a front end that answers is attached, so a run whose last one left at an ask about a change has ended as one that needs approval by the time this screen comes to it. The ask for [the password `sudo` wants](#a-step-that-needs-root) is the one that stands with nobody there, for ten minutes: this screen shows its box, and answers it.
- **`x` cancels the run, once it has asked.** The key is offered while the run is in flight. Pressing it sends nothing: the footer asks `Tell this run to stop?`, and the pane above the pages says what a cancel leaves behind. Enter or `y` there sends the cancel `--cancel` sends, and Esc sends none. `q` at that ask leaves and sends none.
  - What the pane says: what the run has out runs to its end, it starts nothing more, and it ends as aborted. What it changed stays changed. A handler that a change already made would have fired may be left owed: the next apply fires it.
  - While the cancel is on its way the footer reads `sending the cancel`, and once it is written `told to stop, and stops once what it has out has ended`. The key is offered no more: [a second cancel would change nothing](#canceling-a-run). The screen follows the run to its final event.
  - Once the run has taken the cancel, the header reads `stopping: told to stop by a cancel`, until the run ends.
  - A cancel that could not be sent says why in that pane, as for a run that ended meanwhile, and the key is offered again.
  - A yes is kept by a screen that is left before the cancel is written: lusid gives the terminal back and waits for it. A Ctrl-C meanwhile waits for it too, and then leaves. Where it then fails, lusid says so on stderr.
- **A run that did not end** reads `run did not end: its record holds no final event` in the header, and lusid exits `1` as with the plain log.
- **A run that leaves a handler owed** has a pane `left owed` below the one of a stop, once the run is over: it ended, or it did not end. The pane names each item whose `on_change` the run leaves owed, by its path, as the plain log's `[left owed]` line does, and a screen too short for them all counts the rest. The screen of a live run that ended so has it too.
- **A run whose set names another plan file**, or holds what the description stopped naming, or whose machine has no set yet, has a pane `set` above the pages, from before its first probe on: the plain log's `[set]` lines, in their words. Where the things an apply removes do not all fit the pane, it names as many as it has rows for, and its last row counts the rest.
- **A run the machine keeps no record of** leaves no screen up: the refusal is printed as with no terminal.
- **A run that was told to stop by anyone** says so on every screen of it, since the run's record does: the header reads `stopping: told to stop by a cancel`, or `by a signal to its worker`, the footer reads `told to stop, and stops once what it has out has ended`, and `x` is offered no more. An ask to cancel that stands then goes.
- `runs <machine> <run> --cancel` tells the run to stop before the screen is drawn. Its line that the run was told is on stderr, so it shows once the screen is left.

### Canceling a run

`runs <machine> <run> --cancel` tells a run in flight to stop, and then follows it to its end, as the command does without the flag. It is the way a person stops a run from another terminal, or a run lusid has left. On the `apply` or the `preview` that started the run, [Ctrl-C does the same](#a-run-goes-on-without-lusid). On this machine a Ctrl-C while the cancel is on its way ends lusid and not the worker that writes it, so the run is told all the same.

```
told the run 20261206-023643-123-apply to stop: it starts nothing more once what it has out has ended
...
run aborted at epoch 2, before its operation 3.1: it was canceled
```

- **Nothing is cut in the middle.** The run takes the cancel wherever it stands. The probes or the operation it has out run to their own end, and the run starts nothing more: no later operation of the epoch, and no later epoch. An operation that is cut may leave a machine worse than either of its ends, as a package manager stopped half way does.
- **So a cancel waits for what is out.** A command that never ends holds the cancel with it. End that command on the machine, which fails its operation and the run, or kill the worker outright, which leaves a record with no final event.
- **It ends as aborted**, and the command exits `130`. The final event says where the run stood and what stopped it: before an epoch's probes, at its ask, or before one of its operations, which the final event's line names by its place in the stream. Every operation the record says started has its end there too.
- **What it changed stays changed.** Epochs applied before it stay applied, and so do the operations of the epoch that ran. Applying again carries on from there.
- **A handler it never fired is named as owed.** Where the run stopped between a change and the `on_change` that change fires, the plain log's last line of the run says so, the TUI has a pane for it, `run_events` names it in its `ended` and the cancel tools in their `owed`, and [the record](#the-record-of-a-run) holds it.
- **Applying again fires it**, whatever approves the apply: `apply <machine>` on a terminal, `--yes`, `--step` and `--change-set`, and the MCP tools `change_set_apply` and `plan_rehearse`, which applies in the dev VM and so fires what a run there left owed. It holds for every stop between a change and its handler: a cancel, a failed operation, an ask nobody answered and a killed worker.
  - The apply reads what is owed from the record of the apply before it, on that machine, as the worker's user. The handlers it fires are the ones the plan gives the item now, and they fire where a change would fire them, behind the same approval: `--yes` approves them, and under `--step` the epoch's prompt shows each as `left owed by the run <run>` and asks, though nothing in the epoch changes.
  - Such a run [exits `0`](#exit-codes) as one that had changes. Its [plain log](#output) has a `[carried in]` line and a `[settled]` line for the handler.
  - A no at that prompt leaves the handler owed, and so does a handler that fails again.
  - An item the plan no longer gives an `on_change`, or no longer holds, is dropped, and the log says so. So taking the `on_change` out of the plan forgives what is owed.
  - A run whose [selection](#selecting-a-part-of-a-plan) leaves the item out, and a run of another plan file, carry it on as it is.
  - `--change-set <file>` and the MCP tool `change_set_apply` apply a change set. A [preview](#preview) reads what is owed and its change set holds each such handler as owed, so an apply of that change set fires it. An owed handler the change set does not hold as owed stays owed, and the apply goes on.
  - `apply <machine>` on a terminal with none of the three flags applies its preview's change set. A preview that finds an owed handler has something to do though no atom would change: its screen shows the handler as `left owed by the run <run>` and asks, and a yes fires it.
  - What is owed is kept per machine and per user of the worker, and a `--local` run's is this user's. An apply after lusid was upgraded to another version of the stream cannot read the record before it: it says so, with a `[not read]` line, and what that record left owed is forgotten.
  - [A build](#the-record-of-a-build) fires nothing a build before it left owed.
- **The run says that it was told, as it is told.** Its record holds one event for it, `RunToldToStop`, written while what the run has out still runs. The plain log has a `[told to stop]` line for it, the TUI's header reads `stopping`, and `run_events` has an entry.
- **A run that ends first ends as it would have.** A cancel that comes after the run's last operation has started changes nothing, and the command shows that ending and exits by it. The `[told to stop]` line above another ending than aborted is how to read that the cancel came too late.
- **At an ask** the cancel ends a run whose front end is there and never answers, which nothing else does.
- **Nobody is asked.** Whoever runs lusid can already apply to the machine. On the machine, who may cancel a run is who may answer it: the user the run is as, and root. Over SSH the worker that writes the cancel is started under `sudo`, as every worker there is. On Windows it is the account the run is as, and no other.
- **A run that is over is refused by its name**, with exit code `1`, and nothing changes: it ended, its worker was killed, or its machine went down while it ran. So is a run the machine keeps no record of.
- **A preview takes a cancel too**, and then sends no change set. A run that only parses takes none: it is over in a moment.
- `--cancel` takes a run, and goes with `--json` and `--from`. lusid's line that the run was told to stop is on stderr.
- [On a terminal](#a-run-on-a-terminal) the TUI of `runs <machine> <run>` cancels with `x`, which asks first.
- An agent cancels through [`lusid mcp`](#run_cancel-and-dev_run_cancel): `run_cancel` for a run on a machine, which asks a person, and `dev_run_cancel` for one in a dev VM.

The records are those of the user the worker runs as: root's over SSH, whatever the SSH user, and on this machine those of the user who ran the runs. In the dev VM they are root's where [the worker there is root](#--dev), and else those of the VM's login. One machine reached two ways has two sets.

## `ssh <machine>`

Open an interactive shell on a machine, or with `--dev` in its dev VM. A build of lusid for macOS or for Windows [refuses the command](#a-build-that-holds-the-local-mode-alone).

```sh
lusid --config ./lusid.toml ssh my-server
lusid --config ./lusid.toml ssh my-server --dev
```

The machine is reached as its entry says, as for [`preview` and `apply`](#preview-machine-and-apply-machine):

- An entry with a `remote` is reached [over SSH](#over-ssh). One that says `strict = true` is [a strict box](#a-strict-box), which opens no shell: lusid exits `1` and says so.
- With `--dev` the shell is in the machine's dev VM, for an entry of either kind. The VM is made, booted and left running as under [`--dev`](#--dev). The shell is the VM's login's: the entry's `user` where it has no `remote` and declares one who is not root, and else the user of the cloud image. A VM made with another login is [refused](#--dev) as a run refuses it.
- An entry with no `remote` is this machine, and lusid opens no shell on it: it exits `1`, and the error says to use `--dev` for a shell in the dev VM. One whose `hostname` is not this machine's is refused as `apply` refuses it.

## `preview`

Show what a plan would change on a machine, and change nothing a plan manages. [`preview <machine>`](#preview-machine-and-apply-machine) reaches the machine as its entry says, or its dev VM under `--dev`:

```sh
lusid --config ./lusid.toml preview my-server
lusid --config ./lusid.toml preview my-server --dev
```

A preview reaches its machine as an `apply` of it does, and starts the worker there in its preview mode, `lusid-apply --preview`. The worker probes every atom of every epoch and computes each change, or with [`--select`](#selecting-a-part-of-a-plan) every atom of a part of the plan. It asks about no change and runs no operation, so a preview takes no `--yes` and needs no terminal. One thing it may ask for: where it probes an item with `sudo: true`, or a `pacman-upgrade` item, on a machine whose `sudo` wants a password, [the password](#a-step-that-needs-root). Its last word is the change set: for every atom whether it would change, or that the preview could not know, each `on_change` handler that would fire, and a digest of what it holds. See [Epochs](../concepts/dependencies.md#epochs) for what a preview predicts.

- Reaching the machine writes lusid's own files, as for an apply. With `--dev` it boots the machine's VM where it is not running. Over SSH it stages the plan directory, what the plan reads of the project outside it and the plan's secrets in a directory of the run's own under `/var/lib/lusid/stage/<user>`, and puts the worker at `/var/lib/lusid/lusid-apply`. The run removes its directory at its end. The table under [Tools](#tools) has each way in full.
- A probe reads the machine, with one exception a preview cannot rule out: the probe of a `@resource/command` atom runs the command its plan gives as `is_installed`. And one probe fetches: a [`pacman-upgrade`](./resources.md#what-a-preview-fetches) atom's brings pacman's databases into a directory of lusid's own, under `sudo -A`, removes that directory, and leaves the machine's own databases as they were. The probe of an atom with `sudo: true` runs under `sudo -A`, and on Windows it is an administrator's worker's own read.

For a person on a terminal, a preview draws the terminal UI. Once the change set is in, the screen holds the whole preview:

- **The header** says that a preview ended and what it found, as `preview ended: 2 of 5 atom(s) would change, 1 unknown`. It never reads `complete`, which is what an apply that made a change ends on. After a preview that went on past [a probe that failed](#a-probe-that-fails) it reads `failed (probes)` and the start of the run's message, and the rows show the change set all the same.
- **The pane above the pages** holds the digest, then the counts and that nothing was changed, as `2 of 5 atom(s) would change, 1 unknown, 1 handler(s) would fire, and nothing was changed`. For a preview of a selection it also says what the selection covers, in the words of the plain log's `[selection]` line.
- **Each atom's row in the tree** starts with its answer: `would change: added`, `removed` or `modified`, `would not change`, `unknown` with the keys it waits on, or `probe failed` with the first line of the probe's message. A change that is a prediction is marked `follows a change`, and an atom that was pulled in `pulled in`, as in the plain log. An atom the selection does not cover reads `left out`, from before the first probe on, and one a run of [a side](./lusid-toml.md#side) leaves reads `left to the user's side`, or `the machine's`. The atom's detail shows the change with its diff.
- **The row of each plan item whose handlers would fire** says so, with its operations, as `would fire: Command(echo reloaded)`. The item's detail names the atoms whose change fires them.
- **A handler [left owed](#canceling-a-run)** fires though no atom changes, and the screen says so: its item's row reads `would fire: Command(echo reloaded), left owed by the run <run>`, its detail `Would fire, left owed by the run <run>, for` and the atoms it would run for, and the header counts it, as `preview ended: 0 of 2 atom(s) would change, 1 handler(s) owed`.
- The selection starts at the top of the tree. `n` and `N` step through the changes, and `q` or Ctrl-C ends the UI.

With no terminal, or under `--no-tui`, a preview prints the [plain log](#output) on stderr. The log ends with the change set and the final line, the digest cut short here:

```
[change set] sha256:eba06f56...: 2 of 2 atom(s) would change, 1 handler(s) would fire
[would change] directory:/srv/www DirectoryPresent(/srv/www): added: Directory::Create(path = /srv/www)
[would change] file:/srv/www/motd FileSourced(/home/me/infra/motd -> /srv/www/motd): added, follows a change: File::Write(path = /srv/www/motd, source = Path(/home/me/infra/motd))
[would fire] motd: Command(echo reloaded), on a change of file:/srv/www/motd FileSourced(/home/me/infra/motd -> /srv/www/motd)
run succeeded: 2 atom(s) would change
```

- The `[change set]` line holds the digest, written `sha256:` and 64 hex digits, then how many of the plan's atoms would change and how many plan items would run their handlers.
- Each atom that would change has a `[would change]` line, in the order of the keys: the atom by its [key](./resources.md#keys) and by what the plan asks of it, the kind of the change, `added`, `removed` or `modified`, and the change.
- An [`apt-upgrade`](./resources.md#resourceapt-upgrade) item has one such line, which names every package that waits for an upgrade, each with the version that is installed and the version an apply would install, as `[would change] apt-upgrade:packages AptUpgrade: modified: AptUpgrade::Upgrade(curl:amd64 8.14.1-1 -> 8.14.1-2)`. The line is never cut: an apply of the change set installs those versions and no other. The terminal UI shows the change in the atom's detail, wrapped, and scrolls to its last package.
- A [`brew-upgrade`](./resources.md#resourcebrew-upgrade) item has one such line too, for the formulae and the casks Homebrew holds on a Mac, each named with its kind, as `[would change] brew-upgrade:packages BrewUpgrade: modified: BrewUpgrade::Upgrade(formula/xz 5.8.4 -> 5.8.5)`.
- A [`pacman-upgrade`](./resources.md#resourcepacman-upgrade) item has one too, for the packages pacman holds on an Arch Linux machine, as `[would change] pacman-upgrade:packages PacmanUpgrade: modified: PacmanUpgrade::Upgrade(app 1.0-1 -> 1.1-1)`.
- A [`winget-upgrade`](./resources.md#resourcewinget-upgrade) item has one too, for the packages winget holds in one scope of a Windows machine, the user's or the machine's, as `[would change] winget-upgrade@user:packages WingetUpgrade(scope = user): modified: WingetUpgrade::Upgrade(scope = user, Microsoft.WindowsTerminal 1.25.3131.0 -> 1.25.3551.0)`.
- An [`apt-refresh`](./resources.md#resourceapt-refresh) item has a `[would change]` line in every preview, `[would change] apt-refresh:lists AptRefresh: modified: AptRefresh::Refresh`: a refresh is a change on every run, and a preview runs none. An upgrade item that requires it is then marked `follows a change`, and names the versions apt's lists hold before the refresh: see [Behind a refresh](./resources.md#behind-a-refresh).
- A [`brew-refresh`](./resources.md#resourcebrew-refresh) item has one in every preview too, under `brew-refresh:homebrew`. Its line names no version: nothing says which version Homebrew itself comes to before the refresh has run.
- `follows a change` marks a prediction: the atom is in a later epoch than an atom that would change, so an apply would probe it again after that change, and may find another answer.
- Each plan item whose handlers would fire has a `[would fire]` line: the item's [path](./plan-syntax.md#paths), its `on_change` operations, and the atoms whose change fires them, each named as on its own line.
- An atom that would not change has no line, unless an apply would leave something of it, see below. Where nothing would change, the `[change set]` line stands alone and the final line reads `run succeeded: nothing would change`.
- A handler that an apply before [left owed](#canceling-a-run) has a `[would fire]` line that says so, with the run that left it and the atoms it would run for, as `[would fire] motd: Command(echo reloaded), left owed by the run 20261206-023643-123-apply, for file:/srv/www/motd ...`. An apply of the change set fires it though no atom of the item changes, and an atom of a later epoch is marked `follows a change`. Where no atom would change the final line reads `run succeeded: no atom would change, 1 handler(s) left owed would fire`. The terminal UI shows it as owed too. A preview of a machine that is not booted reads nothing of what is owed.
- A thing lusid made that the description [stopped naming](#what-the-description-stopped-naming) has a `[would remove]` line, after every other: its key, where the plan last declared it, the kind of the change and the change, as `[would remove] file:/etc/old.conf (web/old): removed: File::Remove(path = /etc/old.conf)`. The preview read what is there, and a thing already gone has no such line. The `[change set]` line then ends `, 1 thing(s) lusid made would be removed`, the final line counts it too, as `run succeeded: no atom would change, 1 thing(s) would be removed`, and every `[would change]` line is marked `follows a change`: an apply removes before it probes anything of the plan.
- A preview says what an apply would leave of an atom, on a `[would leave]` line, after the atom's `[would change]` line or by itself where it would not change. On a machine that is [not booted](./resources.md#offline) an atom that wants what such a machine cannot be given has one, as `[would leave] systemd:nginx.service ...: not started: nothing can start on a machine that is not booted`. On any machine an [upgrade item](./resources.md#resourceapt-upgrade) has one that names each package the upgrade leaves where it is, with the version it stays at and the version that waits, as `[would leave] apt-upgrade:packages ...: not upgraded: lib-shared:all stays at 1.0, where 2.0 waits`. An apply's log says the same on a `[left]` line, which stands in place of `[ok]` where the atom does not change. A `[would fire]` line gives the operations an apply would run, and ends with those that are nothing to do on a machine that is not booted, after `; nothing to do on a machine that is not booted:`. It reads `no operation` where the item has no other.
- An atom that is unknown has an `[unknown]` line, at its key's place among the `[would change]` lines. The `[change set]` line and the final line then count those atoms too:

```
[change set] sha256:2f9a8b69...: 3 of 4 atom(s) would change, 1 unknown, 0 handler(s) would fire
[unknown] command:check Command::Install(is_installed = "/scratch/target/tool", install = Some("touch /scratch/target/installed"), uninstall = None): cannot be answered for until what it requires is applied or probed: waits on file:/scratch/target/tool, file.mode:/scratch/target/tool
run succeeded: 3 atom(s) would change, 1 unknown
```

An atom is unknown where its probe needs something an earlier item of the plan is still to put on the machine, such as the program it runs. Nothing says whether it would change: an apply probes it once what it requires has been applied. [Probes a preview cannot make yet](./resources.md#probes-a-preview-cannot-make-yet) says when each resource's atom can be unknown. The line ends with what the atom waits on, here the two atoms of the program's file: the key of each of the nearest atoms it requires that would change, are unknown themselves or have a probe that failed. An atom that would not change is passed through, and an atom that is named says what it waits on itself.

### `--write-lock`

`preview <machine> --write-lock` writes the machine's [lock](./lock.md#writing-a-lock), in place of a preview of its changes:

```sh
sudo lusid --config ./lusid.toml preview my-server --root /mnt/image --write-lock
lusid --config ./lusid.toml preview my-server --dev --write-lock
lusid --config ./lusid.toml preview my-server --write-lock --yes
```

The worker is started as `lusid-apply --preview --write-lock`. It reads the whole plan, fetches apt's lists on the machine, and reads off it every source of apt's and every package the machine would have, each with its version, its architecture and its SHA-256. It probes no atom, shows no change set and changes nothing a plan manages. Once the run has ended well, lusid writes the lock to the file the entry names as [`lock`](./lusid-toml.md#lock), and says on stderr what it wrote:

```
lock: wrote locks/my-server.lock: 322 package(s) of 3 source(s)
lock: the source https://apt.example.com/tools stable is pinned to no instant: its entry on the machine names no instant as its `Snapshot`. Its packages are held by version and SHA-256 all the same, until the source drops a version
```

- **It waits for a yes on a real machine.** With `--root` and with `--dev` it asks nothing. By any other way in it needs `--yes`, or a `y` at the one ask lusid makes on the terminal, before anything is started. `--yes` on a `preview` needs `--write-lock`: a preview asks about nothing else.
- **With no `--yes` and no terminal it is refused**, with exit `1`, and a no at the ask exits `130`. In each case no worker was started and nothing was fetched.
- **An entry that names no `lock` is refused**, by the machine's id, before anything is started.
- **It is held to no lock.** The file need not be there, and a package ahead of the old lock refuses nothing.
- **`--select` is refused beside it.**
- **Under `--json`** stdout is the stream, which holds the lock in its `LockWritten` event, and the `lock:` lines are on stderr.
- **A run that fails writes no file.** A package the plan names that no source of the machine holds fails it, by apt's words, with exit `2`.

The plain log has one line of the event, as `[lock] the machine's lock was read off the machine: 1 source(s) at no instant, 0 package(s) it does not hold`.

### A probe that fails

A preview goes on past a probe that fails. It marks that atom as failed, answers for the rest, and exits `1`, so that a script knows the report is not whole.

- **The atom** has a `[failed]` line at its key's place, with the probe's message, and its answer in the change set is `Failed`, which holds that message under `error`. A secret the run holds is redacted in it, as in every message.
- **An atom that requires it**, directly or through other atoms, is unknown and is not probed: what it requires is not known to be there. Its `[unknown]` line names what it waits on: the failed atom, or the unknown atom between them.
- **Every other atom** is probed and answered as in any preview.
- **The run ends as failed**, after its change set, with the kind `Probes`, which the plain log writes `probes`. The final event holds the key of each atom whose probe failed under `atoms`, and its message names the first eight with their messages.
- **No apply takes that change set.** Nothing says what an apply would do to an atom no probe answered for. The worker refuses a change set that holds a failed probe before any probe, by the atom's key, as failed with the kind `ChangeSet`, and exits `3`. `apply <machine>` [on a terminal](#on-a-terminal) starts no apply after such a preview, and `plan_preview` keeps no such change set for `change_set_apply`.
- **A `sudo` that ran nothing** is such a failed probe: each probe that was made under `sudo: true` is then marked, and the rest of the plan is answered for.

```
[change set] sha256:5be0c1d4...: 1 of 3 atom(s) would change, 1 unknown, 1 with a failed probe, 0 handler(s) would fire
[failed] command:not-found Command::Install(...): command state error: failed to spawn command: no-such-program: No such file or directory (os error 2)
[unknown] directory:/scratch/target/after DirectoryPresent(/scratch/target/after): cannot be answered for until what it requires is applied or probed: waits on command:not-found
run failed (probes): the probe of 1 atom(s) failed, and the preview went on past each: command:not-found: ...
```

An apply is not so: it stops at the first probe or operation that fails, as failed with the kind `Probe` or `Operation`, since each change it makes rests on the ones before it. A removal's probe that fails ends a preview too, before its first epoch: a change set has no answer for a thing the plan stopped naming.

Under [`--json`](#--json) stdout is the worker's stream, and the change set is the event `ChangeSet`, on the line before the final event, unless the preview was [told to stop](#canceling-a-run) as it ended. The last two lines of the stream of another plan's preview, the digest cut short here:

```json
{"seq":15,"at":"2026-12-06T02:36:44.871Z","event":{"ChangeSet":{"digest":"sha256:41c7d09a...","selection":[],"answers":[{"atom":"apt:curl","paths":["tools"],"resource_type":"apt","follows_a_change":false,"pulled_in":false,"answer":{"NoChange":{}}},{"atom":"directory:/srv/www","paths":["www"],"resource_type":"directory","follows_a_change":false,"pulled_in":false,"answer":{"Change":{"kind":"Added","change":{"Directory":{"Create":{"path":"/srv/www"}}}}}}],"handlers":[]}}}
{"seq":16,"at":"2026-12-06T02:36:44.902Z","event":{"RunEnded":{"Succeeded":{"had_changes":false}}}}
```

- `selection` holds the names `--select` gave, each once, the keys before the paths, and is empty for a preview of the whole plan.
- `answers` holds one entry for every atom the preview covers, in the order of the keys: its key under `atom`, the `paths` of the plan items that declare it, its `resource_type`, `follows_a_change`, `pulled_in`, and its `answer`. An `answer` is `NoChange`, a `Change` with its `kind` and the `change` itself, `Unknown`, which holds the keys the atom waits on as `waits_on`, as `{"Unknown":{"waits_on":["apt:podman"]}}`, or `Failed`, which holds the message of [a probe that failed](#a-probe-that-fails) as `error`. `pulled_in` is `true` for an atom that no name of the selection names, which the preview covers because a selected atom requires it.
- `handlers` holds one entry for each plan item whose handlers would fire: its `item`, the `atoms` whose change fires it, and its `operations`. A handler [left owed](#canceling-a-run) has `owed` too, the run that left it, and fires whether or not an atom changes: where none does, its `atoms` are those of its item the preview covers.
- An answer's `left_offline` and a handler's `left_offline` say what an apply would leave on a machine that is [not booted](./resources.md#offline): `null` and `[]` on a machine that is, but for an [upgrade item](./resources.md#resourceapt-upgrade)'s answer, which holds the packages the upgrade leaves where they are, on any machine. [`lusid-apply-stdio`](../../apply-stdio/README.md#the-change-set) has both.
- The final event of a preview that succeeded says `had_changes` is `false`, since the run changed nothing. What would change is in the change set alone.
- A preview that fails sends no change set, unless what failed is [an atom's probe](#a-probe-that-fails): its change set then marks each. A removal's probe that fails ends a preview with none. A preview of [a listed machine](#a-listed-machine) that holds a change off the list sends its change set and then fails.
- [`apply-stdio`](../../apply-stdio/README.md) says what the digest is computed over.

A preview that succeeded exits `0` whether or not it found a change: the change set says which. A preview that went on past a failed probe exits `1`. A preview that fails any other way exits as an apply that fails the same way does, see [Exit codes](#exit-codes).

## Selecting a part of a plan

`--select <name>`, after `apply <machine>` or `preview <machine>`, has the run cover a part of the plan: the atoms the name selects, and every atom those require. It may be given more than once.

```sh
lusid --config ./lusid.toml preview my-laptop --select web/nginx
lusid --config ./lusid.toml apply my-server --select apt:curl --select web
```

A name is a key or a path, written as [`plan_tree`](#tools) and the [event stream](#--json) give them:

| Name | Selects |
| --- | --- |
| A [key](./resources.md#keys), as `apt:curl` | The atom that has the key. |
| An item's [path](./plan-syntax.md#paths), as `web/nginx` | Every atom the item declares. |
| A plan call's path, as `web` | Every atom under the call, at any depth. |

- A name with a `:` in it is read as a key, and any other as a path: a key always holds one, and a path never does.
- A name is a whole key or a whole path. It is no pattern, and there is no way to select by a resource's type or by any other property of an atom.
- A key that holds a space, or anything else the shell reads, needs its quotes: `--select 'file:/srv/my file'`.
- An atom that [two items declare](../concepts/plans.md#two-items-one-thing) is selected by the path of either.

The run covers each selected atom, and every atom a covered atom requires, however far back. What depends on a selected atom is left out, unless a name selects it too. [What a selection covers](../concepts/dependencies.md#what-a-selection-covers) says which edges that follows.

- An atom that is left out is neither probed nor changed. The tree a run sends holds the whole plan, and no event after it names an atom that was left out. The plain log has no line for one. The terminal UI shows it as `left out`, in a preview and in an apply, from before the first probe until the screen is left: it never reads as one that waits.
- An item's `on_change` handlers fire as they do in a run of the whole plan, for the atoms that are covered: when a covered atom of the item changes. The change of an atom that two items declare fires the handlers of each, whichever path selected it.
- The epochs keep their numbers. An epoch whose atoms are all left out has nothing to probe and nothing to apply.
- An apply of a selection is approved as any apply is, see [Approving an apply](#approving-an-apply).
- [`check`](#check) takes no `--select`. The MCP tool [`plan_preview`](#tools) takes the names as `select`.
- A [side](./lusid-toml.md#side) wins over a selection. A run told a side covers what its selection covers of that side, and leaves an atom of the other side though a name names it or a named atom requires it. Its `[selection]` line counts what the names cover, and its `[side]` line after it what the side leaves of that. One thing is refused and not left: a run of the user's side that a name asks for an item that needs root.

A name that selects nothing fails the run before anything is probed. The run ends as failed with the kind `selection`, and lusid exits `2`. The final line names each such name, where several names are given too:

```
run failed (selection): web/ngnix names no atom: no item and no plan call at that path declares one; nothing was probed
```

Under [`--json`](#--json) the final event's error has the kind `Selection`, with each such name under `names`.

A run of a selection says what it covers before its first probe, an apply as a preview does. Its plain log has a `[selection]` line there:

```
scheduled 2 resource epoch(s)
[selection] motd: 1 atom(s) selected and 1 pulled in, of the plan's 6
[probe] directory:/srv/www DirectoryPresent(/srv/www)
```

- The `[selection]` line holds the names, how many atoms they select, how many more were pulled in, and how many atoms the plan has.
- The line is there in a run that fails later too. An apply that is handed the change set of a selection has it, with that change set's names.

A preview of a selection gives the change set of that part, and marks each atom that was pulled in:

```
[change set] sha256:5d1c0e7a...: 2 of 2 atom(s) would change, 0 handler(s) would fire
[would change] directory:/srv/www DirectoryPresent(/srv/www): added, pulled in: Directory::Create(path = /srv/www)
[would change] file:/srv/www/motd FileSourced(/home/me/infra/motd -> /srv/www/motd): added, follows a change: File::Write(path = /srv/www/motd, source = Path(/home/me/infra/motd))
run succeeded: 2 atom(s) would change
```

- The `[change set]` line counts the atoms the preview covers.
- `pulled in` marks an atom that no name selects, which is covered because a selected atom requires it. Such an atom that would not change has a `[pulled in]` line, where an atom of the whole plan that would not change has none.
- Under `--json` the change set holds the names under `selection`, and `pulled_in` on each answer: see [`preview`](#preview).

An apply that is handed that change set covers the same part, with no `--select`:

```sh
lusid --config ./lusid.toml preview my-laptop --select motd --json > preview.jsonl
lusid --config ./lusid.toml apply my-laptop --change-set preview.jsonl
```

- `--select` beside `--change-set` is refused as a command line lusid cannot read, and exits `2`: the change set holds the selection of its own preview.
- The worker works out what the change set's names cover in the plan as it is at the apply. Where that is not exactly the atoms the change set answers for, as when an item gained a `requires` after the preview, the change set is refused before any probe as one of another plan, and lusid exits `3`.

## Approving an apply

No operation of an apply to a machine runs that no approval covers. `apply <machine>` takes an approval in one of four ways:

| Approval | What it approves | What it needs |
| --- | --- | --- |
| [One answer to a preview](#on-a-terminal) | Exactly the change set of a preview the apply runs first and shows whole. A change that preview could not know is asked about on the apply's screen. | The TUI: a terminal, with neither `--no-tui` nor `--json`. None of the three flags below. |
| `--yes` / `-y` | Every epoch, unseen: whatever each epoch is found to hold when the run reaches it, and each handler [the apply before left owed](#canceling-a-run). | Nothing. |
| `--change-set <file>` | Exactly the change set a preview gave: each atom's change and each handler as the preview found them, and nothing else. A change the preview could not know is asked about, and the TUI alone answers. | The file. No terminal and no `--yes`. |
| `--step` | One epoch at a time, with no preview: the changes that epoch's prompt showed, the handlers they fire, and each handler it showed as [left owed](#canceling-a-run). A no ends the run before that epoch's first operation, as aborted. A screen that is left at the prompt ends it there too, as one that needs approval. | The TUI. |

- An apply with no terminal and neither `--yes` nor `--change-set` is refused before any worker starts, and exits `1`: nothing can show a preview or a prompt.
- A build [inside a root](#--root-dir) is the one apply that runs an operation no approval covers: held to a change set, it applies a change its preview could not know, and says so.
- **A removal is approved as a change is.** Where the description stopped naming a file lusid made, an apply removes the file before anything else it does, where it is still what lusid wrote: see [What the description stopped naming](#what-the-description-stopped-naming). `--yes` approves the removal unseen, and `--step` asks about every removal at once, before the first epoch's prompt. With nobody there to answer, the run ends as one that needs approval, with nothing removed.
- **A change set holds each removal.** A preview reads what is at each thing an apply would remove, and its change set holds the removal of each that is there and is still what lusid wrote, under its digest. So an apply held to a change set removes exactly those, with nothing asked: `--change-set <file>`, the MCP tool [`change_set_apply`](#change_set_apply), `lusid apply` [on a terminal](#on-a-terminal) with no flag, and a build into a root that is held to one. Where what it would remove is not what the change set holds, it stops before it removes or changes anything, and exits `3`: the machine's set gives a removal the change set does not hold, or holds another way, or the change set holds one the run would not make, as where the file has gone or was changed since. Preview again, and apply that change set.
- Two of the three flags together are refused as a command line lusid cannot read, and exit `2`. `--yes` beside `--change-set` would approve what the change set does not hold, and `--step` asks where each of the other two asks nothing.
- **An upgrade is held to the versions its run's probe read.** What a person was shown of them before the yes differs by the approval, for an upgrade item, [`apt-upgrade`](./resources.md#resourceapt-upgrade), [`brew-upgrade`](./resources.md#resourcebrew-upgrade), [`pacman-upgrade`](./resources.md#resourcepacman-upgrade) or [`winget-upgrade`](./resources.md#resourcewinget-upgrade):
  - One answer to a preview, and `--change-set <file>`: the change set, which names each package with the version installed and the version to install. The apply probes the item again. Where it finds another upgrade than the change set holds, the run stops before the upgrade, as [not as approved](#--change-set-file), and upgrades nothing. That is so where a newer version has come into the package manager's lists since the preview, or for pacman's item onto pacman's servers, where a package's installed version has moved, where a package waits that the change set does not name, where one it names waits no longer, and where the upgrade would leave another package where it is than the change set names as left. One case goes on: the upgrade's answer was a prediction, made ahead of an earlier change of the run, nothing waits for an upgrade, and the packages left are those the change set names, or none is left. That is a change that was not needed. The stop names each such package, with the versions approved and the versions found. After one answer to a preview the screen then [offers a fresh preview](#after-a-stop), and a yes to that preview approves the new versions. An apply handed `--change-set <file>` offers none: preview again, and hand it that file. An upgrade the preview could not probe has no versions in the change set: the apply asks about it, as about any [change the preview could not know](#a-change-the-preview-could-not-know).
  - `--step`: the versions the epoch's probe read. The epoch's prompt names the changes that fit its pane, so it may not show every package of a long upgrade.
  - `--yes`: no version. It approves whatever the epoch is found to hold, unseen, so nobody was shown the versions it installs.
  - Under each of the three, an upgrade of apt's, of Homebrew's or of pacman's asks its package manager once more just before it runs, and runs nothing where the manager would by then install another version than the run's probe read. apt's is held to more: it runs nothing where apt would add a package the probe did not read, or remove one. Homebrew's runs nothing where a package waits that the change did not name. It may still install a formula that a new version depends on and Homebrew does not hold, which no reading of Homebrew's names: see [`brew-upgrade`](./resources.md#resourcebrew-upgrade). pacman's asks over databases it fetches into a directory of its own just then, and where the answer holds, puts those in place as the machine's own before it upgrades from them. It runs nothing where pacman would install a package the change did not name, one a new version depends on among them, and it replaces no package. The run ends as failed, and its message names the package. Where fewer packages wait by then, it goes on. That is how an upgrade held to a change set stops too where an apt install of the same epoch, or an [`apt-refresh`](./resources.md#resourceapt-refresh) item the upgrade does not require, refreshes apt's lists ahead of it and brings a newer version, and where a [`brew-refresh`](./resources.md#resourcebrew-refresh) item that Homebrew's upgrade does not require does the same: such a run ends as a failed operation and not as `not-as-approved`, so its screen offers no preview.
  - Under each of the three, an upgrade of winget's reads nothing again, since winget itself holds an upgrade to a version it is told: each of its commands is a `winget upgrade` of one package that names the version the run's probe read, and winget installs that version or nothing. So a package that has itself been upgraded by then, to that version or past it, fails its command, by winget's own words, and one whose source has gained a newer version still comes to the version the probe read. Every other package's command is still started. The run ends as failed, and its message names each command that failed, which holds the package and the version: see [`winget-upgrade`](./resources.md#resourcewinget-upgrade).
  - **An upgrade that requires a refresh item** is probed once the refresh has run, so the versions a preview named for it are a prediction, read from the lists as they were. It is held as above: [Behind a refresh](./resources.md#behind-a-refresh) has what each approval then does.

### On a terminal

```sh
lusid --config ./lusid.toml apply my-server
```

With no flag that approves it, an apply on a terminal is two runs, one after the other:

1. A [preview](#preview) of the plan, or of the part [`--select`](#selecting-a-part-of-a-plan) names. The TUI shows it whole, as `preview <machine>` does.
2. Once the preview has ended, the footer asks `Apply this change set?`. Enter or `y` is a yes, and Esc is a no. Nothing is applied before the answer, so the screen can be read for as long as it takes.
3. On a yes, an apply held to that change set, as [`--change-set`](#--change-set-file) holds an apply to one. The TUI shows that run.

- The change set never leaves lusid: the one the screen showed is the one the apply is held to. No file is written for the operator to hand over.
- A no applies nothing, and lusid exits `130`. So does leaving the preview's screen with `q` or Ctrl-C at the ask. Leaving it with `q` while the preview still runs starts no apply either: lusid leaves that run, which [goes on without lusid](#a-run-goes-on-without-lusid), and exits `6`. Ctrl-C while the preview still runs stops the preview, and lusid exits `130` once its screen is left.
- A preview that finds nothing to change, with no atom unknown and no handler that would fire, says so in its footer, asks nothing and starts no apply. Leaving its screen exits `0`. A handler [left owed](#canceling-a-run) is something to change: a preview that finds one alone asks, and a yes fires it.
- A preview that failed is shown as any failed run is, and lusid exits as for that run.
- Each run reaches the machine anew. Between two of them the TUI gives the terminal back for a moment.
- [A change the preview could not know](#a-change-the-preview-could-not-know) is asked about on the apply's screen.
- **A removal is shown with the rest.** Where the preview found a thing an apply removes, the change set's pane names it under the counts, as `file:/etc/old.conf (web/old): would be removed, as lusid made it: removed`, and the yes approves it with the changes. A pane too short for every such thing names as many as it has rows for, and its last row counts the rest, as `and 5 more removal(s) not named here`. The yes approves those too: a taller terminal, or the plain log of [`preview`](#preview) with `--no-tui`, names them all. A terminal of fewer than 15 rows may have no room for the pane's text at all. A removal alone is something to change: the preview asks, and a yes makes it.
- **Where `sudo` wants a password, you type it once** for the two runs, in [the TUI's box](#a-step-that-needs-root).
  - A preview that needs root for a probe asks as it starts, so before you approve anything: a probe under `sudo` cannot run until `sudo` is answered. lusid keeps what you typed, answers the apply's ask with it, and then forgets it. Each run's worker holds it until that run ends, as [A step that needs root](#a-step-that-needs-root) says.
  - A preview that needs root for nothing asks nothing. The box then comes up as the apply starts, after your yes and before the apply's first probe.
  - Where the password that served the preview is wrong for the apply, the box comes up and says so.
  - A fresh preview [after a stop](#after-a-stop) is a new run, and asks again.
- A letter typed into the filter's prompt, opened with `/`, is the filter's, and answers nothing.

#### After a stop

An apply held to a change set stops short of it in three ways, and a fresh preview mends each. So where the apply stops, the two runs are offered again:

1. The apply's screen says why it stopped, in a pane above the pages, and its footer asks `Preview again?`. Enter or `y` is a yes, and Esc is a no.
2. On a yes, a preview of the plan as it is now, on the machine as it is now. Its Tree page shows what differs from the change set that was approved, and nothing else.
3. Once that preview has ended, the footer asks `Apply this change set?`, as before. A yes approves the new change set, whole, and starts an apply held to it.

What the pane says of each stop:

| The stop | The pane |
| --- | --- |
| The worker refused the change set before any probe, as when the plan was edited after the preview. | The worker's reason, whole. It calls the change set `the preview shown before this apply`. |
| An epoch is [not as approved](#--change-set-file). | The epoch, then each difference: the atom, and how it differs from what was approved. A difference of a prediction is marked `a prediction`. An upgrade that is not as approved stands after every other difference, and under it each package has a line of its own: the versions found, then the versions approved. Where they do not all fit the pane, it names as many as fit and counts the rest, differences and packages alike. |
| The run [needs approval](#a-change-the-preview-could-not-know), and nobody was there to answer. | The epoch, then each change the preview could not know. The TUI answers the asks of an apply it shows, so such a run ends this way only once its screen was left. |

- Under a difference of no prediction, the pane says that the machine or the plan has changed since the preview: nothing the run did before it probed that atom can have caused it. It says nothing more of a cause. The worker's message says what else it knows of one, as that an item gained an `on_change`: the header has its first words, and the Stderr page the whole of it.
- An apply handed its change set as `--change-set <file>` shows the same pane where it stops, and offers nothing: lusid has no preview of its own to make again.

What the fresh preview's Tree page shows:

- Each atom the two change sets answer differently for, with what was approved after what the preview finds now: `would not change (approved: would change: added)` for a file an earlier epoch of the stopped run wrote.
- Each atom the approved change set had no answer for, as `not in the approved change set`.
- Each plan item whose handlers would fire for other atoms or with other operations than approved, as `other than approved`, and each whose handlers the approved change set did not hold, as `not approved`.
- The pane with the digest counts the atoms and the items that differ. It names what only the approved change set holds, which the plan may no longer hold: the atoms it alone answers for, and the items whose handlers would fire in it alone.
- `d` shows the whole preview, with the same marks, and `d` again shows what differs alone. The Epochs page shows the whole preview always.
- Two answers are the same where both say no change, both say unknown, or both hold the same change, to the last byte it would write and the last byte it would replace, and both say the same of what an apply would leave: what a machine that is not booted [leaves of a unit](./resources.md#a-unit-offline), and the packages an [upgrade item](./resources.md#resourceapt-upgrade) leaves where they are. Whether an answer is a prediction is not compared, so an atom that is no longer one, and would change as approved, is not listed.

How the flow ends from there:

- A no to `Preview again?`, or leaving that screen with `q` or Ctrl-C, ends lusid as the run ended: `3`, or `4` for a run that needs approval.
- A no to the fresh preview exits `130`. What the stopped apply had applied stays applied.
- A fresh preview that finds nothing to change, and no handler left owed, asks nothing, and leaving its screen exits `0`.
- An apply of the fresh change set that stops is offered a preview again, and so on, for as long as the operator says yes.

### `--change-set <file>`

```sh
lusid --config ./lusid.toml preview my-server --json > preview.jsonl
lusid --config ./lusid.toml apply my-server --change-set preview.jsonl
```

The file holds what a [`preview`](#preview) of the same machine wrote on stdout under `--json`: the worker's stream, whole. lusid reads it as it reads every stream, and takes the change set from its `ChangeSet` event.

- lusid refuses a file it can take no change set from, before any machine is reached, and exits `3`: a file that is no stream, as the bare change set that `lusid-apply --change-set` reads is none, a stream of a version this lusid does not read, one that was cut before its final event, one whose change set was edited, so that its digest is no longer its content's, one that holds no change set, as the stream of a preview that failed does, and one that holds two, as two previews written into one file do. A fresh preview, written to a file of its own, mends each.
- A file that cannot be read is refused too, and exits `1`: no preview mends a path that names nothing.
- lusid hands the worker the change set as a file of its own, where it stages its other files, and starts the worker as `lusid-apply --change-set`. An apply on this machine writes the file into lusid's cache directory, and removes it once the worker has ended. An apply under `--dev` or over SSH puts it in [the directory staged for the run](#what-a-run-in-a-dev-vm-or-over-ssh-is-staged), which the run removes at its end. Where the worker could not be started, the file goes all the same: lusid removes it from its cache, and under `--dev` or over SSH the directory staged for the run is removed at once.
- The run asks nothing about what the change set holds. Its stream holds no `EpochReady` for an epoch that is as approved, and its plain log no `[epoch N ready]` line. The one thing it asks about is a change the preview could not know: see [A change the preview could not know](#a-change-the-preview-could-not-know).
- **It makes the removals the change set holds**, before the first epoch, with nothing asked, and stops before any of them where they are not what it would remove: see [Approving an apply](#approving-an-apply). The preview that wrote the file shows each in a `[would remove]` line.
- Each epoch is probed again. Where it is as the change set holds it, its operations run. Where it is not, the run stops before that epoch's first operation, and the epochs before it stay applied.
- A change set names each file and directory the plan reads by its place in the project, as `files/motd`, and never by where a machine holds the project. So it holds over SSH and in the dev VM of an entry with a `remote`, where the preview and the apply each read a copy of the project of their own.
- The worker refuses a change set of another plan before any probe: one that does not answer for exactly the plan's atoms, or for exactly the atoms [its selection](#selecting-a-part-of-a-plan) covers, or that holds handlers the plan does not declare. The run ends as failed with the kind `change-set`, and lusid exits `3`. The message names the change set by the file the apply was handed, as the command line gave it, and never by the copy lusid staged for the worker, which may be gone by then:

  ```
  run failed (change-set): the change set at preview.jsonl cannot be applied: it is of another plan: <what differs>. Preview again, and apply that change set.
  ```
- [`lusid-apply`](../../lusid-apply/README.md#an-approved-change-set) says in full what a run is held to: what counts as the same change, and what becomes of an atom the preview marked unknown.
- The file holds what a preview's stream holds: the bytes of each file the plan would write, and the bytes it would replace. The content of a secret is in neither, only its length. Nothing in the file is worked out from a secret's bytes, so two secrets of one length are the same there: an apply takes a secret that was sealed again at the same length since the preview as approved ([the secrets guide](../guides/secrets.md#where-plaintext-lives)).

A run that stopped ends as failed with the kind `not-as-approved`, which names no cause, and lusid exits `3`. The final line of the plain log says how each atom differs from what was approved, for the first eight differences, then what can have caused them:

```
run failed (not-as-approved): resource epoch 2 of 2 is not as its change set approved: file:/etc/nginx/nginx.conf would change, where no change was approved (a prediction, made ahead of an earlier change). An earlier change of this run did other than the preview predicted, or the machine or the plan has changed since the preview; lusid cannot tell which. No operation of that epoch was run; epoch 1 has already been applied to the target. Preview again, and apply that change set.
```

- Under [`--json`](#--json) the final event's error has the kind `NotAsApproved`, with the epoch under `resource_epoch`, counted from `0`, and each difference under `differences`: the atom's key, how it differs, and whether the difference is a prediction's. An upgrade's difference is `OtherUpgrade`, and holds every package that is not as approved. A run that stopped at its removals has `resource_epoch` as `0` and each difference as `Removal`, `NoRemoval` or `OtherRemoval`, of the thing's key. [`apply-stdio`](../../apply-stdio/README.md) has the shape.
- `a prediction` marks an atom the preview answered for ahead of an earlier change of the same plan. Where that change did other to the atom than the preview predicted, the run stops as it does for a machine or a plan that changed: lusid cannot tell the two apart, and the message says so. Above, the preview found the file as the plan wants it, and an earlier item's change then wrote over it, so the plan's write is needed where none was approved.
- A predicted change of a file is held to what it leaves, and not to what it replaces, where something the run does before the write can write a file. Where the write leaves the file with the content, the `mode`, the `user` and the `group` that were approved, the run writes it and goes on, whatever bytes it replaces: a package of an earlier epoch may ship the config file a later item writes, which the preview found missing and predicted as `added`. A secret's content is the same where its source and its length are, as in every change. A write that would leave anything else than was approved stops the run, marked `a prediction`.
  - What can write a file before the write: a change of an earlier epoch, an `on_change` that was owed and fires in one, and a removal of anything but a file or an empty directory, as of a package, which deletes each file it shipped. The apply reads the first and the third off its change set, and the second off what it carried in of the handlers its change set holds as owed.
  - A removal of a file or of an empty directory writes no file. A run that removes something marks every answer as a prediction, and where such removals are all the run does before a file's write, that write is held to both sides, as an answer that was no prediction is. So a file of the first epoch that was edited after the preview stops the run, and the edit stays. The difference is listed as another change with no mark, since nothing the run did can have made it, and the message says the machine or the plan has changed.
  - What it costs: where something outside the run writes a file after the preview, at a path the run writes after one of those three, the run overwrites it with no stop, though the preview showed other bytes replaced. That is so of a write in the middle of the run and of an edit made before the apply began. In a run that removes a package, a unit, a container or anything else that is no file and no empty directory, it is so of a file of the first epoch too.
- A predicted change that turns out not to be needed is no stop. The atom is as the plan wants it, nothing is done for it, and the run goes on: a new file whose write already gives it the `mode` the plan wants needs no change of mode. Its item's `on_change` fires for the item's atoms that did change, and not at all where none did.
- Where a difference is of no prediction, nothing the run did before it probed that atom can have caused it, and the message says the machine or the plan has changed since the preview. The run had made no change before the probe, or the difference is the file's write above, after removals of files and of empty directories alone.
- Where an item gained an `on_change` after the preview, its handlers fire for atoms that changed as approved, and the message says the plan was edited.
- **An upgrade that is not as approved names each package.** Where a newer version of `curl` came into apt's lists after the preview, and `jq` came to wait, the line reads:

  ```
  run failed (not-as-approved): resource epoch 1 of 1 is not as its change set approved: apt-upgrade:packages would upgrade other than was approved: curl:amd64 8.14.1-1 -> 8.14.1-3 (approved: 8.14.1-1 -> 8.14.1-2), jq:amd64 1.7 -> 1.8 (not approved). Where a difference is of no prediction, nothing the run did before it probed that atom can have caused it, so the machine or the plan has changed since the preview. No operation of that epoch was run; no earlier epochs ran. Preview again, and apply that change set.
  ```

  - A package reads as the versions found, then the versions approved. `(not approved)` is a package that waits now and that the approved upgrade did not name. `waits no longer (approved: 8.14.1-1 -> 8.14.1-2)` is one it named that the upgrade no longer holds, as where someone upgraded it by hand. `stays at 1.35, where 1.36 waits` is a package the upgrade leaves where it is: `tar:amd64 stays at 1.35, where 1.36 waits (not approved)` is one that has come to be left since the preview.
  - An upgrade that waits where the preview found nothing waiting names every package so, and one that finds nothing waiting where an upgrade was approved, on an answer that was no prediction, names every package that was approved.
  - The line names the first eight packages of an upgrade and counts the rest, where the upgrade is among the first eight differences of its epoch. The final event under `--json` holds every one.
  - Nothing was upgraded: the stop comes before the epoch's first operation.
- A fresh preview gives a change set that fits what is there now, and an apply of it carries on from the epoch that stopped.

### A change the preview could not know

A preview answers [unknown](#preview) for an atom it cannot probe until what the atom requires is applied. The apply probes it once that is done. Where it finds no change, the atom is as approved, and the run goes on. Where it finds one, nothing approved that change, nor the handlers it fires, and nothing went wrong either: the preview could not know. The run asks about it, and what comes next turns on whether someone is there to answer when it asks.

| The run | What comes of its ask |
| --- | --- |
| In the TUI: a terminal, with neither `--no-tui` nor `--json`. The apply that follows [a preview's yes](#on-a-terminal) is one. | The TUI shows it, in the footer's prompt an apply under `--step` shows for an epoch. The pane above the pages says that the run is held to an approved change set and that the rest of the epoch is as approved, then names each change the preview could not know by its atom's key, with the change, and each handler it fires by its item's path, with its operations, as `web fires: Command(reload), on a change of file:/c`. Under `--step` the same pane names an epoch's changes and the handlers due in it. A yes approves those, and the run goes on, held to its change set as before. A no ends the run as aborted, and lusid exits `130`. |
| Under the plain log, `--json` or a pipe | None of these shows an ask a person could answer, so nobody is there, and the run ends as one that needs approval, before that epoch's first operation. lusid exits `4`. The plain log has the ask as an `[epoch N ready]` line, and the stream as an `EpochReady`, just before the run's end. |
| In the TUI, once its screen was left | The same: whoever was there has gone. |

A run that needs approval is no failure and no abort. The final line of the plain log names the epoch and each change that needs approval, for the first eight:

```
run needs approval at epoch 4: command:check would change, which the preview could not know
```

- Under [`--json`](#--json) the final event is `RunEnded` with `NeedsApproval`: the epoch under `resource_epoch`, counted from `0`, which ask went unanswered under `ask`, here `Unknown`, and under `differences` each atom the preview could not probe, as `WasUnknown`, then each handler its change fires, as `Handlers`. [`apply-stdio`](../../apply-stdio/README.md) has the shape.
- Every epoch before that one stays applied, and no operation of that epoch or a later one has run.
- A fresh preview can now probe the atom, since what it requires is applied. Its change set holds the change, and an apply of it carries on from that epoch.
- Whether someone is there is known when the run asks, not when it starts. lusid tells its worker that it answers, as `lusid-apply --answers`, where it draws the TUI and nowhere else, for a preview and under `--yes` too, and is there for as long as its screen is up. [`lusid-apply`](../../lusid-apply/README.md#who-answers-an-ask) has who else may answer, and what an answer travels on.
- An answer names its ask by a token that the run makes up at random as it asks. Under [`--json`](#--json) the ask's `EpochReady` holds it under `token`. So nothing written before the run asked answers it: an answer comes only from what has read the ask.
- [`runs <machine> <run>`](#runs-machine) follows a run. Its plain log and its `--json` answer none of the run's asks, and [its TUI](#a-run-on-a-terminal) answers them as the run's own does.
- An epoch that holds such a change beside an atom that is not as approved stops as [not as approved](#--change-set-file), and asks nothing.
- A run [inside a root](#--root-dir) asks nothing here: it applies the change, says that no approval covered it, and goes on.

### A listed machine

A Windows machine [holds no list](./list.md#where-it-lies): lusid reads no file for one there, and an entry that says `listed = true` is refused as `lusid.toml` loads, with exit `1`. The entry's `kinds` still hold its runs.

A machine that holds a [list](./list.md) at `/etc/lusid/list.toml` takes only the kinds of change the list holds. A run that holds one change off the list is refused whole, before its first operation and before any ask about a change:

```
run failed (off-the-list): this machine holds a list of the kinds of change it takes, /etc/lusid/list.toml, and the run holds 1 thing(s) the list does not allow:
  - file:/etc/motd would be added
The whole run is refused: nothing was removed and no operation was run. A fresh preview mends nothing: change the description so that it holds none of these, or the machine's list, which no run of lusid's changes.
```

- lusid exits `5`. Each thing off the list is named, however many.
- `--yes` and `--change-set` are held to the list as any apply is. No flag of lusid's and no key of `lusid.toml` names another list, and none but `--root` keeps the machine's unread.
- The machine's entry may narrow the list with its `kinds`, and may say the machine is listed, with `listed = true`: a run that then finds no list on the machine is refused before anything is probed, and lusid exits `2`. Neither widens the list. The message of a run held to `kinds` says so. See [`listed` and `kinds`](./lusid-toml.md#listed-and-kinds).
- A preview of such a machine shows its change set, then ends the same way. On a terminal, `apply` shows that preview and starts no apply.
- An apply with no change set probes every atom it covers before it asks about the first epoch, so it probes each atom twice.
- An apply holds each epoch to the list again as it finds it. One found with a change off the list ends the run before that epoch's first operation, and the epochs before it stay applied.
- A handler that would fire, an item that cannot be probed until an earlier one is applied, a `command` item, and a change at the list's own file or a directory above it each refuse the run, whatever the list holds.
- A run [into a root](#--root-dir) reads no list.
- Under [`--json`](#--json) the final event's error has the kind `OffTheList`, with which check refused the run under `check` and each thing under `off`: see [The refusal](./list.md#the-refusal).

## `secrets <subcommand>`

Manage age-encrypted secrets in the project's `secrets/` directory. See the [secrets guide](../guides/secrets.md) for a walkthrough.

| Subcommand | Action |
| --- | --- |
| `lusid secrets ls` | List `*.age` files and their effective recipients. |
| `lusid secrets cat <name>` | Decrypt to stdout. |
| `lusid secrets edit <name>` | Decrypt → `$EDITOR` → re-encrypt on save. A build for Windows [refuses it](#a-build-for-windows). |
| `lusid secrets rekey [<name>]` | Re-encrypt to the current recipient list. Bulk-rekeys without `<name>`. |
| `lusid secrets check` | Audit `secrets/` against `lusid-secrets.toml`. Non-zero exit on any finding. |

## `notices`

```
lusid notices
```

Print what this `lusid` is built from, and under which licenses, on stdout:

- lusid's own license, the EUPL-1.2, and where lusid's source is.
- Each package that `lusid`, or a worker it holds, is made from on any system lusid is built for, with the license its manifest declares: those it links, and the macro packages that write code for them.
- Each line of copyright that a file of those packages holds.
- The license files of those packages, byte for byte, and the notices of Rust's standard library last, as a web page.

It reads no project, so it needs no `lusid.toml`. It exits 0, or 1 where stdout took no more. Most of those licenses ask that their notice goes with every copy: hand this output on with the `lusid` you hand on.

A worker prints its own with `lusid-apply --notices`, for a worker that is laid on a machine alone. Both are held to the lock by lusid's own checks: [contributing](../contributing.md#licenses-and-notices) says how.

## `mcp`

Serve the project to an agent over the [Model Context Protocol](https://modelcontextprotocol.io) (MCP), on stdin and stdout.

```sh
lusid --config ./lusid.toml mcp
```

An MCP client starts this command as a stdio server, for the project `--config` names.

| Flag | Effect |
| --- | --- |
| `--reading` | Serve the [reading tools](#tools) alone. The server lists no writing tool, and answers a call of one as it answers a call of any name it does not list. |

`--reading` is for a session that is to read and nothing else, such as one with nobody at it. A tool is served under it by its kind alone, the `lusid/kind` of its `_meta`, so a writing tool lusid gains later is left out too. The reading tools answer under it as they do without it, and `plan_preview` still returns a digest, which nothing in that session can apply. The flag guards the server's tools and nothing else: an agent that can run a shell can run `lusid apply`, or `lusid mcp` without the flag. A client's own setting that denies a tool by its name is the client's rule, and this one is the server's. Without the flag the server serves every tool.

- Stdout carries the protocol's messages, one JSON object per line, and nothing else. lusid's log goes to stderr, at the level `--log` gives.
- The server takes a client that opens with `server/discover`, as the 2026-07-28 revision of the protocol has it, and one that opens with `initialize`, as the revisions before it do.
- It runs until the client closes stdin, and then exits `0`, whatever the client asked before: a client may send `server/discover` and go. A stdin that can no longer be read counts as closed. Where an apply the session started is in flight then, the run goes on, and the server names it on stderr as it goes: the session's end is no failure, so the code is `0` and not the `6` of a command that leaves a run.
- `lusid.toml` is read when the server starts, as for every command but `notices`, and again at each call of a tool that reads the project, so a tool answers for the file as it stands. A tool that fails returns a tool error, a result with `isError` set and the message as its text, cut where it is long as [A bounded result](#a-bounded-result) says: a `lusid.toml` that no longer loads is one. The one exception is a call of [`change_set_apply`](#change_set_apply) or of [`run_cancel`](#run_cancel-and-dev_run_cancel) from a client on revision 2026-07-28 or later that declares no form, which gets the protocol's own error, as the protocol demands. A call of a tool the server does not list, a writing tool under `--reading` among them, is no tool that fails: it gets the protocol's error for an unknown tool.
- The server starts one worker at a time. A call that needs a run, or a read of a machine's records, waits while another call's goes on. An apply is not waited out: [`change_set_apply`](#change_set_apply) and [`plan_rehearse`](#plan_rehearse) each return once their run has said its name, and later calls go on beside the run.
- One dev VM boots at a time, and a boot is the server's, and no call's. A call that reaches a dev VM waits up to 180 seconds on its VM's boot, and says so where the VM is not up by then: see [A call that reaches a dev VM](#a-call-that-reaches-a-dev-vm). It waits on its VM before it waits its turn to start a worker, so a call that reaches no dev VM waits on no boot.

### Tools

A tool is of one of two kinds, and the tools list marks every tool with its kind: the tool's `_meta` holds `lusid/kind`, as `reading` or `writing`.

- A **reading** tool changes nothing a plan manages, and its description says so in those words.
- A **writing** tool may change what a plan manages. Its description says so, and never holds the reading tools' sentence. `change_set_apply`, `plan_rehearse`, `run_cancel` and `dev_run_cancel` are the writing tools, and `--reading` serves none of them.

The protocol's `readOnlyHint` does not tell the kinds apart. It is a hint, and it is false for a reading tool that reaches a machine, which stages lusid's own files there. No tool runs a command its caller hands it.

| Tool | Arguments | Returns |
| --- | --- | --- |
| `machines_list` | None. | The project's machines, as [`machines list --json`](#machines-list) prints them. |
| `plan_tree` | `machine`, a machine's id. `dev`, true to run in the machine's dev VM in place of it, false where it is not given. | The tree of atoms the machine's plan makes, as a list of its nodes. |
| `plan_preview` | The same two, and `select`, the names of a part of the plan, none for the whole plan. | The change set of the machine's plan, or of that part, with nothing applied: for each atom whether it would change, each handler that would fire, and the digest. |
| `runs_list` | `machine` and `dev`, as above. `before`, a cursor: a run's name, not given for the list from the newest run. | The runs the machine keeps a record of that began before the cursor's run, newest first, each with how it ended, and the cursor to ask for the rest with. |
| `run_events` | `machine` and `dev`, as above. `run`, a run's name. `from`, a cursor, `0` where it is not given. | The run's events from the cursor on, the cursor to ask from next, and how the run ended. |
| `operation_output` | `machine` and `dev`, as above. `run`, a run's name. `operation`, an operation's name, as `0.1`. `from`, a place in the record, `0` where it is not given. `matching`, a text, not given for every chunk. | What the operation printed, as the run's record holds it, from that place on, and the place to ask from next. See [`operation_output`](#operation_output). |
| `resource_types` | `types`, the ids of the types to list, none for every type. | The resource types a plan can declare, each with the systems it is for and the params it takes. |
| `change_set_apply` | `machine` and `dev`, as above. `change_set`, the `digest` a `plan_preview` of this session returned for the machine. | The name of the run that started, once a person has said yes. See [`change_set_apply`](#change_set_apply). |
| `plan_rehearse` | `machine`, a machine's id, and `select`, as `plan_preview` takes it. No `dev`: it runs in the machine's dev VM and nowhere else. | The name of the run that started in the dev VM, with nobody asked, or that the VM is not up yet. See [`plan_rehearse`](#plan_rehearse). |
| `run_cancel` | `machine`, a machine's id, and `run`, a run's name. No `dev`: it reaches the machine itself. | Whether the run was told to stop, once a person has said yes, and how the run stands. See [`run_cancel` and `dev_run_cancel`](#run_cancel-and-dev_run_cancel). |
| `dev_run_cancel` | The same two. No `dev`: it reaches the machine's dev VM and nowhere else. | The same, with nobody asked. |

A result is one JSON object, as the call's `structuredContent`, and the same JSON as its one block of text. A reading tool's result of a call with `dev` set to `true` holds one key more, `vm`, as [A call that reaches a dev VM](#a-call-that-reaches-a-dev-vm) says.

`machines_list` returns the machines under `machines`, and reads `lusid.toml` and nothing else:

```json
{
  "cut": null,
  "machines": [
    {
      "arch": "x86-64",
      "hostname": "web-a",
      "id": "web",
      "os": { "debian": 13, "linux": "debian", "type": "linux" },
      "plan": "plans/web.lusid",
      "remote": { "host": "web-a.lan", "port": 22, "user": "root" }
    }
  ]
}
```

It sets the protocol's `readOnlyHint`, which is a hint to the client and no guard.

`plan_tree` returns the tree of atoms a machine's plan makes, under `nodes`. It starts a run that only parses, on the machine: the worker reads the plan with the `system` it reads off that machine, probes nothing and runs no operation. [`check`](#check) reads a plan too, on this machine and with what the entry declares, and reaches none.

```json
{
  "cut": null,
  "nodes": [
    { "atom": null, "depth": 0, "epoch": null, "meta": {} },
    {
      "atom": null,
      "depth": 1,
      "epoch": null,
      "meta": { "id": { "PlanItem": { "path": "www", "plan_id": { "Path": "web.lusid" } } } }
    },
    {
      "atom": {
        "key": "directory:/srv/www",
        "paths": ["www"],
        "resource": { "Directory": { "Present": { "path": "/srv/www" } } }
      },
      "depth": 2,
      "epoch": 1,
      "meta": { "id": { "SubItem": { "item_id": "directory", "scope": { "Atoms": "www" } } } }
    }
  ]
}
```

- The nodes are in the tree's order, from the root down: each branch, then what it holds. A node comes after its parent, so a list that was cut still holds whole paths from the root.
- `depth` is how many branches hold the node, `0` for the root. A node's parent is the nearest node before it whose depth is one less.
- `meta` is what the plan gives the node: its `id`, its `requires` and `required_by`, and its `handlers`, the operations of its `on_change`. An entry of `requires` that names an atom by its [key](./plan-syntax.md#what-requires-may-name) is `{ "Key": "apt:curl" }`. An atom has `answers_to` where something names it beside its own `id`: the ids of the other places it was declared at, for an atom that several items declare, and its own key as `{ "Key": "apt:curl" }`, for an atom that a `requires` names by key. A key with nothing to hold is left out.
- `atom` is the atom as the stream holds it, and `epoch` is the resource epoch it runs in, counted from `1`, as every result of the server counts one. The stream counts from `0`. Both are `null` for a branch.
- An atom's `key` says what it is on the machine, as a [key](./resources.md#keys) is written. Its `paths` holds the [path](./plan-syntax.md#paths) of each plan item that declares it. A key names one atom: where [two items declare one thing](../concepts/plans.md#two-items-one-thing), the tree holds its atom once, under the first of them, with both paths, and the other item's branch holds what is left of that item, which may be nothing. Its `resource` is what the plan asks of the thing.
- The `key` and the `paths` name an atom. A second call over an unchanged plan returns the same ones, and adding or dropping an item changes no other atom's. The key is how the [event stream](#--json) names the atom. No node is named by its place in the tree, which moves when an item is added or dropped.

The machine is reached as its entry says, as for [`preview <machine>`](#preview-machine-and-apply-machine), and `dev` takes its dev VM as [`--dev`](#--dev) does. What reaching it does, by the way in, which the tool's description says too:

| Way in | What it does |
| --- | --- |
| This machine, for an entry with no `remote` | Runs the worker on this machine, and writes the worker into lusid's cache directory here. The machine named must be this one, by its hostname. |
| The dev VM, with `dev` | The call first waits on the VM, as [A call that reaches a dev VM](#a-call-that-reaches-a-dev-vm) says: the server boots it where it is not running, and makes it first where there is none. The VM is left running. Copies into it the worker, and into a directory of the run's own the plan's secrets where it has any, with the VM's own key, which reads them. For an entry with a `remote` it copies into that directory the plan directory and what the plan reads of the project outside it too, and the run [refuses a `linked` item](#what-a-run-in-a-dev-vm-or-over-ssh-is-staged), whose link would lead into that copy. The VM of an entry with no `remote` [mounts the project](#--dev) read-only, and the run reads it there: a plan that reads a file a symlink leads to outside the project is a tool error. The run removes its directory at its end, and the worker stays. |
| Over SSH, for an entry with a `remote` | Connects to the machine over SSH and stages lusid's own files under `/var/lib/lusid` there, which is root's, with `sudo -n` for a user other than root: the plan directory, what the plan reads of the project outside that directory, and the plan's secrets where it has any, in a directory of the run's own in `/var/lib/lusid/stage/<user>`, the SSH user's alone, and the worker, root's, at `/var/lib/lusid/lusid-apply`. The run refuses a `linked` item, as in the dev VM of such an entry. The run removes its directory at its end, and the worker stays. A host key seen for the first time is added to `~/.ssh/known_hosts` here. |

A run that did not succeed is a tool error. The tool reads how the run ended from the stream's final event and from how the worker exited, and returns the tree only where both say the run succeeded. A plan error's text holds the plan file, the line and the column where the error has a place in the file, then the message, then how the worker exited. So does a `host-path` error's, where the plan writes the source:

```
the run failed (plan): plans/web.lusid:7:14: <message> (lusid-apply exited with code 1)
```

The file is named by its place in the project, relative to `lusid.toml`: the same by every way in.

The tool reads the stream as every reader in lusid does, so a stream lusid would refuse under `--json` is a tool error. A machine that cannot be reached is one too: an id `lusid.toml` does not have, and an entry with no `remote` that is not this machine. So is an argument the tool does not take, before any run.

The tree holds what the plan evaluates to, so a value that `params` in `lusid.toml` hands the plan is in it where an atom uses it. A file whose contents are a secret is an atom that names the secret, without its text.

It sets `readOnlyHint` to `false`, since reaching a machine writes lusid's own files. It leaves `destructiveHint` unset, which the protocol reads as true: a run in a dev VM or over SSH replaces the worker's file there, and removes what was staged for a run that was killed. Both are hints.

`plan_preview` returns the change set of a machine's plan, as a list under `entries`, with its `digest`. It starts a [`preview`](#preview), as `preview <machine>` does: the worker probes every atom of every epoch and computes each change. It asks about no change and runs no operation, and the tool has no way to approve one. No tool carries a password, in an argument or in a form the server sends: [a preview that asks for one](#a-preview-that-asks-for-the-sudo-password) is left to wait for a person at a terminal, and the call returns. With `select`, a list of names as [`--select`](#selecting-a-part-of-a-plan) takes them, the preview covers the atoms they name and every atom those require, and probes no other. With no name it is of the whole plan. The digest is cut short here:

```json
{
  "counts": { "atoms": 3, "failed": 0, "handlers": 1, "removals": 0, "unknown": 0, "would_change": 2 },
  "covers": "The whole plan: an answer for each of its 3 atom(s). 2 atom(s) would change. The digest and the counts are of the whole change set, whatever was cut from the list.",
  "cut": null,
  "digest": "sha256:7c1f93b2...",
  "entries": [
    {
      "answer": "Change",
      "change": "Directory::Create(path = /srv/www)",
      "entry": "atom",
      "follows_a_change": false,
      "key": "directory:/srv/www",
      "kind": "Added",
      "left_offline": null,
      "paths": ["www"],
      "pulled_in": false,
      "resource_type": "directory",
      "shortened": []
    },
    {
      "answer": "Change",
      "change": "path: /srv/www/motd\nsource: host path motd\n\n(no file)\n---\n+ hello\n",
      "entry": "atom",
      "follows_a_change": true,
      "key": "file:/srv/www/motd",
      "kind": "Added",
      "left_offline": null,
      "paths": ["motd"],
      "pulled_in": false,
      "resource_type": "file",
      "shortened": []
    },
    {
      "atoms": ["file:/srv/www/motd"],
      "entry": "handler",
      "item": "motd",
      "left_offline": "",
      "operations": "Command(echo reloaded)",
      "owed": null,
      "shortened": []
    },
    {
      "answer": "NoChange",
      "change": null,
      "entry": "atom",
      "follows_a_change": false,
      "key": "apt:curl",
      "kind": null,
      "left_offline": null,
      "paths": ["tools"],
      "pulled_in": false,
      "resource_type": "apt",
      "shortened": []
    }
  ],
  "selection": [],
  "set_names_another_plan": null,
  "set_holds_unnamed": null,
  "would_be_left": [],
  "would_be_left_cut": null
}
```

- `entries` holds the change set as one list. An entry's `entry` says which it is: `atom`, what the preview found for one atom, or `handler`, a plan item whose `on_change` handlers would fire. The preview answers for every atom it covers, so each has an entry: every atom of the plan, or with `select` each atom the names name and each that was pulled in.
- The list holds each atom that would change, is unknown or has a probe that failed, in the order of the keys, then each handler, in the order of the items' paths, then each atom that would not change, in the order of the keys. So a list that was cut has lost the atoms that would not change first.
- An atom's `key` and `paths` name it, as `plan_tree` gives them, and `resource_type` is the type its key holds.
- `answer` is `Change`, `NoChange`, `Unknown` or `Failed`, as the change set names its four answers. An atom is unknown where its probe needs something an earlier item of the plan is still to put on the machine, or where it requires an atom whose probe failed: see [`preview`](#preview). `waits_on` then holds the keys of the atoms it waits on, and is empty for any other answer. `Failed` is an atom whose [probe failed](#a-probe-that-fails), and `error` holds the probe's message, cut as a `change` is, and is `null` for any other answer.
- `kind` is `Added`, `Removed` or `Modified`, and `change` is the change as lusid shows it to a person. The write of a file is a diff of the text the file has on the machine and the text the plan would write, so the result can hold both. A file whose contents are a secret is shown by its length alone, as `<redacted: 7 bytes>`, and a file that is no text by its length. Both are `null` unless the answer is `Change`.
- `follows_a_change` is `true` where the atom is in a later epoch than an atom that would change. Its answer is then a prediction: an apply would probe it again after that change, and may find another answer.
- `pulled_in` is `true` where no name of `select` names the atom: the preview covers it because a selected atom requires it. It is `false` for every atom of a preview of the whole plan.
- A handler's `item` is the [path](./plan-syntax.md#paths) of the plan item whose `on_change` it is, its `atoms` are the keys of the atoms whose change fires it, and its `operations` are the item's `on_change` operations as lusid shows them to a person, with a newline between one and the next.
- A handler's `owed` names the run that [left it owed](#canceling-a-run), as `20261206-023643-123-apply`, and is `null` where no run did. An apply of the change set fires an owed handler whether or not an atom of its item changes. Where none would change, its `atoms` are those of its item the preview covers.
- An entry whose `entry` is `removed` is a thing lusid made that the description [stopped naming](#what-the-description-stopped-naming), which an apply of the change set removes before anything else: its `key`, which is of no atom of `plan_tree`, the `paths` that declared it, its `resource_type`, the `kind` of the change and the `change`. Such entries come first in the list, `counts` holds how many under `removals`, and every atom's `follows_a_change` is then `true`.
- `left_offline` says what an apply would leave. An atom's is what it wants and would not get, as lusid says it to a person, and `null` for an atom with nothing left: what a machine that is [not booted](./resources.md#offline) cannot give it, and on any machine the packages an [upgrade item](./resources.md#resourceapt-upgrade) leaves where they are. Such an atom is listed with those that would change, whatever its `answer`. A handler's holds those of its `operations` that are nothing to do there, written as `operations` is, and is empty on a machine that is booted.
- `shortened` says whether the entry's text was cut, an atom's `change`, `error` or `left_offline`, or a handler's `operations` or `left_offline`: see [A bounded result](#a-bounded-result).
- `digest` names the change set, written `sha256:` and 64 hex digits. It is the digest the [`preview`](#preview) command gives for the same plan and the same machine, in its `[change set]` line and in its `ChangeSet` event.
- `selection` holds the names the change set covers, as the change set holds them, and is empty for the whole plan.
- `counts` holds how many `atoms` the change set answers for, how many of them `would_change`, how many are `unknown`, how many `failed` their probe, how many plan items' `handlers` would fire, and how many `removals` an apply would make.
- The digest and the counts are of the whole change set, whatever `cut` says of the list. `covers` says so in a sentence, with what the change set covers and what the preview found. For a selection it opens `The part of the plan that web/nginx selects`, and counts the atoms that were pulled in.
- `set_names_another_plan` is `null`, but where the machine's [managed set](./lusid-toml.md#set) was last written by another plan file than the preview's: it then holds the `set`, the plan file it `named` and the preview's own `plan`, as the plain log's [`[set]` line](#output) says them. Two descriptions were given one set's name, or the plan file moved. Nothing is refused for it.
- `set_holds_unnamed` is `null`, but where the machine has no set of the entry's name yet, or its set holds keys that no part of the plan names any more, under the selection where `select` was given, as the plain log's [`[set]` lines](#output) say. It then holds `no_set`, and six lists of such keys, each key with the `paths` of the items that declared it:
  - `forgotten`, the things lusid found or changed. An apply drops each from the set and leaves it on the machine as lusid last left it. The preview writes nothing.
  - `waiting`, the things lusid made whose type has no [undo](./resources.md#a-types-undo) built yet. Each stays on the machine and in the set until its type has one.
  - `left`, the things lusid made of a type lusid never removes: a user, a group, a git checkout and a command. Each is still on the machine as it is. An apply drops each from the set, so lusid tracks it no longer. The preview writes nothing.
  - `named_to_forget`, the things the plan names in a plan file's [`forget`](./plan-syntax.md#keys-to-forget), whatever lusid did first to them. Each is still on the machine as it is. An apply drops each from the set, so lusid tracks it no longer. The preview writes nothing.
  - `removing`, the things lusid made whose type's undo removes them, as a file's does, in the order an apply removes them. An apply with no change set asks about them once and, on a yes, deletes each that is there and is what lusid wrote. The preview removes nothing. It reads what is at each, and the change set holds the removal of each that is there, as an entry whose `entry` is `removed`, which [`change_set_apply`](#change_set_apply) deletes. One of this list that is in no entry is not deleted, and an apply only drops it from the set: it is gone already, or it is in `would_be_left`.
  - `held_by_others`, the things another managed set of the machine still holds, whatever lusid did first to them, each with `sets`, the names of the sets that hold it. An apply drops each from this set and never removes the thing.
  - Each list is cut at a whole key to 1 KiB, and `forgotten_cut`, `waiting_cut`, `left_cut`, `named_to_forget_cut`, `held_by_others_cut` or `removing_cut` then holds how many it `returned` of the `total`, and is `null` for a whole list. What the six take comes out of the room `entries` has, so the result is no longer for them.
  - With `select`, only the keys recorded at a path under the selection are listed.
- `would_be_left` holds each thing of `removing` that is there and is not lusid's to remove, which an apply leaves as it is and stops tracking: its `key`, its `paths` and `why`, which is `not-as-written`, `key-file-not-as-written` of an apt repository whose key file is not, `nothing-recorded` where the set holds nothing to tell by, as of a file an older lusid recorded, `not-empty` of a directory that holds anything the apply does not remove, or `not-a-directory` where what is at a directory's path is none. It is empty where there is none. It is cut as those lists are, with `would_be_left_cut`, and what it takes comes out of the room `entries` has too.

Where nothing would change, every atom's `answer` is `NoChange`, `counts` holds `0` for `would_change`, `unknown`, `failed`, `handlers` and `removals`, and `covers` says `Nothing would change.` Where no atom would change and a handler left owed would fire, `covers` says `No atom would change, and 1 handler(s) left owed would fire.`, and the change set is one to apply. So is one that holds a removal alone: `covers` then says `No atom would change, and an apply would remove 1 thing(s) lusid made.`

The result is the change set for a reader, and not the one an apply takes. It gives each change and each handler's operations as text, where the change set holds the values. So the digest cannot be computed from the result, and [`--change-set`](#--change-set-file) takes the stream of a `preview --json`. The digest is the one `preview <machine>` gives for the same plan, the same machine and the same names.

A name that names nothing fails the run before any probe, as it does [under `--select`](#selecting-a-part-of-a-plan), and is a tool error that names it. A text that is no name, as a path with an empty part, is a tool error before any run.

A probe reads the machine, with one exception a preview cannot rule out: the probe of a `@resource/command` atom runs the command its plan gives as `is_installed`. And one probe fetches: a [`pacman-upgrade`](./resources.md#what-a-preview-fetches) atom's brings pacman's databases into a directory of lusid's own, under `sudo -A`, removes that directory, and leaves the machine's own databases as they were. The probe of an atom with `sudo: true` runs under `sudo -A`, and on Windows it is an administrator's worker's own read.

Reaching the machine does what the table above says for each way in, and the tool's description says it too.

The tool reads how the run ended from the stream's final event and from how the worker exited, as `plan_tree` does, and returns the change set where both say the run succeeded. It returns it too for a preview that went on past [a probe that failed](#a-probe-that-fails): `counts` then holds how many `failed`, `covers` says that the change set is not whole, and the server keeps no such change set, so `change_set_apply` applies none and the one kept before it stays. Any other ending is a tool error, with the text `plan_tree` gives it, and no part of a change set is returned. A plan error names its place:

```
the run failed (plan): plans/web.lusid:4:7: <message> (lusid-apply exited with code 1)
```

#### A preview that asks for the sudo password

A preview asks one thing: the password `sudo` wants, before its first probe under `sudo`, as [A step that needs root](#a-step-that-needs-root) says. No tool gives it, and the run waits ten minutes for a person at a terminal. The tool does not wait with it, since the server starts one worker at a time and a call that waited would hold every later call. It returns as the run asks, with a tool error:

```
plan_preview: the run 20261206-023643-123-preview waits for the sudo password: sudo asks its user for one, and no tool of this server carries a password. A person gives it at a terminal, with `lusid runs web 20261206-023643-123-preview`, within 10 minutes of the ask or of the last word of a terminal that showed it. Past that the run ends as `needs-approval`, with nothing probed. This call does not wait for it, returns no result of the run and keeps no change set of it: `run_events` reads the run, and says under `waits` while it stands at the ask.
```

- **The run is left to wait**, and ends by itself: as `needs-approval` once the ten minutes are over, or as any preview ends once a person has given the password. A preview holds no apply back, so nothing is refused beside it.
- **The server keeps no change set of that run**, however it ends, so `change_set_apply` has none to apply from it, and a second call starts a second preview, which asks again. A person who is there previews and applies on a terminal, with `lusid apply <machine>`, which asks for the password once for its two runs.
- **An agent previews alone only where `sudo` asks nothing**: on a server, and in a dev VM whose login has no password.

Under `--log debug` the log on stderr holds each result whole, a file's diff included.

It sets `readOnlyHint` to `false` and leaves `destructiveHint` unset, as `plan_tree` does and for the same reasons.

`runs_list` returns the runs a machine keeps a [record](#the-record-of-a-run) of, under `runs`, newest first: what [`runs <machine>`](#runs-machine) lists.

```json
{
  "cut": null,
  "next": null,
  "runs": [
    {
      "began": "2026-12-06T02:41:05.007Z",
      "change_set": "sha256:7c1f93b2...",
      "ended": {
        "at": "2026-12-06T02:41:05.412Z",
        "by": null,
        "epoch": 2,
        "had_changes": null,
        "how": "failed",
        "kind": "not-as-approved",
        "stood": null
      },
      "in_flight": false,
      "kind": "apply",
      "plan": "plans/web.lusid",
      "run": "20261206-024105-007-apply",
      "selection": [],
      "shortened": [],
      "unread": null
    }
  ]
}
```

- `run` is the run's name, which `run_events` takes, and `kind` is what the run is: `apply`, `preview` or `parse`.
- `began` is when the run began, in UTC. `plan` is the plan file it was given, by its name. `selection` holds the names of the part of the plan it covered, and is empty for the whole plan. `change_set` is the digest of the change set an apply was held to, and `null` for every other run.
- `ended` is `null` for a run that has not ended. Else its `at` is when the run ended, and its `how` is `succeeded`, `failed`, `aborted` or `needs-approval`.
  - A run that succeeded has `had_changes`: whether it changed anything, which is `false` for every preview and parse.
  - A run that failed has the `kind` of its error, in the word the plain log gives it, as `plan`, `probe`, `probes`, `operation` or `not-as-approved`.
  - A run that was aborted, needs approval, is not as approved or was found off [the machine's list](#a-listed-machine) at an epoch has the `epoch` it stopped at, counted from `1`, as the plain log's last line counts one.
  - A run that was aborted has `stood`, where it stood: `before its probes`, `at its ask` or `before its operation 1.0` of its epoch, with the operation named as an entry of `run_events` names one, or, for a run stopped before its first epoch, whose `epoch` is then `1`, `before its probes, at the ask for the sudo password` or `before its probes, in the removals of what the description stopped naming`.
  - A run that was aborted has `by` too, what stopped it, in a word to branch on:
    - `no`: a front end said no to its ask.
    - `not-an-answer`: a front end wrote a line that is no answer while its ask stood.
    - `cancel`: a cancel that named the run, whoever sent it.
    - `signal`: a signal to its worker.
  - Each of these is `null` where it does not apply.
- A row holds no message and no difference, so that a failed run takes no more of the list than another. `run_events` returns both for one run, in its `ended`.
- `in_flight` is `true` for a run that has not ended and whose worker still holds its record. A run with no `ended` that is not in flight did not end: its worker was killed, its machine went down while it ran, or it could not write its record to the end.
- `unread` is `null` for a record that reads. Else it says why the record does not, as one another version of lusid wrote, and `began`, `plan`, `change_set` and `ended` are `null`. `shortened` says whether that text or the `plan` was cut, or the `selection` left out: see [A bounded result](#a-bounded-result).
- A machine keeps the newest 100 runs of each kind, which is more than one result holds. A list that was cut holds the newest, and `next` is then the cursor to ask for the rest with: the name of the last run the list holds. It is `null` for a whole list.
- `before` is the cursor. With it the list holds the runs that began before the run it names, and not that run, and the `total` of `cut` counts those alone. Call again with `before` set to each `next` until `cut` is `null`: the tool has then given every run the machine kept throughout, none missing and none twice.
- A run that begins between two calls shifts nothing. Its name sorts after every record the machine kept as it began, so it is before no `next` a result gave, and no later list holds it: call with no `before` to read it. A new run's record may take the place of the oldest of its kind, which the later lists then do not hold.
- The cursor is held to the order of the names alone, so it need not name a run the machine still keeps. A `before` that is no run's name is a tool error, before any machine is reached.

`run_events` returns the events of one run from its record, under `events`, from the cursor `from` on. It reads a run that is over, and a run in flight as far as it has got. Here the end of an apply, asked from `19`:

```json
{
  "cut": null,
  "ended": {
    "ask": null,
    "at": "2026-12-06T02:36:44.902Z",
    "by": null,
    "differences": [],
    "differences_cut": null,
    "epoch": null,
    "had_changes": true,
    "how": "succeeded",
    "kind": null,
    "message": null,
    "owed": [],
    "owed_cut": null,
    "seq": 25,
    "shortened": [],
    "stood": null,
    "told_to_stop": null
  },
  "events": [
    {
      "ask": "epoch",
      "at": "2026-12-06T02:36:43.410Z",
      "atoms_changed": 1,
      "atoms_total": 1,
      "epoch": 2,
      "event": "EpochReady",
      "handlers_total": 0,
      "seq": 19,
      "shortened": []
    },
    {
      "at": "2026-12-06T02:36:43.410Z",
      "epoch": 2,
      "event": "OperationsApplyEpochAdded",
      "operations": "1.0 Command(echo migrating && touch /srv/www/migrated && echo done)",
      "phase": "change",
      "seq": 20,
      "shortened": []
    },
    {
      "at": "2026-12-06T02:36:43.411Z",
      "event": "OperationApplyStart",
      "operation": "1.0",
      "seq": 21,
      "shortened": []
    },
    {
      "at": "2026-12-06T02:36:43.650Z",
      "event": "OperationOutput",
      "operation": "1.0",
      "seq": 22,
      "shortened": [],
      "stderr": { "bytes": 0, "chunks": 0, "cut": false, "left_out": null },
      "stdout": { "bytes": 15, "chunks": 2, "cut": false, "left_out": null },
      "through": 23
    },
    {
      "at": "2026-12-06T02:36:44.901Z",
      "error": null,
      "event": "OperationApplyComplete",
      "operation": "1.0",
      "seq": 24,
      "shortened": []
    },
    { "at": "2026-12-06T02:36:44.902Z", "event": "RunEnded", "how": "succeeded", "seq": 25, "shortened": [] }
  ],
  "next": 26,
  "waits": null
}
```

- **The cursor.** `from` is the [sequence number](#--json) of the first event to return, `0` for the run from its start. `next` is the cursor to ask from next: one past the last event the result holds. Asked from `0` and then from each `next`, the tool gives every event of the record, none missing and none twice.
- **A call reads a part of the record.** It has the worker write a window of the record's lines from the cursor on, 96 KiB of them, and of every other line only those that say how the run ended, and the last. So a call moves no more of a long record than its window, and a record read to its end is not moved once for each result: see [A bounded result](#a-bounded-result).
- **It never waits on the run.** For a run in flight the result holds what the record holds now, and a later call from `next` what the run wrote meanwhile, which may be nothing. [`runs <machine> <run>`](#runs-machine) follows a run to its end, and this tool does not. A call does wait while another call of the session has a worker going, as every call that starts one does.
- **`waits`** is `null`, but for a run whose record ends on the ask for [the password `sudo` wants](#a-step-that-needs-root). No tool gives that password, so the result says who does: `{ "for": "sudo-password", "attach": "lusid runs web 20261206-023643-123-apply", "within": "10 minutes" }`.
  - `attach` is the command a person runs on a terminal to attach to the run and type the password, with `--dev` in it for a run in a dev VM.
  - `within` is how long the run waits, from its ask and from the last word of a terminal that showed it. Past that it ends as `needs-approval`, with `ask` as `sudo-password` and nothing probed. Tell the person, and read the run again later.
  - It is read from the record's last line, whatever the cursor: a run that stands at that ask writes nothing after it until it is answered or told to stop. A run that was killed there has the same last line, and `runs_list` says whether a run is in flight.
- **`ended`** is `null` while the record holds no final event: the run is in flight, or it did not end, and `runs_list` says which. Else it says how the run ended, whatever was cut from the list.
  - `seq` is the sequence number of the final event, the record's last, and `at` is when it was written.
  - `how`, `had_changes`, `kind`, `epoch`, `stood` and `by` are as a row of `runs_list` has them. The epoch is counted from `1`, where the stream's final event counts from `0`.
  - `message` is a failed run's message, with where the error is before it: a plan error's file, line and column, or the key of the atom whose probe failed.
  - `ask` says which ask nobody answered, in a run that needs approval: `epoch`, an epoch's own, `unknown`, [a change the preview could not know](#a-change-the-preview-could-not-know), `removals`, the ask about what the run would [remove](#what-the-description-stopped-naming), which comes before the first epoch, so `epoch` is then `1`, or `sudo-password`, the ask for [the password `sudo` wants](#a-step-that-needs-root), which comes before the first epoch, so `epoch` is then `1`.
  - `differences` holds what a run held to a change set found other than was approved, for a run that is [not as approved](#--change-set-file) and for an `unknown` ask. Each has its `atom`, by its key, its `difference`, as the stream names it, `Change`, `NoChange`, `OtherChange`, `OtherUpgrade`, `WasUnknown` or `Handlers`, and `predicted`, whether the difference is a prediction's, which is `null` where the difference has no such mark. A `Handlers` difference has the `item` whose `on_change` the atom fires where no approval covers it: the change set does not hold it for that atom as it would fire, and no yes to an ask covered the atom's change.
    - An upgrade that is not as approved, `OtherUpgrade`, is an entry for each package that is not as approved. Each has its `package`, as the package manager names it, and under `approved` and `found` what the approved upgrade and the upgrade the run found name for it: `from`, the version installed, which is `null` for a package the upgrade adds, `to`, the version to install, and `left`, which is `true` for a package the upgrade leaves at `from` while `to` waits. `approved` is `null` for a package that waits now and that the approved upgrade did not name, and `found` is `null` for one that waits no longer. The three keys are `null` in every other entry. An upgrade's entries stand after every other difference's, so a list that is cut loses packages first.
  - `owed` names each item of the run's plan file whose `on_change` handlers the run leaves owed, by its path, in the order they came to be owed: each item a `HandlersCarriedIn` or a `HandlersOwed` entry names, less each a later `HandlersSettled` or `HandlersDropped` entry names. It is of the whole record, whatever the cursor. The plain log's [`[left owed]` line](#output) names the same. A record with no final event has no `ended`: what a run that did not end leaves owed is read from those four entries, from the record's start.
  - `told_to_stop` says what told the run to stop, `cancel` or `signal`, where its record says that something did. It is of the whole record, whatever the cursor. Beside a `how` other than `aborted`, the word came too late: the run had nothing more to start, or it failed first.
  - A key is `null`, or an empty list, where it does not apply.
- **The run has no more events** once `ended` is set and `cut` is `null`. A call from that result's `next` returns no event, and the same `ended`.
- **An entry** holds its `seq`, `at`, when its line was written, and `event`, the event's name in [the stream](#--json), with what is worth reading of the event:

  | Event | What its entry holds |
  | --- | --- |
  | `StreamVersion` | `version`. |
  | `RunStarted` | `run`, `kind`, `plan`, `selection` and `change_set`, as a row of `runs_list` has them. |
  | `ResourcesStart`, `ResourcesComplete` | Nothing more: the two stand before and after the tree. |
  | `ResourceParams`, `ResourcesNode` | A count in place of the tree: the plan's `items_total`, and its `atoms_total`. `plan_tree` returns a plan's tree. |
  | `PipelineInfo` | `epochs_total`, how many resource epochs the plan has. |
  | `RunCovers` | How many atoms the run's selection names, `atoms_selected`, and how many more were pulled in, `atoms_pulled_in`. |
  | `RunLeaves` | The `side` a run was told, `machine` or `user`, and how many atoms it leaves to the other, `atoms_left`. |
  | `ResourceStatesNodeStart`, `ResourceStatesNodeComplete` | The `atom` whose probe started or ended, and for the second its `state`, as the plain log shows it. |
  | `ResourceChangesNode` | The `atom`, and the `kind` and the `change` as `plan_preview` shows them. Both are `null` for an atom that is as the plan wants it. |
  | `ResourceLeftOffline` | The `atom`, and under `left` what it wants that the run leaves, as the plain log says it: what a machine that is [not booted](./resources.md#offline) cannot give it, or the packages an [upgrade item](./resources.md#resourceapt-upgrade) leaves where they are. It comes ahead of the atom's `ResourceChangesNode`. |
  | `OperationsNode` | The `atom`, and how many operations its change takes, `operations_total`. |
  | `OperationsLeftOffline` | The resource `epoch`, and the `on_change` `operations` it starts none of, since the machine is not booted, a line for each. |
  | `HandlersOwed`, `HandlersSettled` | The `items`, each by its path: for the first, those whose `on_change` handlers came to be owed, and for the second, those settled. |
  | `HandlersCarriedIn` | What an apply carried in from the apply before it: the `items` of its own plan file that were left owed, each with its `item` and the `run` that left it, those `of_other_plans`, each with its `plan` too, and `not_read`, the `run` whose record could not be read for them with `why`, or `null`. |
  | `HandlersDropped` | The `items` a run carried in and drops, each with its `item` and `why`: `ItemGone`, `NoOnChange` or `NoAtom`. |
  | `LockWritten` | A [preview that writes its machine's lock](#--write-lock) read the lock off the machine: `no_instant`, each source of apt's it holds at no instant, as its archive and suite, and `in_no_index`, each package it does not hold, since no source has its file. The lock's text is left out. |
  | `SetNamesAnotherPlan` | The machine's managed set, `set`, was last written by the plan file `named`, another than the run's own, `plan`. It comes before the run's first probe, and the run is refused nothing. |
  | `SetHoldsUnnamed` | What the machine's managed set holds that no part of the plan names any more, before the run's first probe: `no_set` where the machine has no set yet, the keys `forgotten`, things lusid found or changed, which an apply has dropped from the set and left on the machine, the keys `waiting`, things lusid made, which stay in the set until their type has an undo, the keys `left`, things lusid made of a type lusid never removes, which are still on the machine and which an apply has dropped from the set, the keys `named_to_forget`, things the plan names in a plan file's `forget`, which are still on the machine and which an apply has dropped from the set, the keys `held_by_others`, things another managed set of the machine still holds, each with the `sets` that hold it, which an apply has dropped from this set and never removes, and the keys `removing`, things lusid made that an apply with no change set removes, in that order. Each key is with its `paths`, and each list is cut at a whole key to 1 KiB, with `forgotten_cut`, `waiting_cut`, `left_cut`, `named_to_forget_cut`, `held_by_others_cut` or `removing_cut` saying how many of how many it holds. A run whose set holds no such key has no such entry. |
  | `Removal` | What came of the removal of one thing lusid made that the plan stopped naming, by its `key`, with its `paths`: `came` is `removed`, `nothing-there`, where nothing was at the thing and the run only dropped it from the set, `held-by-others`, where another set came to hold the key, named under `sets`, and the thing was left, or `left`, where the thing is there and is not lusid's to remove, so it stays as it is and the run only dropped it from the set. `why` then says `not-as-written`, `key-file-not-as-written` of an apt repository whose key file is not, `nothing-recorded` where the set holds nothing to tell by, as of a file an older lusid recorded, `not-empty` of a directory that holds something, or `not-a-directory` where what is at a directory's path is none. A preview writes `would-be-left` of such a thing. An apply writes one for each key its `SetHoldsUnnamed` lists as `removing` once that removal has ended, before its first probe of the plan. A run that stopped at the removals' ask, or at a removal that failed, has none for the keys it did not reach, which stay in the set. |
  | `RunToldToStop` | What told the run to stop, under `by`: `cancel` or `signal`. It comes as the run is told, while what it has out still runs. |
  | `VersionList` | An apply read a package manager's [version list](#the-versions-before-and-after): its `manager`, `apt`, `pacman`, `brew` or `winget`, whether it was `taken` `before` the run's first package change or `after` its last, and `packages_total`, how many packages it holds. The list is left out: the run's record holds it. |
  | `OperationsApplyEpochAdded` | The resource `epoch` (counted from `1`, as the plain log's `[epoch]` line gives it), the `phase`, `change`, `on-change` or `removal`, and the `operations` it runs, a line for each: its name, then the operation as lusid shows it to a person. |
  | `OperationApplyStart`, `OperationApplyComplete` | The `operation`, and for the second its `error`, `null` where it succeeded. |
  | `OperationOutput` | What an operation printed, and what the stream left out of it: see below. |
  | `ResourceApplyFailed` | The `atom` an operation failed for, and the `error`. |
  | `UnknownsAppliedOffline` | The `epoch`, counted from `1`, in which a run held to a change set applies changes with no approval, since the machine is not booted and the preview could not know them: how many atoms the epoch holds, `atoms_total`, how many of them those are, `atoms_changed`, their keys under `atoms`, the first sixteen, and how many handlers they fire, `handlers_total`. |
  | `SudoAsks` | `sudo` asked the run for a password, as it started: the `prompt` `sudo` asked with, and `after_wrong_password`, true where `sudo` asks again after a wrong one. No entry holds a password, and no tool gives one: `waits` says who does. |
  | `EpochReady` | The `epoch`, counted from `1`, which `ask` it is, and how many atoms the epoch holds, `atoms_total`, how many of them would change, `atoms_changed`, and how many handlers a yes would approve, `handlers_total`. A run under `--yes` writes the event too, and answers it itself. Where `ask` is `removals` the ask is of no epoch: it comes before the first, `epoch` is `1`, `atoms_total` counts the removals the run read and `atoms_changed` those that delete something. |
  | `ChangeSet` | A preview's change set: its `digest`, its `counts` and its `selection`, as `plan_preview` has them. The entries of a past preview's change set are in no result. |
  | `RunEnded` | `how`. The result's `ended` has the rest. |
  | `TooLong` | An event whose entry is over 8 KiB by itself, as one that names a great many things: `of`, the event's name, and `bytes`, its entry's length. |

  - An atom is named by its key, under `atom`, as `plan_tree` names it.
  - A count's key ends in `_total`, or says what it counts of them, as `atoms_changed`.
  - An operation is named under `operation` as the [plain log](#output) names it, `0.1`: its epoch of operations, then its place in it.
  - `shortened` says which text of the entry was cut: see [A bounded result](#a-bounded-result).
- **No result of `run_events` holds what an operation printed.** [`operation_output`](#operation_output) returns it, for one operation. An `OperationOutput` entry stands for each chunk an operation printed from its `seq` through its `through`, and counts them: how many `chunks` and how many `bytes` on `stdout`, and on `stderr`. A result that opens in the middle of an operation's output counts from its cursor, and one that ends there counts as far as its last line: an output longer than a call's window is an entry in each of several results, and each of its chunks is counted in one. The entry's `operation` and its `seq` are what `operation_output` takes to return that output from there.
  - The entry stands for the stream's two words of [what it left out of an output](#the-record-of-a-run) too, `OperationApplyOutputCut` and `OperationApplyOutputLeftOut`, which have no entry of their own. `cut` is `true` where the stream said, among the entry's lines, that it takes no more of that output until the operation ends. `left_out` is `null`, or how many `chunks` and `bytes` the stream said it left out. The `chunks` and `bytes` beside them count what the record holds.
- **What a result may still hold of a secret** is what the rest of the stream holds: a file's diff, a command's text and an error's message. A message can hold what a command lusid itself ran wrote on its stderr, and the worker redacts it as it redacts an operation's output, before it is on the stream. So a message holds what that redaction misses, which [the secrets guide](../guides/secrets.md#where-plaintext-lives) lists. A record that an older lusid wrote is of an older version of the stream, and is refused by it. A file whose contents are a secret is shown by its length alone, as in `plan_preview`, so no result holds anything a guess at the secret can be checked against.

The tool reads a part of the record that [`runs <machine> <run> --json --from`](#runs-machine) passes on whole, and refuses what that refuses. Each is a tool error:

- a `run` that is no run's name, before any machine is reached;
- a run the machine keeps no record of, by its name;
- a record another version of lusid wrote;
- a `from` past what the record holds, which no result gave as its `next`.

Any other read that fails, of any of the three tools that read the records, is a tool error that opens with what was being read, as `the records of machine "web" were not read:`, then the failure: a machine that cannot be reached, or a worker that exited with its reason on its own stderr, which is in the server's log.

The three tools that read the records, `runs_list`, `run_events` and `operation_output`, reach the machine as its entry says, as [`runs <machine>`](#runs-machine) does, and `dev` reads the records of its dev VM. Each starts the worker there to read the records, and starts no run: nothing is probed, no plan is read, the read keeps no record of its own and takes nothing from a run in flight. What reaching the machine stages there is the worker, and nothing else: no plan and no secrets. Each tool's description says so, by the way in:

| Way in | What it does |
| --- | --- |
| This machine, for an entry with no `remote` | Writes the worker into lusid's cache directory here, and reads the records of the user lusid runs as. |
| The dev VM, with `dev` | The call first waits on the VM, as [A call that reaches a dev VM](#a-call-that-reaches-a-dev-vm) says: the server boots it where it is not running, and makes it first where there is none. The VM is left running. Copies the worker into it. |
| Over SSH, for an entry with a `remote` | Connects to the machine over SSH and puts the worker at `/var/lib/lusid/lusid-apply`, with `sudo -n` for a user other than root, and sets whose `/var/lib/lusid`, the stage in it and the SSH user's own directory there are, as every start does. The worker reads root's records. A host key seen for the first time is added to `~/.ssh/known_hosts` here. |

Each sets `readOnlyHint` to `false` and leaves `destructiveHint` unset, as `plan_tree` does: reaching a machine writes lusid's worker there.

`resource_types` returns the catalog under `resource_types`: every `@resource/<id>` type a plan can declare, in the order of the ids, each with the systems it is for and the shapes its params take. It reaches no machine and reads no project, `lusid.toml` included, so it answers the same for every project. One type of the list:

```json
{
  "means": "A Flatpak remote, which applications are installed from. Experimental.",
  "resource_type": "flatpak-remote",
  "shapes": [
    {
      "optional": [
        {
          "means": "True for the user's own installation, false for the machine's. False where it is left out.",
          "name": "user",
          "type": "boolean"
        }
      ],
      "required": [
        { "means": "The remote's name, as `flathub`.", "name": "name", "type": "string" },
        {
          "means": "The remote's URL, of a repository or of a `.flatpakrepo` file.",
          "name": "url",
          "type": "string"
        }
      ],
      "when": { "is": "present", "means": "The remote is set up.", "param": "state" }
    },
    {
      "optional": [
        {
          "means": "True for the user's own installation, false for the machine's. False where it is left out.",
          "name": "user",
          "type": "boolean"
        }
      ],
      "required": [{ "means": "The remote's name, as `flathub`.", "name": "name", "type": "string" }],
      "when": { "is": "absent", "means": "The remote is not set up.", "param": "state" }
    }
  ],
  "systems": ["linux"]
}
```

- `resource_type` is the id a plan item names the type by, as `module: "@resource/flatpak-remote"`, and `means` says what the type manages.
- `systems` holds each [system the type is for](./resources.md#systems), `linux`, `macos` or `windows`, the `type` of an entry's `os`. A plan that names the type for an entry whose `os` is none of them is a plan error.
- A shape is one form the item's `params` take: `required`, the params an item of the shape must hold, and `optional`, those it may. An item must fit one shape: it holds every required param and no param the shape lacks. A param's `means` says where its value is held to more than its type. An item that fits no shape is a plan error.
- `when` holds the param whose value picks the shape, as `param` and `is`, and what an item of the shape asks for, as `means`. An item of the shape holds that param with that value: `state: "present"` above. It is `null` for a type's one shape, and for shapes that no one param's value picks, whose params say what tells them apart: the `package` and the `packages` of `apt`, and the two kinds of `suites` of `apt-repo`.
- A param has its `name`, its `type` and its `means`. A `type` is `string`, `number`, `boolean`, `host-path` or `target-path`, as the [plan-syntax vocabulary](./plan-syntax.md#type-vocabulary) has them, or a list of one of those, written `list of string` or `list of host-path`.
- The list holds no operation type. The [operations reference](./operations.md) has those an `on_change` names.

The catalog is data each type declares beside its parser, and a test holds the two together, so the tool lists what a plan may write. The [resources reference](./resources.md) says the same in prose, with examples and with what each type does.

The whole catalog is over the list's bound, so a call that names no type is [cut](#a-bounded-result): the list holds the first types, each whole.

- `others` holds the id of each type the list does not hold, in the order of the ids: those a cut left out, and those not asked for.
- `types` is the ids of the types to list, each as a plan names it after `@resource/`, as `["launchd", "systemd"]`. The list holds those types alone, in the order of the ids, and is cut as any list is. Call with the ids `others` gave to read the rest.
- An id that is no type's is a tool error that names the ids that are, and nothing is listed.

It sets `readOnlyHint`, as `machines_list` does.

### `operation_output`

`operation_output` returns what one operation of a run printed, on its stdout and on its stderr, as the run's record holds it. It reads any operation, one that failed or one that succeeded, of a run that is over or in flight, on any machine. An agent reads why a step failed here: `run_events` says that it failed, and with what exit status.

It takes the `operation` as an `OperationOutput` entry of `run_events` names it, and reads from `from`, a sequence number of the record. Start from that entry's `seq`. A read from `0` is right too, and passes over every line of the record before the output. Here the end of a failed command's output, asked from `41`:

```json
{
  "output": [
    { "part": "text", "seq": 41, "through": 42, "stream": "stdout", "text": "Reading package lists...\nBuilding dependency tree...\n", "shortened": null },
    { "part": "text", "seq": 43, "through": 43, "stream": "stderr", "text": "E: Unable to locate package ngnix\n", "shortened": null }
  ],
  "cut": null,
  "next": 45,
  "done": true
}
```

- **`output`** holds the two outputs as one list, in the order the record holds them. A `text` entry is what the operation wrote on its `stream`, `stdout` or `stderr`, from the record's line `seq` through its line `through`, with nothing of its other output between them. A byte that is no UTF-8 reads as U+FFFD, and a terminal's escape sequences are kept.
- **`matching`** is a text, and with it the list holds only the chunks of output that hold that text, each as an entry of its own. A chunk is a line with its line end, a `\n` or a bare `\r`, or 8 KiB of a line that has none. The text is matched as it is written, but for the case of an ASCII letter: `error` finds `Error`. It is no pattern of any other kind. A result with no match is an empty list, and still says where the next starts.
- **A record holds [a bounded part of an output](#the-record-of-a-run)**, its start and its end. A `cut` entry says where the record stopped taking that output as it came, and a `left_out` entry stands where the record left a part out, with how many `chunks` and `bytes` that was. Both are in the list under `matching` too, so a search says what it could not read.
- **`next`** is the place to ask from next, and **`done`** is `true` once the result has reached the operation's end: `next` is then one past it. `cut` is as [`run_events` has it](#a-bounded-result): `null`, or how many entries the list holds and how many lines the record holds from `next` on. Ask again from `next` until `done` is `true` or `cut` is `null`. Where `done` is `false` and `cut` is `null`, the record holds no more of the output now: the run is in flight, or it did not end.
- **An operation the record does not hold** has an empty `output` to the record's end, and no tool error: a read from a place cannot tell it from an operation that has not started yet.

**What it returns is the record's own text, and the tool redacts nothing more.** The worker replaces each secret its run decrypted with `<redacted>` before the output is on the stream, wherever a command printed the secret in its own form, so a result holds `<redacted>` there too. [The secrets guide](../guides/secrets.md#where-plaintext-lives) says what that redaction does not replace: a credential lusid does not manage, a secret printed in another form than its own, as base64, or half on each output, and a file kept as it is under the secrets directory. A command that prints one of those puts it in the record, and so in a result of this tool, and in the context of the agent that called it. Keeping it out of what a command prints is the plan author's.

A record another version of lusid wrote is refused by its version, as `run_events` refuses it, before any of its output is read. So the tool returns nothing of a record from before the stream replaced every secret whole.

The tool refuses what `run_events` refuses, each as a tool error, and an `operation` that is no operation's name, before any machine is reached. It reaches the machine as `run_events` does, starts no run, and never waits on one.

### A call that reaches a dev VM

Six tools take `dev`: `plan_tree`, `plan_preview`, `runs_list`, `run_events`, `operation_output` and `change_set_apply`. A call of one with `dev` set to `true` reaches the machine's dev VM, and so does every call of `plan_rehearse` and of `dev_run_cancel`. A VM that is not running is booted first, and one that does not exist yet is made, from a cloud image lusid downloads. That can take minutes, and one client limits a call to 240 seconds. So the boot is the server's, and no call's:

- A call waits up to 180 seconds for the VM to be ready: booted, reached over SSH, and past the first-boot check of its image. It starts nothing meanwhile, and waits its turn to start a worker only once its VM is up.
- Where the VM is ready by then, the call goes on in it. The result of a reading tool and of `plan_rehearse` then holds `vm` as `up`.
- Where it is not, the call starts nothing, and says how the VM stands: `booting` where this machine's VM is booting, and `waiting` where its boot has not begun, since another VM of the session is booting.
  - A reading tool returns that as `vm`, with `null` under every other key the tool returns, and `plan_rehearse` with `run` as `null`. That is a result, and no tool error: nothing failed. Here `runs_list`:

    ```json
    { "cut": null, "next": null, "runs": null, "vm": "booting" }
    ```

  - `plan_preview` keeps no change set of such a call.
  - `change_set_apply` and `dev_run_cancel` answer with a tool error that says the same, and to call again. [`change_set_apply`](#change_set_apply) has what that means for its ask.
- The boot goes on, whatever becomes of the call. A later call waits on the same boot, for up to 180 seconds more. So call again until `vm` is `up`.
- A boot that fails is a tool error of the call that finds it, and the next call boots anew.
- One VM boots at a time in a session. The boot of a second machine's VM waits its turn, and a call for that machine returns `waiting` until its boot begins. A VM that is running waits its turn too: its boot is then the connection over SSH and the first-boot check.
- A boot hands the call that finds it up the session it opened into the VM. Where that session is gone by then, since the VM went down or was started again, the call is a tool error that says so, and that says to call again: the next call boots anew.
- The lock is the server's own. A `lusid` at a terminal that starts the same VM at the same instant is not kept apart from it.
- A server that ends while a VM is being made cuts that where it stands, as an `apply <machine> --dev` that is ended there does. A VM that has started goes on booting.

The commands are not so: `preview <machine> --dev` and the others boot their VM in the command, where a person watches.

### `change_set_apply`

`change_set_apply` applies one approved change set to one machine. Of the server's two tools that apply, it is the one that can reach a machine itself.

**What it applies.** The change set `plan_preview` returned in this session for that machine, named by its `digest`. The server keeps the change set itself, since a preview's result is text and no client could hand one back.

- It keeps the newest for each machine, and for each machine's dev VM. A later preview of the machine that succeeds takes its place.
- A digest the server does not keep for the machine is a tool error, and no run starts. So is every call after the server was started again, until a preview.
- The call names the machine too, with the same `dev` the preview was called with. A change set names no machine.

**A person is asked on every call**, in the dev VM too, and no run starts without their yes. Two asks stand in the way:

- **The client's.** The tool carries `_meta["anthropic/requiresUserInteraction"]`. The one client that knows it shows its permission prompt before every call, and denies the call in a run with nothing to answer the prompt. It hands the call to an application built on its SDK to approve, which is expected to show it to a person.
- **The server's own**, since a client that does not know that mark would ask nobody. The server answers the call with the protocol's `input_required`, which holds a form. The client shows the form to a person and sends the call again with the answer.

So a person may be asked twice for one call. The form says what the yes is to:

```text
lusid: apply a change set to machine "web"?
It is reached over SSH, at root@web-a.lan:22.
Change set sha256:9d3c…
2 of 14 atom(s) would change, 1 handler(s) would fire.
The atoms that would change:
added apt:curl
modified file:/etc/nginx/nginx.conf
A yes starts the apply, held to exactly this change set: it stops before any change that is not in it.
```

- Its second line says where the apply would run, as the machine's entry stands: this machine, the machine's dev VM, or the host it is reached at over SSH.
- It lists the key of each atom that would change, the first 4 KiB of them, and says how many it left out. For a preview of a part of the plan it names the selection.
- Below the keys it lists each handler the change set holds as [left owed](#canceling-a-run), under `The handlers left owed that it would fire:`, as `web/conf (left owed by the run 20261206-023643-123-apply)`, the first 4 KiB of them. A change set that holds such a handler and no change is one to apply: the apply fires the handler.
- Its one field is a box, `apply`, which comes unticked. Only a form accepted with `apply` set to `true` is a yes.
- A yes is good for one call: for that machine, reached as the ask said, that change set, and the ask it answers. An answer closes the ask it names, whatever else the call names and whatever becomes of the call.

Each of these is a tool error, and no run starts:

- a no, or a form that was dismissed or sent back unticked
- an answer to no ask the server has open: one it never made, one answered before, or one that a later ask closed, or a later preview of the machine that succeeded
- an answer that comes after `lusid.toml` changed how the machine is reached
- a client on a revision of the protocol before 2026-07-28, which has no `input_required`: the error names its revision

A client on revision 2026-07-28 or later that declares no `elicitation` in form mode is refused before any ask with the protocol's error for a missing capability, as the protocol has it, and with no tool error. No run starts. The error's code is `-32021`, its `data.requiredCapabilities` holds `elicitation` with `form`, and its message ends "No run was started.":

```json
{ "code": -32021, "message": "nobody can be asked through this client: it declares no `elicitation` in form mode, which is how the server asks a person. No run was started.", "data": { "requiredCapabilities": { "elicitation": { "form": {} } } } }
```

A client that is handed the form and never answers gets no run either.

**In a dev VM, the VM is up before anybody is asked.** With `dev` set, the call waits on the machine's VM as [A call that reaches a dev VM](#a-call-that-reaches-a-dev-vm) says, before it asks. A boot that failed, and a plan or a secrets directory whose `..` follows a symlink, are tool errors there too, with nobody asked. A VM that is not ready by then is a tool error that says it is booting, or waits for its boot, and to call again: nobody is asked, and no run starts. The call that brings the yes waits the same, so a VM that went down since the ask is a tool error too, and its yes is spent: call again for a new ask.

**What the ask does not hold.** It stops a mistake, and no more. A client may hand the server's form to its model, or to a hook that answers for the person, and the server cannot tell. Who may reach the machine is settled by the credentials that reach it, its SSH key and its `sudo`, which stay the operator's.

**What it returns.** The run's name, once the run has said it:

```json
{ "change_set": "sha256:9d3c…", "dev": false, "machine": "web", "run": "20261206-023643-123-apply" }
```

- The tool does not wait for the run. The run is its worker's own, and goes on when the call, the session and the server have gone: see [A run goes on without lusid](#a-run-goes-on-without-lusid). A server that ends at its client's going prints that section's line for the run, and exits `0`.
- Read the run with `run_events`, from `0` until its `ended` is set and its `cut` is `null`. A result holds none of what an operation printed, and `operation_output` returns that.
- Nobody watches the run. It stops before any change the change set does not hold, as `failed` with the kind `not-as-approved`, and `ended` lists each difference. An upgrade whose versions are not the approved ones stops it so, and `ended` names each package with the versions approved and the versions found. One whose newer version an apt install of the same epoch brought into apt's lists fails at the upgrade's own check instead, as a failed operation whose message names the package. An atom the preview called `Unknown` that turns out to change ends it as `needs-approval`. After any of these, preview again and apply that change set.
- **It deletes what the change set removes**, before anything else and with no ask of its own: the ask before the run lists each such thing first. Where what the run would remove is not what the change set holds, it stops before it removes or changes anything, as `failed` with the kind `not-as-approved` at epoch 1, and each difference is a `Removal`, a `NoRemoval` or an `OtherRemoval` of the thing's key. [`plan_rehearse`](#plan_rehearse) approves every epoch in the dev VM, and so removes there what the VM's set gives.
- **Where `sudo` asks for a password, the run waits for a person.** The call has returned by then, since it does not wait for the run: an apply by a worker that is not root asks as it starts, whatever its plan holds. `run_events` then says under `waits` what the run waits for and the command that attaches a terminal to it. With no password in ten minutes the run ends as `needs-approval`, with `ask` as `sudo-password` and nothing changed. The machine takes no other apply meanwhile, and `run_cancel` ends the wait. See [A step that needs root](#a-step-that-needs-root).
- One apply runs on a machine at a time. A second is a tool error that names the run in flight.

**A call its client canceled as it waits starts no run.** The call that brings the yes may wait: on its dev VM, and on its turn to start behind another call's worker.

- Canceled there, it stops waiting and starts nothing, and its yes is spent. A boot it waited on goes on. The protocol sends such a call no answer.
- A cancel is read until the call's turn comes, and no later. One that comes while the run is being started, or once the run has said its name, changes nothing: the run is its worker's own, and `runs_list` names it. [`run_cancel`](#run_cancel-and-dev_run_cancel) stops a run on the machine, and `dev_run_cancel` one in its dev VM.
- The wait for its turn has no bound of time: a clock does not spend a person's yes. So a client that only gives up on the call, and sends no cancel, leaves it to go on in the server. The run starts when its turn comes, and `runs_list` names it.

What reaching the machine stages is what `apply <machine>` stages, by each way in. On this machine the change set goes into lusid's cache directory, as a file only this user reads. It is removed once the run is over, or as the server ends where the run goes on.

### `plan_rehearse`

`plan_rehearse` rehearses a machine's plan: it applies the plan in the machine's dev VM, with nobody asked. It is a writing tool, and what it changes is in that VM alone. Where the plan stopped naming a file lusid made in the VM, the rehearsal [deletes that file](#what-the-description-stopped-naming) there, unasked too.

**What it reaches.** The dev VM lusid keeps for the machine on this machine, as [`apply <machine> --dev`](#--dev) does, and nothing else.

- It takes `machine` and `select`, and no `dev`. No argument picks a way in, and an argument the tool does not name is refused. The machine itself is never reached, whatever its entry holds.
- It carries the kind `writing`, and no `anthropic/requiresUserInteraction`. The server asks nobody, and a client asks about a call only as it asks about any tool.
- [`change_set_apply`](#change_set_apply) asks a person in the dev VM too. This tool is the one road by which an agent applies with nobody asked.
- **Nobody is asked only where the VM's `sudo` asks nothing**, which is every dev VM but one whose entry gives its login [a password](./lusid-toml.md#login_password). In that VM the rehearsal asks for the password as it starts, and waits ten minutes for a person to attach, with `lusid runs <machine> --dev <run>` on a terminal: `run_events` says so under `waits`. With no password it ends as `needs-approval`, with nothing changed, and `dev_run_cancel` ends the wait sooner. No tool carries a password, so an agent rehearses alone in a VM whose login has none.

**What it applies.** The machine's plan as it stands when the run starts, or the part of it `select` names, as [`--select`](#selecting-a-part-of-a-plan) names one. Each epoch is approved as it comes, as `apply <machine> --dev --yes` approves it, so the run is held to no change set.

**What it returns.** The run's name, once the run has said it:

```json
{ "machine": "web", "run": "20261206-023643-123-apply", "select": [], "vm": "up" }
```

- The tool does not wait for the run. The run is its worker's own, and goes on when the call, the session and the server have gone, as a run of `change_set_apply` does.
- Read the run with `run_events`, with `dev` set to `true`, from `0` until its `ended` is set and its `cut` is `null`.
- One apply runs in a VM at a time. A second is a tool error that names the run in flight.
- What reaching the VM stages is what `apply <machine> --dev` stages, the plan's secrets among it, for the VM's own key.
- A command the plan declares runs in the VM, with the VM's network and those secrets. What it reaches from there is the plan's own to answer for: lusid keeps the run in the VM, and not what the plan does there.

**Where the VM is not up.** The call waits on its VM as [A call that reaches a dev VM](#a-call-that-reaches-a-dev-vm) says, for up to 180 seconds:

- Where the VM is ready by then, the call takes its turn to start, starts the run and returns its name.
- Where it is not, the call starts no run, and returns how the VM stands, as `booting` or as `waiting`:

  ```json
  { "machine": "web", "run": null, "select": [], "vm": "booting" }
  ```

- A later call waits on the same boot, for up to 180 seconds more, and starts the run once the VM is ready and its turn has come. So call again until `run` holds a name.
- No run starts between two calls. A rehearsal applies the plan as it stands at the call that returns its name.
- The 180 seconds bound all that a call waits on before its run starts: its VM, and then its turn to start behind another call's worker. A call whose VM is up and whose turn does not come by then starts no run, and returns `run` as `null` with `vm` as `up`. The VM is the next call's to find, so call again.

  ```json
  { "machine": "web", "run": null, "select": [], "vm": "up" }
  ```

- A call its client canceled as it waits, on its VM or on its turn, starts no run. It stops waiting, and the boot goes on for the next call. The protocol sends such a call no answer.
- A cancel is read until the call's turn comes, and no later. One that comes while the run is being started, or once the run has said its name, changes nothing: the run is its worker's own, and `runs_list` with `dev` set names it. [`dev_run_cancel`](#run_cancel-and-dev_run_cancel) stops a run.
- A client that only gives up on a call, and sends no cancel, leaves it to go on in the server. Its run starts within the same 180 seconds or not at all, and `runs_list` with `dev` set names a run that started.

Each of these is a tool error, and no run starts. Every tool error the tool makes itself ends with the sentence "No run was started":

- a machine `lusid.toml` does not hold, and a text that is no name of a selection, each before any VM is booted
- a plan whose `..` follows a symlink, with [the error a check gives](#check), and a secrets directory whose `..` follows one, each before any VM is booted. A mistake a check finds for another cause stops no rehearsal: the run in the VM says it, as a run at a terminal does
- for an entry with no `remote`, a plan that reads a file a symlink leads to outside the project, which [the VM's mount](#--dev) does not hold, before any VM is booted. The error names the file and where it leads
- a plan that could not be read for what the run stages, for a fault of lusid's and no mistake of the plan, before any VM is booted
- a boot that failed, with the boot's error. [`--dev`](#--dev) has such errors: a program a VM needs is not found, QEMU ended before the VM was up, and each refusal of a VM that would mount the project. The next call boots anew
- a run that ended before it said its name, as beside an apply in flight in the VM, or over a session into the VM that is gone since its boot

Arguments that do not read are refused before the tool runs, with a tool error in the words of the protocol's library.

### `run_cancel` and `dev_run_cancel`

Two tools cancel a run that is in flight, by its name, as [`runs <machine> <run> --cancel`](#canceling-a-run) does. Which tool a call is of says where the run is, and so whether a person is asked:

| Tool | Reaches | Who is asked |
| --- | --- | --- |
| `run_cancel` | The machine itself: this machine, or the host it is reached at over SSH. | A person, on every call. |
| `dev_run_cancel` | The machine's dev VM, and nothing else. | Nobody. |

Each takes `machine` and `run`, and no `dev`. No argument picks a way in, and an argument a tool does not name is refused. So no cancel that asks nobody can reach a machine itself. Each is a writing tool.

**What a cancel does.** What [Canceling a run](#canceling-a-run) says of the command holds here:

- **Nothing is cut in the middle.** The probes or the operation the run has out run to their own end. The run starts nothing more, and ends as `aborted`.
- **The tool cannot end what is out.** The run may go on after the tool returns, for as long as its operation does. A command that never ends holds the run, and a second cancel changes nothing.
- **What the run changed stays changed.** A cancel that comes while a change is out lets the change end, and starts no handler that the change fires. That handler is left owed, and the next apply there fires it: one of `change_set_apply`, or of `plan_rehearse` in the dev VM. [Canceling a run](#canceling-a-run) has the rest. Once the run has ended, [`run_events`](#tools) names that handler's item in its `ended`, under `owed`, and so does this tool's `owed`.
- **A run that ends first ends as it would have**, as `succeeded` among it.
- A cancel sent twice is one cancel, so a call made again does no harm.

**What it returns.** How the run stands, once the cancel is written:

```json
{ "dev": false, "ended": null, "in_flight": true, "machine": "web", "owed": null, "owed_cut": null, "run": "20261206-023643-123-apply", "told": true }
```

- `told` is true where the cancel was written to the run, which was in flight then.
- The tool does not wait for the run to end. `ended` is null where the run has not ended as the tool returns, and else says how it ended, as a row of `runs_list` says it: for a run that was aborted, `stood` and `by` say where it stood and whether a cancel stopped it or something else did. `in_flight` is whether the run is in flight still.
- Read the run with `run_events` until its `ended` is set and its `cut` is `null`.
- `owed` is `null` where the run has not ended, a run that did not end among them, as `run_events` gives no `ended` for one. Else it names each item whose `on_change` handlers the run leaves owed, by its path, as [`run_events`](#tools) does in its `ended`: the tool reads the run's record once more for it, since the listing reads no record's middle. It is at most 8 KiB, and `owed_cut` says what was cut, as `cut` does, and is `null` for all of it.
- **A run that is over is told nothing.** `told` is false, `ended` says how the run ended, and nothing changes. `ended` is null there for a run that did not end, whose worker was killed or whose machine went down while it ran.

Each of these is a tool error, and no run is told to stop. Such an error ends with the sentence "No run was told to stop.":

- a `run` that is no run's name, before any machine is reached and before anybody is asked
- a run the machine keeps no record of
- a machine that was not reached
- a run that is over, where the read of how it ended failed, or of what it leaves owed

Two tool errors do not end so: the one that says the run was told to stop and that the read of how it stands failed, and the one that says the run was told, has ended and that the read of what it leaves owed failed.

What reaching the run stages is lusid's worker, and nothing else: no plan and no secrets. The worker is started twice, once to write the cancel on the run's road and once to read the machine's listing of its runs, and a third time for a run that has ended, to read its record for what it leaves owed. `dev_run_cancel` waits on its VM before each of those starts, as [A call that reaches a dev VM](#a-call-that-reaches-a-dev-vm) says. A VM that is not ready by then is a tool error that says so, and to call again: it is the one that says the run was told, where the cancel was written first. A VM made for the call holds no run.

**`run_cancel` asks a person on every call**, and no run is told to stop without their yes. The run may be one the operator started at their own terminal. The two asks are those of [`change_set_apply`](#change_set_apply): the client's, by `_meta["anthropic/requiresUserInteraction"]`, and the server's own form, by the protocol's `input_required`. The form says what the yes is to:

```text
lusid: cancel the run 20261206-023643-123-apply of machine "web"?
It is reached over SSH, at root@web-a.lan:22.
A yes tells the run to stop. It cuts nothing in the middle: what the run has out runs to its own end, the run starts nothing more, and it ends as aborted.
What the run has changed stays changed, and a handler that its last change fires may be left owed: the next apply fires it.
```

- Its one field is a box, `cancel`, which comes unticked. Only a form accepted with `cancel` set to `true` is a yes.
- A yes is good for one call: for that run of that machine, reached as the ask said, and the ask it answers. An answer closes the ask it names, whatever else the call names. One ask is open for a machine at a time.
- The server does not look for the run before it asks. A yes to a run that is over, or that the machine keeps no record of, tells no run to stop.
- A no, a form that was dismissed or sent back unticked, an answer to no ask the server has open, an answer that comes after `lusid.toml` changed how the machine is reached, and a client on a revision before 2026-07-28 are each a tool error.
- A client on revision 2026-07-28 or later that declares no `elicitation` in form mode gets the protocol's error `-32021`, as for `change_set_apply`, and its message ends "No run was told to stop.".

**`dev_run_cancel` asks nobody.** It carries the kind `writing` and no `anthropic/requiresUserInteraction`, as [`plan_rehearse`](#plan_rehearse) does. An agent may apply in a dev VM with nobody asked, and so may stop what runs there. It cancels any run in the VM, one that `change_set_apply` started with `dev` set among them.

### A bounded result

A reading tool's result holds one list, and the list's JSON is at most 24 KiB, 24,576 bytes. `cut`, beside the list, says whether that is all of it:

- `null`: the list is whole.
- `{ "returned": 140, "total": 400 }`: the list was cut. It holds the first 140 of 400 items.

The cut falls at a whole item, so the list is always valid JSON. An item that is over the bound by itself is left out with every item after it, so `returned` can be `0`. The bound is on the list alone: the result carries it twice, as structured content and as text. `machines list --json` prints every machine, whatever their number.

An entry of `plan_preview` holds a text that can be of any length: an atom's `change` and its `left_offline`, or a handler's `operations`. So does an entry of `run_events`, a `change`, a `state`, a `left`, an `operations` or an `error`, its `ended`, the `message`, and a row of `runs_list`, its `plan` and its `unread`. Such a text is cut to its first 4 KiB, 4,096 bytes, counted as the JSON string it makes, so that no text puts an entry over the list's bound by itself. The `shortened` beside it then names the text that was cut and gives its whole length:

- `[]`: the text is whole.
- `[{ "field": "change", "bytes": 51234 }]`: `change` holds the first of a text of 51,234 bytes.

An entry's `key`, `paths`, `item` and `atoms` are names, so they are never cut. An entry they put over the bound is left out, as above.

The `digest` and the `counts` of `plan_preview` are no part of its list. They are of the whole change set, however many entries the list was cut to.

The `set_holds_unnamed` of `plan_preview`, and a `SetHoldsUnnamed` entry of `run_events`, hold six lists of keys, `forgotten`, `waiting`, `left`, `named_to_forget`, `held_by_others` and `removing`. Each is cut at a whole key to 1 KiB, 1,024 bytes, and `forgotten_cut`, `waiting_cut`, `left_cut`, `named_to_forget_cut`, `held_by_others_cut` or `removing_cut` then holds `returned` and `total`, and is `null` for a whole list. In `plan_preview` what they take comes out of the 24 KiB of `entries`, so the result is no longer for them, and so does what its `would_be_left` takes, which is cut the same way.

A row of `runs_list` whose `selection` is over 4 KiB holds no name of it: a name is whole or it is no name, so the list is left out whole, and the row's `shortened` holds `selection` and its length. So no row is over the bound by itself, a list that was cut holds a run, and its `next` is always a cursor that moves on.

`run_events` is read from a cursor, so its bound holds four things more:

- The `events` and the `ended` beside them are at most 24 KiB together.
- A call makes entries of no more of the record than a window of 96 KiB, 98,304 bytes, of its lines from the cursor, and of the first of those lines whatever its length. The worker reads the record through on its own machine, and writes that window and the few lines past it that say how the run ended. So the list ends where it is full, or where the window does, and it can end in the middle of an operation's output. Its `cut` is not the one above, since a read that stops there does not count the entries past it:
  - `null`: the list goes to the record's end.
  - `{ "returned": 15, "lines_left": 8986 }`: the list holds 15 entries, and the record holds 8,986 lines from `next` on, which is where to ask for the rest. A run in flight writes more.
- No entry keeps the cursor from moving on. An entry over 8 KiB, 8,192 bytes, by itself is returned as a `TooLong` entry, which holds the event's name and the length its entry would have.
- The `differences` and the `owed` of `ended` are at most 8 KiB together, the differences first. Each is cut at a whole item, and `differences_cut` or `owed_cut` then holds `returned` and `total`, as the `cut` of every other tool does, and is `null` for all of them. [`runs <machine> <run> --json`](#runs-machine) holds every one.

`operation_output` is read from a place in the record, as `run_events` is from its cursor:

- The `output` is at most 24 KiB.
- A call reads no more of the record than the same window of 96 KiB of its lines, whatever they hold, with `matching` too. A line of the record is longer than the text it holds, so a result of short lines ends where the window does, with room left in its list. `cut` is as for `run_events`, and its `lines_left` counts the record's lines of every kind.
- No chunk keeps the place from moving on. One chunk that is over 12 KiB, 12,288 bytes, as the JSON string it makes, is cut to its first 12 KiB, and its entry's `shortened` is then the chunk's whole length. It is `null` for every other entry. A chunk of plain text is under that bound: one over it is mostly bytes JSON escapes, bytes that are no UTF-8, or a short secret the stream replaced.

A tool error is one text, and it is at most 4 KiB, 4,096 bytes, counted as the JSON string it makes. A longer one holds its first and its last part, the last being at most 1 KiB, with a line of its own between them that says what was left out there:

```text
the run failed (plan): plan.lusid:8:14: Failed to convert plan item to resource: Failed to parse parameters for resource: Discriminator field "state" had unexpected value "xxxx
[cut: 36311 of the 40267 bytes of this error were left out here]
xxxx"; expected one of: ["sourced", "linked", "present", "absent"] (lusid-apply exited with code 1)
```

- Both numbers count bytes of the text. The line's own bytes count within the 4 KiB.
- An error that ends with a sentence of its tool's own, as "No run was started.", ends with it still.
- A tool error the protocol's library makes for arguments that do not read is cut the same way.
- The server's log on stderr holds every tool error of the server's own whole, at the level `warn`.
- A protocol error is not cut: each one the server answers with holds a message of a fixed length.

## Output

What an `apply` or a `preview` writes, and where. [`runs <machine> <run>`](#runs-machine) writes a run the same way, one that is over or one in flight, in each of the three modes:

| Mode | When | Stdout | Stderr |
| --- | --- | --- | --- |
| TUI | Stdout is a terminal, with neither `--no-tui` nor `--json`. | The terminal UI. | lusid's log, held while a screen is up, as [lusid's own log](#lusids-own-log) says. |
| Plain log | Stdout is not a terminal, or `--no-tui`. | Nothing. | A digest, one line per event. The worker's stderr. lusid's log. |
| JSON | `--json`, whatever stdout is. | The worker's event stream, and nothing else. | The worker's stderr. lusid's log. |

A line of the plain log that is about an atom names it by its [key](./resources.md#keys), then by what the plan asks of it:

```
[probe] file:/etc/motd FilePresent(/etc/motd)
[failed] command:web/migrate Command::Install(...): <error>
run failed (operation): command:web/migrate Command::Install(...): <error>
```

An operation is named by its epoch and its place in it, as `op 0.1`, and an epoch of operations by its number, as `[epoch] #0`. A resource epoch is counted from `1` on every line that gives one, as `[epoch] #0 (resource 1 phase change)` and `[epoch 1 ready]`, though the stream counts it from `0`.

A run of [a part of the plan](#selecting-a-part-of-a-plan) has a `[selection]` line before its first probe, which names the selection and counts what it covers.

A run told [a side](./lusid-toml.md#side) has a `[side]` line before its first probe, an apply as a preview does. It names the side the run applies, and counts the atoms it leaves to the other and those of the plan:

```
scheduled 2 resource epoch(s)
[side] the machine's side: 3 atom(s) left to the user's side, of the plan's 7
[probe] apt:curl Apt(curl)
```

No atom that is left has a line after it. The terminal UI shows each as `left to the user's side`, or `left to the machine's side`, from before the first probe on, and its detail says which side the run applies. A run told no side has no such line. On Windows every preview and apply has one, since the rights lusid is started with say its side.

A run says which `on_change` handlers it owes, each by its item's path:

```
[owed] the on_change of web/conf, db
[settled] the on_change of db
run aborted at epoch 1, before its operation 1.1: it was canceled
[left owed] the on_change of web/conf
```

- `[owed]` comes once the run is to make a change that fires the item's handlers, ahead of that change's first operation, and `[settled]` once every operation that ran for the item has ended well.
- `[left owed]` is the log's last line of a run that ended with a handler still owed: the run was canceled, failed or needed approval between the change and the handler, or the handler's own operation failed. A run that succeeded has the line too where it carried a handler in and did not fire it: its selection left the item out, or it applied a change set. It comes after the final event's line. For a run with no final event, as one whose worker was killed, it comes after the line that says so.
- The next apply fires a handler that the apply before it left owed: [Canceling a run](#canceling-a-run) says what becomes of each handler.

An apply says what it carried in from the apply before it, before it reads its plan. Here it fires one handler, and carries one of another plan file on:

```
[carried in] the on_change of web/conf (left owed by the run 20261206-023643-123-apply), db (left owed by the run 20261205-101500-000-apply) of the plan file plans/db.lusid
[epoch 1 ready] 2 atom(s), 0 changed, 1 handler(s) pending, owed: the on_change of web/conf (left owed by the run 20261206-023643-123-apply)
[settled] the on_change of web/conf
```

An apply of a plan whose item has lost its `on_change` drops what it carried in for it, once the plan is read:

```
[carried in] the on_change of web/conf (left owed by the run 20261206-023643-123-apply)
[dropped] the on_change of web/conf (the item has no on_change now): owed no longer
```

An apply that cannot read the record before it carries nothing in, and says so in the `[carried in]` line's place:

```
[not read] the record of the run 20261206-023643-123-apply, for what it left owed: it is of stream version 51, and this worker reads version 52. Nothing is carried in from it, and what it left owed is forgotten
```

- `[carried in]` names each item whose handlers are owed, with the run that left it, and the plan file of one that another plan file's run left. An apply that carried nothing in has no such line.
- `[dropped]` names each item the plan gives no handlers to fire now, with why.
- An epoch's `[epoch N ready]` line names each handler it shows that is owed.
- `[not read]` names the record the apply could not read, and says that what it left owed is forgotten.
- A worker killed between a handler's end and its `[settled]` line leaves a handler named as owed that ran.

An operation's output is a line for each chunk, `[op 0.1]` for its stdout and `[op 0.1 err]` for its stderr. The stream holds [a bounded part of an output](#the-record-of-a-run), and of one that printed more the log says where it stops and how much was left out before its end, as the TUI does in the operation's pane:

```
[op 0.1 cut] stdout past here is left out, but for its end, which comes when the operation ends
[op 0.1 left out] 538805 byte(s) of stdout were left out, in 90152 chunk(s), and its end follows
```

An apply that changes a package says which versions it moved, in `[versions]` lines: one that counts the packages before the run's first package change, and as the run ends one that counts them again, with a line for each package that differs.

```
[versions] apt: 1902 package(s) installed before the run's first package change
[versions] apt: 1904 package(s) installed as the run ended, and 3 differ from before its first package change
[versions] apt: curl:amd64 8.14.1-2+deb13u1 -> 8.14.1-2+deb13u2
[versions] apt: lib-a:all added at 1.0
[versions] apt: old:all gone, was at 1.0
```

- The lines are read off [the two version lists in the run's record](#the-versions-before-and-after). The log names each package whose version differs between the two, with both versions, and each package that was added or is gone. It never prints a whole list.
- A package of apt's is named with its architecture, as dpkg holds it.
- The terminal UI shows the same in a pane named `versions`, from the second list on: as many packages as fit a quarter of the screen, then a count of the rest.
- An apply that finds every package as wanted, and a preview, have no such line. A run whose second list could not be read has the first line alone.

A preview or an apply whose plan file is another than the one that last wrote the machine's [managed set](./lusid-toml.md#set) says so in a line, with the set and both plan files, before its first probe:

```
[set] the set wormfarm was last written by the plan file plans/web.lusid, and this run's plan file is plans/db.lusid: two descriptions were given one set's name, or the plan file moved
```

- The run is refused nothing. A preview leaves the set as it was. An apply goes on and writes its own plan file's name into the set, so its next run has no such line.
- Where the plan file moved or was renamed, the line is all there is to it. Where two entries that are meant as two descriptions write one `set`, give one of them another name before an apply.
- A run on a machine with no set, and one whose set names its own plan file, has no such line.

### What the description stopped naming

On Windows the machine's sets are in `lusid\sets` under `%ProgramData%`, where this section says `/var/lib/lusid/sets`. They are the administrators' to write, where it says root's, and no removal starts `sudo`.

A preview or an apply also says what the machine's set holds that the description has stopped naming, before its first probe: a line for the things lusid only found or changed, a line for the things lusid made that wait, a line for the things lusid made that it leaves, a line for the things the plan names to forget, a line for the things another set of the machine still holds, and a line for the things an apply removes. Each key is with the path of the item that declared it.

```
[set] the description stopped naming 1 thing(s) lusid found or changed, which an apply forgets and leaves on the machine as lusid last left them: file:/etc/motd (web/motd)
[set] the description stopped naming 1 thing(s) lusid made, which stay on the machine and in the set, and wait on an undo their type has not built, or one a machine that is not booted cannot make: flatpak:org.gnome.Maps (web/maps)
[set] the description stopped naming 1 thing(s) lusid made and leaves, which stay on the machine as they are, and which an apply drops from the set, so lusid tracks them no longer: user:deploy (web/deploy)
[set] the plan names 1 thing(s) to forget that its set holds, which stay on the machine as they are, and which an apply drops from the set, so lusid tracks them no longer: file:/etc/kept.conf (web/kept)
[set] the description stopped naming 1 thing(s) another set of the machine still holds, which an apply drops from this run's set and never removes: file:/etc/issue (web/issue), held by the set wormfarm-nas
[set] the description stopped naming 1 thing(s) lusid made, which an apply removes once that is approved, in this order: file:/etc/old.conf (web/old)
```

- **A user's own run reads the machine's sets too.** For an entry with [`side = "user"`](./lusid-toml.md#side) the set is the user's own, and a thing a set in `/var/lib/lusid/sets` still holds is listed as held by that set, as `held by the set wormfarm (the machine's)`, and never removed.
- **A thing lusid found or changed is never removed.** An apply forgets it: it drops the thing from the set, and the thing stays as lusid last left it. A preview lists what an apply would forget, and writes nothing.
- **A file or a directory lusid made is removed by an apply, once that is approved**: by a yes to its ask, by `--yes`, or by the change set it is held to. Its type's [undo](./resources.md#a-types-undo) removes it. The apply makes each removal before its first probe of the plan, so before every addition, and its log has a line for the ask, for the removal's operations and for what came of it:

  ```
  [removals ready] 1 of 1 thing(s) the description stopped naming are there to remove: file:/etc/old.conf: File::Remove(path = /etc/old.conf)
  [epoch] #0 (removal, before the first resource epoch): 1 operation(s)
  [op] 0.0 start
  [ok] op 0.0
  [removal] removed file:/etc/old.conf (web/old), which lusid made and the description stopped naming
  ```

  - **Nothing is removed that no ask showed.** The ask's event names every thing it removes, however many, and so does the `[set]` line before it. The TUI's pane shows as many as it has rows for and counts the rest, as it does for an epoch's changes. `--yes` answers the ask itself, and `--step` shows it on the TUI, before the first epoch's prompt. With nobody there the run ends as one that needs approval, and after a no as aborted, each with nothing removed. An apply held to a change set asks nothing: its change set showed each removal, and it makes exactly those, see [Approving an apply](#approving-an-apply).
  - **A file that is not what lusid wrote is left.** lusid keeps in the set what it last wrote of each file, and deletes only a file that is still that. One you edited since, or put by hand at a path the set names as made, stays as it is, with nothing asked: the run says `[removal] left ...` and drops it from the set, so lusid tracks it no longer. A file with a secret's content is held to the same rule, by a digest that only root reads: see [A type's undo](./resources.md#a-types-undo). A preview says `[removal] would leave ...`, and its change set holds no removal of such a file. Where nothing else is to apply, `lusid apply` on a terminal starts no apply, so the file stays in the set until an apply runs, as one under `--yes` does.
  - **A directory is removed only when empty.** One that holds anything the same apply does not remove stays with all it holds, with nothing asked: the run says `[removal] left ...` and drops it from the set, as it does for a file that is not what lusid wrote. So does a link or a file at a directory's path. A directory dropped together with the files lusid made in it is removed with them. See [A type's undo](./resources.md#a-types-undo). A preview says `[removal] would leave ...`, and its change set holds the removal of a directory only where an apply would make it.
  - **A thing is removed before what it required**, as the apply that last applied each read the plan, and a directory after every thing the apply removes under it. Each removal ends before the next starts, and a run that stops in the middle leaves the rest in the set for the next apply.
  - **A removal fires no `on_change`.** The item that held it is gone from the description.
  - **Nothing at the path is nothing to do.** The run says `[removal] nothing was there to remove at ...` and drops the thing from the set, with nothing asked.
  - **A thing another set came to hold while the run started is left**, with a `[removal] left ...` line that names the set. The apply reads every set again once no other apply can write one, and deletes only on that reading.
  - **A file whose item had `sudo: true` is removed under `sudo`**, so the run asks for [the password `sudo` wants](#a-step-that-needs-root) as it starts, though nothing the description names needs root. Where `sudo` grants nothing, the run ends before anything is probed or removed, and its message names what it was to remove.
  - **A preview removes nothing.** It lists what an apply would remove, reads what is at each, and its change set holds the removal of each thing that is there and is still what lusid wrote, on a `[would remove]` line. One it would leave is on a `[removal] would leave` line.
- **A user, a group, a git checkout and a command lusid made are left.** lusid never removes one because the description stopped naming it: a user's home and a checkout's working tree may hold what lusid did not write. The thing is still on the machine as it is. An apply drops it from the set with nothing asked, as it forgets a thing lusid found, so lusid tracks it no longer and the next run says nothing of it. A preview lists what an apply would leave so, writes nothing, and its change set holds no entry for one. To have a user or a group removed, keep its item with `state: "absent"`.
- **A thing whose key the plan names to forget is left, whatever its type and whatever lusid did first to it.** A plan file's [`forget`](./plan-syntax.md#keys-to-forget) lists such keys. An apply drops each from the set with nothing asked, reads nothing of the thing and runs nothing for it: a file lusid made is not removed. One that another set of the machine still holds is in the line of what another set holds, with the set's name, and is dropped the same way. A preview lists what an apply would drop, writes nothing, and its change set holds no entry for one. A key the plan names to forget that the set does not hold has no line.
- **An apt package lusid installed is removed, never purged**, with the packages its install added that nothing left needs. Its configuration files stay. apt removes every package that needs it too, and the ask and the preview show each. Where one of them is a package the description still wants installed, or one another set of the machine holds, the run is refused by a message that names it, and that removal is not made. See [A type's undo](./resources.md#a-types-undo).
- **A pacman or an aur package lusid installed is removed likewise**, by a pacman remove that names each package it takes. pacman keeps a configuration file that was changed as `<file>.pacsave`.
- **A flatpak remote lusid added is kept while something installed comes from it.** Its delete is never forced, so the removal reads what flatpak lists as installed from it first. Where an application or a runtime still comes from it, the run says `[removal] kept ...`, with nothing asked and nothing run, and the remote stays on the machine and in the set until an apply finds nothing does. A system remote a package ships is left and dropped from the set. See [A type's undo](./resources.md#a-types-undo).
- **A thing whose undo a machine that is not booted cannot make stays**, on the machine and in the set, and every run that reads it says so until a run on the booted machine removes it: a pacman and an aur package, a Homebrew package, a setting of macOS, a launchd job, a value of the Windows registry, a scheduled task, a Windows service, a winget package, a flatpak, a flatpak remote, a container and a unit of a user's own instance. Every type has an undo.
- **A thing another set of the machine still holds is never removed**, whatever lusid did first to it. Two entries of one machine that name two sets may each declare it. An apply drops it from this run's set, and it stays on the machine for the other description. The line names each set that holds it, so a set nothing writes any more, which holds its keys for good, shows here. A preview lists what an apply would drop.
- **Every run reads all the sets of its machine** for that, before its first probe. One that does not read as a set of its file's name, is no real file of root's alone to write, or is a `.json` file there under no set's name, refuses the run by its file's name, with nothing probed and nothing written: mend it, or move it out of `/var/lib/lusid/sets` if no description writes it any more.
- **The whole description is read, whatever `--select` names.** A thing the description still names is never listed. A run of a part lists, forgets and removes only the things declared at a path under its selection, so name a path above a dropped item, as the plan call that held it, or run the whole plan. A name that is the dropped item itself names nothing, and is refused.
- **A machine with no set yet** has one line in place of the six, and the apply then makes the set:

  ```
  [set] the machine holds no set of this run's name, so nothing the description stopped naming is known: nothing is forgotten, and nothing waits on an undo
  ```

- A run whose set holds nothing the description stopped naming has no such line.

A run whose description names none of the things its set records as made by lusid is refused, a preview and an apply alike. A description emptied by mistake reads so, and a removal would then take everything lusid made on the machine:

```
run failed (plan): plans/web.lusid: the plan names none of the 1 thing(s) that its managed set records as made by lusid and that it does not name to forget, as a description emptied by mistake would: apt:curl (web/tools). A run that would remove every thing lusid made is refused: nothing was probed, nothing is forgotten, and the set is as it was. There are two roads out. To have a thing removed, keep its item and say so in it, as a file's `state: "absent"` does. To have lusid leave a thing and forget it, name its key in the plan file's `forget`, a list of keys beside `setup`, as `forget: ["apt:curl"]`
```

- **Nothing is probed or forgotten, and the set is not written.** The set is as it was, and no `[set]` line of what the description stopped naming is written. What an earlier apply left owed stays owed. The run exits `1`.
- **Every thing lusid made counts**, whatever its type, one that lusid would leave on the machine among them, as a user, and one that another set of the machine still holds too: the message names that set. A thing lusid only found or changed never counts, so a set that records nothing as made refuses nothing.
- **One thing lusid made that the description still names is enough** for the run to go on.
- **A thing whose key the plan names to forget does not count**, as a thing dropped or as a thing kept, whether another set holds it. A plan that names each made thing it dropped in a [`forget`](./plan-syntax.md#keys-to-forget) goes on, and leaves each. One that names some of them is held against the rest: it is refused where no made thing is left that it still names.
- **A run of a part** is refused only where the things declared under its selection are every thing lusid made in the set.
- **There are two roads out.** To have a thing removed, keep its item and say in it that the thing is to go, as a file's `state: "absent"`. To have lusid leave a thing and forget it, name its key in a plan file's [`forget`](./plan-syntax.md#keys-to-forget). A type that has no such word in the item has the second road alone.
- **Nobody is asked for a password first.** The run is refused before it authenticates to `sudo`.

A run that is told to stop says so in a line, as it is told, and by what, a cancel or a signal to its worker:

```
[told to stop] by a cancel: the run starts nothing more once what it has out has ended
```

- The line comes while what the run has out still runs, so before that operation's `[ok]` line.
- It says nothing of how the run ends. Above `run aborted`, the run stopped. Above any other ending, the word came too late.

The plain log ends with one line that starts with `run `, which says how the run ended.

### The record of a run

The worker keeps the stream of every `apply` and `preview`, and of every parse an MCP tool starts, in a file on the machine it runs on, whatever the mode: the run's record. It holds the lines `--json` prints, so it says what the run was, when it began and ended, what it changed and how it ended.

| Way in | The records are in |
| --- | --- |
| This machine | `~/.local/state/lusid/runs` on this machine, or `/var/lib/lusid/runs` where lusid runs as root |
| Over SSH | `/var/lib/lusid/runs` on the machine, readable by root alone |
| The dev VM | `/var/lib/lusid/runs` in the VM where [the worker there is root](#--dev), and else `~/.local/state/lusid/runs` of the VM's login |
| [Into a root](#--root-dir) | On this machine, never in the root: [The record of a build](#the-record-of-a-build) |

- On a Mac the first is `~/Library/Application Support/lusid/state/runs`, or `/Library/Application Support/lusid/runs` where lusid runs as root, and no `XDG_STATE_HOME` is read there.
- On Windows the first is `%LOCALAPPDATA%\lusid\state\runs`, for an administrator's run as for a standard user's, and no `XDG_STATE_HOME` is read there. A run refuses the directory by its name where an account other than its own, the system and the administrators holds any right to it.
- A set `XDG_STATE_HOME` moves the first, and the third where the worker there is the VM's login, to `$XDG_STATE_HOME/lusid/runs`. An empty one counts as not set, and one that is no absolute path fails the run, naming the variable.
- A record is named for its run: `20261206-023643-123-apply.jsonl` is an apply that began at 02:36:43 UTC on 6 December 2026. The names sort as the runs began. A record named ahead of the machine's clock holds every later name ahead of it until the clock passes it: remove every record named ahead to mend it sooner.
- The newest 100 applies are kept, the newest 100 previews and the newest 100 parses. A run drops the oldest of its own kind beyond that, so no preview drops an apply's record. The record of a run in flight is never dropped.
- A record holds a bounded part of what each operation printed, on its stdout and on its stderr apart. The first of an output is kept as it comes, up to 1 MiB counted with 128 bytes more for each chunk, which is a line or 8 KiB of one. Of an output that prints more, the record says where it stops, `OperationApplyOutputCut`, and holds the end: the last 256 KiB, counted the same way, behind `OperationApplyOutputLeftOut`, which says how many chunks and bytes are in no record. The bytes are counted as a record would hold them, so what is no UTF-8 counts as the U+FFFD it is written as, three bytes for as little as one. The end is written when the operation's output ends. [`lusid-apply`](../../lusid-apply/README.md#what-the-stream-holds-of-an-output) has the rest.
- Only the user the worker ran as can read a record. It holds each change in full, and what it may hold of a secret is in [the secrets guide](../guides/secrets.md#where-plaintext-lives).
- A run whose record cannot be kept fails before it reads the plan, and exits `2`. The error names the directory, the record whose name stands in the way of the run's, or the variable of the environment at fault.
- Where a write to a record fails mid-run, the record ends there and holds no final event, and the run ends as one whose record cannot be kept. A final event that was written and then could not be synced to the disk may stay in the record.

[`runs <machine>`](#runs-machine) lists a machine's records, and shows one or follows its run. [`lusid-apply`](../../lusid-apply/README.md#the-record) has the rest.

#### The versions before and after

An apply that installs, upgrades or removes a package, or refreshes apt's lists or Homebrew, leaves two version lists in its record: every package the package manager holds as installed, each with its version, once from before the run's first package change and once from after its last. Each is one line of the record, the event `VersionList`.

```json
{"VersionList":{"manager":"Apt","taken":"Before","packages":{"adduser:all":"3.152","curl:amd64":"8.14.1-2+deb13u1"}}}
```

- **Which packages.** apt's, as `dpkg-query -W` gives them, each named with its architecture, pacman's, as `pacman -Q` gives them, a package from the AUR among them, Homebrew's, as `brew list --versions --json` gives them, its formulae and its casks, and winget's, as `winget dscv3 package --export` gives them. Flatpak apps and container images are in no list.
  - apt's list holds every package dpkg holds at a version and has not removed, one that an install or an upgrade left part done among them, at that version. So a package that a failed upgrade left part done shows at the version dpkg holds for it, and never as gone. A package that was removed with its configuration files left is in no list.
  - A package that changes its architecture, as from `all` to `amd64`, shows as one package gone and one added.
  - A package of Homebrew's is named with its kind, as `formula/docker` and `cask/docker`: one name can be both. The name is Homebrew's own, with no tap, whatever name an item wrote. Homebrew keeps a formula's older version beside the one an upgrade installed until something cleans it up, and lusid has `brew` clean up nothing after an install or an upgrade. One refresh may: Homebrew runs `brew cleanup` itself as a [`brew-refresh`](./resources.md#resourcebrew-refresh) item migrates a formula that became a cask. So a package that is there at several versions shows each of them, with a space between: a formula that an upgrade moved shows as `formula/xz 5.8.4 -> 5.8.4 5.8.5`. The versions are in the order of their text, which is not the order of their age, and the list does not say which one is linked. A cask's version is the one Homebrew recorded as it installed the cask: an application that updates itself stays at that version in the list.
  - A package of winget's is named by its id in winget's own source, as `Git.Git`. The list holds each installed program winget matches to a package of that source, the machine's and those of the user the run is started as, together: it does not say whose a package is, in a standard user's run or in an administrator's. A program winget's source does not know is not in it. A version is the installed one as winget names it, which for some packages rests on winget's copy of its source's index: where that copy changes between the two lists, such a package's version may differ though the package did not change. See [`@resource/winget`](./resources.md#resourcewinget).
- **Which runs.** An apply that comes to an operation of apt's, of pacman's, of Homebrew's or of winget's: an install, a removal, the upgrade of an [`apt-upgrade`](./resources.md#resourceapt-upgrade), a [`brew-upgrade`](./resources.md#resourcebrew-upgrade), a [`pacman-upgrade`](./resources.md#resourcepacman-upgrade) or a [`winget-upgrade`](./resources.md#resourcewinget-upgrade) item, whose two lists differ in the packages it upgraded and in each it added, the update of an [`apt-refresh`](./resources.md#resourceapt-refresh) item, which changes no package, and the refresh of a [`brew-refresh`](./resources.md#resourcebrew-refresh) item, whose two lists differ only where Homebrew migrated a package as it refreshed. An apply that finds every package as wanted takes no list, and neither does a preview, which changes nothing. An apply that only removes a package takes both. An apply whose first such operation changes no package, as an `apt-get update` that fails, takes two lists that are equal.
- **When.** The first is taken just ahead of the run's first operation of that manager's, so after every ask the run waited at before it. The second is taken as the run ends, however it ends: a run that failed or was canceled after a package changed holds both, so its record says what it did.
- **A `pacman` item's install** [upgrades the machine first](./resources.md#resourcepacman), so the two lists differ in every package that upgrade moved, none of which a change named. An `aur` item's install does not.
- **Into a root**, an apply takes both lists as on a booted machine: each is read from the root's own package database.
- **On a Mac**, the reading needs a `jq` and a Homebrew that lists as JSON: [`@resource/brew`](./resources.md#resourcebrew) says which. Without one of them the list cannot be read.
- **On Windows**, the reading is one more `winget`, which opens winget's own source as every `winget` lusid starts does. It is [started again](./resources.md#resourcewinget) where it starts in the same millisecond as another, or exits with 0x80071130 as one may that reads while winget's source is brought up to date. It reads the source's files for each package it lists, and downloads those winget's cache lacks. Where winget cannot open or search that source, or a download fails, the list cannot be read.
- **A list that cannot be read** fails the run, with exit code `2`. Before the first operation, nothing of that package manager's is started. After the last, what the run changed stays changed, and the record holds the first list alone. A run that had already failed or stopped keeps its own ending and exit code.
- **Its size.** A list is one line that holds a name and a version for each installed package, about 40 bytes each: about 70 kB on a Debian desktop with 1,900 packages. The 100 applies kept hold two each at most.
- Nothing is read from what an install printed.
- To read what a run moved: [`runs <machine> <run>`](#runs-machine) prints the `[versions]` lines of [the plain log](#output), and with `--json` the two lines themselves.

#### The record of a build

The record of a run [into a root](#--root-dir) is kept on the machine that ran lusid, and is never written in the root: an image holds no record of its build.

| lusid runs as | The records of the builds of the entry `<machine>` are in |
| --- | --- |
| root, with no `XDG_STATE_HOME` | `/var/lib/lusid/builds/<machine>/lusid/runs` |
| any user, with `XDG_STATE_HOME` set and not empty | `$XDG_STATE_HOME/lusid/builds/<machine>/lusid/runs` |

- Every build of one entry is there, a preview and an apply, into whatever root, in the order the builds began. A record does not say which root it was built into.
- It is a file you read: no command of lusid lists or shows a build's record, and [`runs`](#runs-machine) reads none.
- The newest 100 applies and the newest 100 previews of each entry are kept. A build counts against no run of this machine's own.
- lusid makes `builds`, `<machine>` and the `lusid` in it for its user alone, mode `0700`, before it enters the root. Where one is there and is not a directory of that user's alone, or cannot be made, the build is refused by name with the root untouched, and exits `1`.
- The worker writes each line as the run goes, through a bind of that directory onto the run's `/run`. So a build that was killed leaves its record there, with no final event.
- A build that stops between a change and the `on_change` that change fires leaves that handler unfired, and its record names the handler as owed: `HandlersOwed` holds the item's path, and no `HandlersSettled` after it does. The plain log of the build ends with a `[left owed]` line for it. No later build fires it: run the handler in the root by hand, or build a fresh root.
  - A handler that only acts on what is running, as a unit's restart, is never owed in a build: it is [nothing to do](./resources.md#offline) there, and the machine starts its units at its boot.
- One apply of an entry at a time, on one machine as one user: a second is refused while the first is in flight, with exit `2`, and changes nothing in its root. To build one entry twice at once, give each job its own `XDG_STATE_HOME`.
- Two projects that hold an entry of one id share its directory.

### lusid's own log

lusid's own log lines go to stderr in every mode, for every command, at the level `--log` gives. The worker logs at the same level on its own stderr, which the plain log and `--json` pass on. An error that ends lusid is a log line too, so it is on stderr.

On a terminal, stderr is the terminal the TUI draws on. So while a screen is up, lusid holds its own log lines, and writes them once it gives the terminal back, in the order they were logged: as the screen is left, between the two screens of an `apply`, and as a signal ends lusid. A screen holds 1 MiB of lines. Past that the oldest line goes, one below `error` first, and a line before those it kept says how many went. The error that ends lusid is never held: it is logged once the terminal is given back. The worker's log is not held: it is on the screen's Stderr page.

### `--json`

`preview <machine>` and `apply <machine>` take `--json`. [`runs <machine> <run>`](#runs-machine) takes it too, and writes the same stream from the run's record, from its start or [from a line](#runs-machine) with `--from`. [`check`](#check), [`machines list`](#machines-list) and [`runs <machine>`](#runs-machine) with no run each have a `--json` of their own, which prints one JSON object or one JSON array, and no other command takes one.

```sh
lusid --config ./lusid.toml preview my-server --json
lusid --config ./lusid.toml apply my-server --yes --json
lusid --config ./lusid.toml preview my-server --dev --json
```

Stdout is then the stream of the `lusid-apply` worker: one JSON object per line, each line the bytes the worker wrote, written as it arrives. lusid draws no TUI, prints no digest and adds no line of its own. [`apply-stdio`](../../apply-stdio/README.md) lists the events.

Four lines of one run's sixteen:

```json
{"seq":0,"at":"2026-12-06T02:36:43.123Z","event":{"StreamVersion":{"version":49}}}
{"seq":1,"at":"2026-12-06T02:36:43.123Z","event":{"RunStarted":{"run":"20261206-023643-123-apply","kind":"Apply","plan":"plans/web.lusid","selection":[],"change_set":null}}}
{"seq":3,"at":"2026-12-06T02:36:43.151Z","event":{"ResourcesStart":{}}}
{"seq":15,"at":"2026-12-06T02:36:44.902Z","event":{"RunEnded":{"Succeeded":{"had_changes":true}}}}
```

For a program that reads it:

- Every line holds one event, under `event`, and its sequence number, under `seq`. The numbers start at `0` on the first line and rise by one, with none missing, so a reader can tell that it has every line up to the one it holds. lusid holds each stream to that as it reads it. A stream from a line, which `runs <machine> <run> --from <seq>` writes, holds line `0` and then goes on at `<seq>`.
- Every line holds the time the worker wrote it, under `at`: UTC, to the millisecond, with three digits after the second always, by the clock of the machine the worker runs on. The first line's is when the run began, and the last line's is when it ended.
- The first line is the version of the stream, the event `StreamVersion`. Check it before you read on: a reader written for one version may misread another.
- The second line is the event `RunStarted`, which says what the run is: its name, under `run`, which [its record](#the-record-of-a-run) is kept under; its `kind`, `Apply`, `Preview` or `Parse`; its `plan` file; its `selection`, the names `--select` gave, empty for the whole plan; and `change_set`, the digest of the change set an apply is held to, `null` for every other run. A run whose record cannot be begun has no such line: the final event follows the version.
- An event names an atom by its [key](./resources.md#keys): under `atom`, under `atoms` for a list, and as a key of `atom_epoch` in the event `PipelineInfo`. The tree of atoms, the event `ResourcesNode`, holds each atom's key with its paths. A key is the same on every run of one plan, and no event holds an atom's place in the tree.
- A run of [a part of the plan](#selecting-a-part-of-a-plan) says which atoms it covers, in the event `RunCovers`, after `PipelineInfo` and before its first probe: under `covered`, each atom's key under `atom`, and `pulled_in`, which is `true` where no name selects the atom and a selected atom requires it. Every other atom of the tree is left out. A run of the whole plan has no such line.
- A run told [a side](./lusid-toml.md#side) says which atoms it leaves to the other, in the event `RunLeaves`, after `RunCovers` where there is one and before its first probe: the `side` it applies, `machine` or `user`, and under `atoms` the key of each atom it leaves, which no later event names. A preview's `ChangeSet` then holds the `side` too. A run told no side has neither. On Windows every preview and apply has the event, and every preview's `ChangeSet` holds the `side`.
- The last line is the final event, `RunEnded`, which says how the run ended: succeeded and whether anything changed, failed with the error, aborted, or needing an approval nobody was there to give. A failed operation names its atoms, a failed probe its atom, each by its key, a key conflict its key and the items that declare it, a selection that selects nothing its names, and a plan error its file, and its place there where the error points at one. It carries the highest sequence number.
- A stream that ends on any other line is a failed run: the worker panicked or was killed before it could say how it ended. The exit code is not `0`, even where the worker's own was.
- An empty stream with an exit code that is not `0` is a run that failed in lusid itself, before the worker wrote a line: a config that does not load, a machine that is not in it, no worker embedded for the target, a connection that fails. The error is on stderr.
- An apply needs `--yes` or `--change-set`. With neither lusid exits `1` before it starts a worker, since it can show no preview and passes no answer on to an ask. Nothing answers an ask under `--json`. An apply of a change set asks about one thing, a change the preview could not know: its stream then holds the `EpochReady` of that ask and ends as `NeedsApproval`: see [Approving an apply](#approving-an-apply). A preview asks about no change, and takes no `--yes`. A run that `sudo` asks for a password holds a `SudoAsks`, waits ten minutes for a person to attach on a terminal, and then ends as `NeedsApproval` too, with `ask` as `Sudo`: see [A step that needs root](#a-step-that-needs-root).
- An apply that changes a package holds two `VersionList` lines for that package's manager, apt, pacman, Homebrew or winget: `manager`, `taken`, which is `Before` or `After`, and `packages`, an object with each installed package's name as a key and its version as the value. See [The versions before and after](#the-versions-before-and-after). The second stands before the final event, with at most a `RunToldToStop` between.
- A preview's stream holds the change set, the event `ChangeSet`, on the line before the final event: see [`preview`](#preview). A preview that was [told to stop](#canceling-a-run) as it ended has a `RunToldToStop` between the two.
- The exit code is the worker's, as [Exit codes](#exit-codes) gives it, except over a stream lusid refuses. lusid reads each line before it passes it on, and exits `1` over a stream that opens with a version it does not know or with none, over a line that is no event, over a line whose sequence number is not the next, and over a stream whose worker exited `0` with no final event. Over a version it does not know, the error on stderr names the version lusid read and the one it knows. A refused line is not passed on, and no line after it is. Where a run is still in flight as lusid refuses its stream, lusid exits `6` in place of `1`, since that run goes on. lusid embeds its worker, so the two are one version, and none of these happens in a run that works.
- A stdout that lusid cannot write to exits `6` for a run that is still in flight, which [goes on without lusid](#a-run-goes-on-without-lusid), and `1` for any other. So does a stream that lusid refuses while such a run is in flight. Under [`runs <machine> <run>`](#runs-machine) a stdout that lusid cannot write to exits `6` whatever became of the run, unless the final event was passed on, and a stream that lusid refuses exits `1`.
- The stream may change between versions of lusid, and the version on its first line changes with it. Nothing more is promised yet.

## Exit codes

`preview <machine>` and `apply <machine>` exit as their `lusid-apply` worker does:

| Code | When |
| --- | --- |
| `0` | The apply or the preview succeeded. An apply that changed nothing counts, and so does a preview that found changes: its change set says what it found, and its exit code does not. An apply [on a terminal](#on-a-terminal) whose preview found nothing to change counts too. |
| `1` | The plan, or what it targets, is wrong: a [`lock`](./lusid-toml.md#lock) file that is not there or is no lock, which lusid refuses itself with no worker started, a [`preview --write-lock`](#--write-lock) of an entry that names no lock, or of a real machine with no `--yes` and no terminal to ask in, each refused the same way, a plan that does not load or validate, a plan that names [none of the things lusid made](#output) on the machine, two items that want different things for one key, a dependency cycle, a missing secret, a bad host path, a fetch that is not pinned on a [locked machine](./lock.md#what-a-locked-machine-refuses), a probe or an operation that failed, a preview that went on past [a probe that failed](#a-probe-that-fails), or a [removal](#what-the-description-stopped-naming) that failed. |
| `2` | The environment is wrong: a [locked machine](./lock.md) has a package ahead of its lock, or a source of apt's that its lock does not hold, or its plan wants a package the lock does not hold, `sudo` did not grant a run that has [a step that needs root](#a-step-that-needs-root), as where each password it was given is wrong, lusid's own directories or its HTTP client cannot be set up, [the run's record](#the-record-of-a-run) cannot be kept, the system cannot be inspected, the params are not valid, an operation's output cannot be read, a package manager's [version list](#the-versions-before-and-after) cannot be read, or the worker's own output cannot be written. Or the run was asked for what the plan does not hold: a name of `--select` selects no atom. Or an apply is [in flight](#a-run-goes-on-without-lusid) on the machine: the final event's kind is then `ApplyInFlight`, which names that run. |
| `3` | The change set of an apply's `--change-set` was not applied in full. The worker refused it before any probe, as it does one of another plan and one that holds [a failed probe](#a-probe-that-fails), or the run stopped before the first operation of an epoch that is not as the change set holds it, as when the machine or the plan has changed since the preview. Epochs applied before it stay applied. Or what the run would [remove](#what-the-description-stopped-naming) is not what the change set holds: nothing was removed. lusid exits `3` itself, before any worker starts, over a file it read and can take no change set from. A fresh preview gives a change set that fits: see [Approving an apply](#approving-an-apply). |
| `4` | The run needs approval: it asked, and nobody was there to answer, or nobody answered within the question's [ten minutes](#a-run-goes-on-without-lusid). An apply of a change set asks about a change the preview could not know, an apply under `--step` before each epoch, and an apply with no change set about what it would [remove](#what-the-description-stopped-naming), before its first epoch. A run with [a step that needs root](#a-step-that-needs-root) asks for the password `sudo` wants, as it starts, before anything is probed, and ends so once it has waited ten minutes for a person to give it. Nothing failed. Epochs applied before it stay applied, and no operation of that epoch has run. For a change the preview could not know, a fresh preview gives a change set that holds the change: see [A change the preview could not know](#a-change-the-preview-could-not-know). For an epoch of `--step`, apply again and answer. |
| `130` | The run was aborted. At an ask, a per-epoch one, the one about a change the preview could not know or the one for the password `sudo` wants, the operator said no. Or the run was [canceled](#canceling-a-run), by [Ctrl-C](#a-run-goes-on-without-lusid) on the `apply` or the `preview` that started it, by `runs <machine> <run> --cancel`, by `x` in [the TUI of that command](#a-run-on-a-terminal), or by `SIGTERM` or `SIGINT` to its worker, and stopped before the next thing it would have started. The final event says which, and where the run stood. Epochs applied before it stay applied. lusid exits `130` itself where an apply [on a terminal](#on-a-terminal) got no yes to a preview it showed: no apply of that preview was started. So it does where a [`preview --write-lock`](#--write-lock) got a no at its ask: nothing was started. |
| `5` | The machine holds a [list](./list.md) of the kinds of change it takes, and the run holds what the list does not allow. The whole run was refused before its first operation, or an apply stopped before the first operation of an epoch it found with a change off the list: epochs applied before it stay applied. The message names each thing. A fresh preview mends nothing: change the description or the machine's list. See [A listed machine](#a-listed-machine). |
| `6` | lusid left a run before the run had ended, by any way in but [the one into a root](#--root-dir): a signal ended lusid, which the first Ctrl-C of an `apply` or a `preview` [does not](#a-run-goes-on-without-lusid), the TUI was left, the program that read `--json` or the plain log went away, the SSH session to the run's machine closed with neither an exit status nor a signal of the worker, or lusid could not go on watching for any other reason, as over a stream it refuses. Its line says which. The run [goes on without lusid](#a-run-goes-on-without-lusid), and how it ends is in its record. Or lusid followed a run with [`runs <machine> <run>`](#runs-machine), and stopped watching before it had shown how that run ended, in flight or over. No worker exits `6`, and no run ends with it. |
| `128 + n` | Signal `n` ended the worker, on this machine, in a dev VM or over SSH, e.g. `137` for `SIGKILL`. The worker of an apply or a preview takes `SIGTERM` and `SIGINT` as a cancel, and exits `130` with its final event written. Once lusid has started a worker on this machine, a signal that ends lusid itself with no run in flight gives this too, and so does one in a run's first instant that ended the run with lusid. Windows has no signal: [On Windows](#on-windows) has what stands for this there. |
| any other | The worker's own code, passed on as it is, e.g. `101` when the worker panicked. |

A run told [a side](./lusid-toml.md#side) adds three causes to these. A run of the user's side that was asked for what needs root exits `1`. A run of the machine's side that `sudo` grants nothing exits `2`. An apply held to the change set of another side's preview exits `3`. On Windows there is a fourth: an entry whose `side` is not the one lusid's [rights](./lusid-toml.md#side) give exits `2`.

A front end that drives a preview and then an apply reads four of these to pick its next step:

| Code | What it says | The next step |
| --- | --- | --- |
| `2` | Among its causes, one is the front end's own: a name of `--select` selects nothing. The final event then has the kind `Selection`, and nothing was probed. | Correct the name. Any other `2` is the environment's or the command line's, as the table above has it, and no name mends it. |
| `3` | The change set was refused, or the run is not as approved. | Preview again, and apply that change set. |
| `4` | The run needs approval for a change the preview could not know. | Preview again, show that change, and apply that change set. |
| `5` | The machine's [list](./list.md) does not allow the run. | Stop: no preview and no answer mends it. A person changes the description or the list. |

A dev or a remote worker runs over SSH, where lusid reads how the worker ended from what the server reports: an exit status, or the signal that ended it. The server names the signal and gives no number, so lusid exits `128 + n` with the number Linux gives that name on x86-64 and aarch64: `HUP` 1, `INT` 2, `QUIT` 3, `ILL` 4, `ABRT` 6, `FPE` 8, `KILL` 9, `USR1` 10, `SEGV` 11, `USR2` 12, `PIPE` 13, `ALRM` 14 and `TERM` 15. Any other name exits `1`, and lusid's error holds the name. Where something between the server and the worker, such as a shell, turned the signal into a status of its own, lusid exits with that status. A session that closes with neither says nothing of the worker, so lusid has left that run, and exits `6`: [`runs <machine> <run>`](#runs-machine) says how the run ended. A status above `255`, which no process exits with, exits `1`.

[`check`](#check) starts no worker, and exits `0` or `1`: see there.

[`runs <machine>`](#runs-machine) starts a worker that runs no plan. A listing exits by the read. With a run named, it exits as that run ended, by its final event, so coming back to a run gives the code that staying with it would have:

| Code | When |
| --- | --- |
| `0` | The listing was printed. Or the run that was named succeeded. |
| `1`, `2`, `3`, `4`, `5`, `130` | The run that was named ended so: failed, with the code of its error's kind in the table above, needing approval, or aborted, as one that `--cancel` stopped is. No worker's exit is read for it: the run's final event holds what the code is read from. |
| `1` | The run that was named did not end: its record holds no final event, and no worker holds it. Or the machine keeps no record of that run. Or `--cancel` named a run that is over. Or the record cannot be read as a stream of this lusid's version, as one another version wrote. |
| `2` | The worker cannot read the records, as where the state directory cannot be found. Or the run's name is no run's name, or `--from` is given with no run or without `--json`, which lusid refuses as a command line it cannot read. Or `--from` names a line past the final event of a run that has ended. |
| `6` | lusid stopped following the run that was named before it had shown how the run ended: a signal ended lusid, the program that read its `--json` or its plain log went away, the SSH session to the run's machine was lost, or the worker that read the record ended with no word of its own. Its line says which run, and holds the command that follows it. |

So a follower that only stops watching gives no code that reads as the run's ending. A refusal shares `1` and `2` with a run that ended so, as a failure of `apply` before its worker starts does. A shell goes on to its next command after a follower that Ctrl-C ended, as after a lusid that left a run it started: check the exit code. Before lusid has started the worker that reads the record, as while it still connects, a signal ends it as it ends any command.

Every other failure exits `1`: a config that does not load, a machine `lusid.toml` does not hold, a machine with no `remote` that is not this one, an `ssh` of a machine that is this one, a `--change-set` file that cannot be read, a worker that cannot be started, a worker on this machine that ends with no exit status, an SSH connection that fails, or is lost with no run in flight, a `secrets` command that fails, an [`mcp`](#mcp) session that ends in any way but its stdin closing. So does a worker's stream that lusid refuses, in the TUI, the plain log and under `--json`: one that opens with a version lusid does not know or with none, one with a line that is no event, one with a line whose sequence number is not the next, and one that ends with no final event though its worker exited `0`. A command line lusid cannot read exits `2`.

After a dev or a remote worker fails, lusid still closes its SSH session, and the run itself has removed what was staged for it. After a local worker fails, lusid still removes the change set it wrote into its cache. A start that fails before its worker begins gives back as much: under `--dev` and over SSH the directory staged for the run is removed and lusid closes its SSH session, and on this machine lusid removes the change set it wrote into its cache.

One case exits `0` over a run that did not succeed: leaving the TUI, with `q` or Ctrl-C, after a run's final event was read, or its worker was seen to end, and before lusid has read both.

Leaving it before a run has ended exits `6`, as above.

### On Windows

Windows has no signal. What it has of one is a Ctrl-C at the console, and a build for Windows reads it so:

| Code | When |
| --- | --- |
| `6` | A Ctrl-C came while lusid watched a run and left it: the second one on a `preview` or an `apply`, whose first [stops the run](#a-run-goes-on-without-lusid) as on every system, or any one on a run it followed with [`runs <machine> <run>`](#runs-machine). It says which run it left or stopped following, and exits `6`. A lusid that followed a run ends the worker that read the record first. One that started the run ends nothing: the worker that read the record for it ends at the run's next line, or at the run's end. An `mcp` session that has started a run takes a Ctrl-C from then on, and leaves its runs as on every system. |
| `130` | The first Ctrl-C stopped the run a `preview` or an `apply` started, and the run ended as aborted. Or a Ctrl-C came while lusid watched for a run and none was in flight: its worker was not started yet, or had ended. Or a worker that lusid followed no run through was ended from its console, as by a Ctrl-C, and lusid was not. It is `128 + 2`, the number Linux, macOS and Windows's own C runtime each give the interrupt, so a script reads one code for a Ctrl-C on every system. This is what stands on Windows where the table above says `128 + n`. |
| `-1073741510` | A Ctrl-C came where lusid takes none: during a listing, a `check`, an `mcp` session that has started no run, and before lusid has started the worker that reads a record. Windows then ends lusid as it ends any program, with its own code, `0xC000013A`. lusid chooses no code there. So does a Ctrl-Break, and a console that closes, at any time: a run lusid started goes on. |

A worker that was ended any other way holds the code it was ended with, and lusid exits with that code where it is `1` to `255`, and with `1` for any other.
