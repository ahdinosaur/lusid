# lusid

_STATUS: MAD SCIENCE 🧪_

![frankenstein](https://github.com/user-attachments/assets/53b049ef-a256-4b41-9e01-240660fb0153)

> Use declarative code to configure your living computer.

## About

Lusid configures your computers with the exact setup you describe.

- Like .dotfiles on steroids: less ideological than NixOS, friendlier than Ansible or Salt for personal setups
- Works on workstations (desktops, laptops) and servers (homelab, cloud)

## Get Started

Check out the [examples](./examples/):

- [`examples/nginx-cluster`](./examples/nginx-cluster/) - two Debian servers each running nginx with a per-machine greeting.
- [`examples/arch-desktop`](./examples/arch-desktop/) - one Arch machine running a minimal XFCE desktop.

### Install

Download `lusid` from [latest releases](https://github.com/ahdinosaur/lusid/releases). There is none for macOS or Windows yet: [build it on the Mac](./docs/installing-on-a-mac.md) or [on the Windows machine](./docs/installing-on-windows.md).

The `lusid-apply` worker, which will execute the plan (on your local, virtual, or remote machine) is **embedded** into the `lusid` program at build-time.

For `--dev` (a run or a shell in a local VM) you also need QEMU, image-building tools and `virtiofsd` - see the [examples prerequisites](./examples/README.md#prerequisites).

### Create a plan

A lusid project is just a directory with two files:

- `lusid.toml` - lists the machines you want to manage and pairs each with a plan file.
- `*.lusid` - one or more plan files written in [Rimu](https://rimu.dev), each exporting a `setup(params, system)` function that returns a list of resources.

The smallest useful project is a single machine applying a single plan:

```toml
# lusid.toml
[machines.my-server]
hostname = "my-server"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./server.lusid"
set = "my-project"   # the name of what lusid keeps on the machine
```

```yaml
# server.lusid
name: "server"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/apt"
    id: "tools"
    params:
      packages: ["curl", "git", "htop"]
```

See the [examples](./examples/) for configs that use `params`, dependency ordering, and the `system` object (the hostname, OS and user the machine's entry declares).

> ⓘ Use [`@resource/secret`](./secrets/README.md) for sensitive material.

### Check a plan

Before a plan goes near a machine, ask whether it is sound:

```sh
lusid --config ./lusid.toml check              # every machine's plan
lusid --config ./lusid.toml check my-server    # one machine's plan
```

`check` reads each plan where you are and reaches no machine: no SSH, no VM, and nothing is probed. It prints a line for each machine, and exits `1` where a plan has a mistake, which it places by the plan file, the line and the column:

```
[sound] my-server: server.lusid: 3 atom(s) in 1 epoch(s)
[mistake] my-laptop (plan): laptop.lusid:7:5: ...
```

What a plan reads as `system` is what the machine's entry declares, in a check and in a run alike: its `hostname`, `arch` and `os`. A plan that reads `system.user` needs the entry to declare a `user` too. Pass `--json` for one JSON object. See the [CLI reference](docs/reference/cli.md#check).

### Apply a plan

Name the machine by its id in `lusid.toml`. How it is reached is read from its entry, never from the command:

```sh
lusid --config ./lusid.toml apply my-server
```

**This machine** - an entry with no `remote` is the machine lusid runs on. lusid refuses it where its `hostname` is not this machine's hostname.

**Dev VM** - with `--dev`, boot a local QEMU VM matching the machine's spec (OS, arch) and apply inside it. Great for iterating on a plan without touching your real machine. The VM of a machine lusid runs on, an entry with no `remote`, mounts the project read-only at the path it has here, so a `linked` dotfile holds there as on the machine. The VM of a machine reached over SSH is handed a copy, as the server is, and a run there refuses a `linked` item as a run on the server does:

```sh
lusid --config ./lusid.toml apply my-server --dev
lusid --config ./lusid.toml ssh   my-server --dev   # shell inside the VM
```

**Into a root** - with `--root <dir>`, run the plan inside a root file system that no machine is booted from, such as the mounted root of an image. It needs root's privileges, and nothing is started there. After it the root holds what the plan made and, after an apply, the entry's managed set, and nothing else of lusid's. See [Building an image](./docs/guides/building-an-image.md):

```sh
sudo lusid --config ./lusid.toml apply my-server --root /mnt/image --yes
```

**Over SSH** - an entry with a `remote` is a real machine reached over SSH, from any machine, its own included. Add a `remote = { host = "..." }` block to the machine entry, then:

```sh
lusid --config ./lusid.toml apply my-server
lusid --config ./lusid.toml ssh   my-server   # shell on the target
```

`remote` accepts `host` (required), `port` (default `22`), `user` (default `"root"`), and `ssh_key` (default `~/.ssh/id_ed25519`). When `user` is not `root`, lusid wraps the remote `lusid-apply` invocation in `sudo -n …`, so the SSH user must have passwordless sudo configured.

`strict = true` in the `remote` says the machine is a strict box: its sshd allows your key one command, the box's own `lusid-apply`, from its image. lusid then stages nothing there and sends each run to that worker, which holds it to the box's [list](./docs/reference/list.md) where the box has one. See [A strict box](./docs/guides/listed-machine.md#a-strict-box).

> ⓘ Host-key verification is trust-on-first-use against `~/.ssh/known_hosts`: the first connection pins whatever key the server presents (matching OpenSSH's `StrictHostKeyChecking=accept-new`), and subsequent connections refuse mismatches. **The first apply assumes the network path between you and the target is clean** - if there's any doubt (apply across the public internet, captive Wi-Fi, fresh cloud VM), verify the target's `/etc/ssh/ssh_host_ed25519_key.pub` out-of-band and seed `~/.ssh/known_hosts` yourself before the first run.

**Preview first.** `preview` names a machine and reaches it as `apply` does. It probes everything the plan manages and shows a digest that names the set of changes an apply would make, then each of those changes. It asks nothing and runs no operation, so it needs no `-y`, and it changes nothing the plan manages. One probe is no free read: a `@resource/command` item's runs the command its plan gives as `is_installed`. And one fetches: a `@resource/pacman-upgrade` item's brings pacman's databases into a directory of lusid's own, under `sudo`, and leaves the machine's own as they were.

```sh
lusid --config ./lusid.toml preview my-server
lusid --config ./lusid.toml preview my-server --dev
```

On a terminal a preview draws the TUI, which opens on the whole preview. With no terminal, or under `--no-tui`, it prints a plain log on stderr. It exits `0` whether or not it found a change. See the [CLI reference](docs/reference/cli.md#preview).

**A part of a plan.** Pass `--select <name>` to an `apply` or a `preview` to cover a part of the plan: the atoms the name selects, and everything those require. A name is an atom's key, as `apt:curl`, or a path, as `web/nginx` for an item or `web` for everything under a plan call. `--select` may be repeated.

```sh
lusid --config ./lusid.toml preview my-server --select web/nginx
lusid --config ./lusid.toml apply my-server --select web/nginx
```

What depends on a selected atom is left out, and an atom that is left out is neither probed nor changed. A preview marks each atom it pulled in because a selected atom requires it. A name that selects nothing fails the run before anything is probed, and exits `2`. See the [CLI reference](docs/reference/cli.md#selecting-a-part-of-a-plan).

**One approval.** On a terminal, `apply` previews first. The TUI shows the whole preview, and its footer asks once: press `↵` to apply exactly the change set the screen showed, `Esc` to abort with nothing applied. The TUI then shows the apply's run. A preview that finds nothing to change asks nothing, and one that finds only a handler an earlier run left owed asks, to fire it. Where the apply stops short of that change set, the TUI says why and offers a fresh preview, shown as what differs from the change set you approved. Pass `-y` / `--yes` to preview nothing and run straight through: it approves each epoch unseen, whatever the epoch turns out to hold. Pass `--step` to preview nothing and be asked before each resource epoch, in a footer prompt that sums up what is about to run. An ask is always interactive: lusid refuses to start an apply that would wait on an ask it cannot show, so any non-interactive invocation (CI, pipes, redirects, `--no-tui`, `--json`) must pass `-y`, or hand the apply a change set.

**Approved change set.** Pass `--change-set <file>` to apply exactly what a preview found. The file is what a `preview` of the same machine wrote on stdout under `--json`, and the change set in it is the approval, given whole, so the apply needs no terminal and no `-y`.

```sh
lusid --config ./lusid.toml preview my-server --json > preview.jsonl
lusid --config ./lusid.toml apply my-server --change-set preview.jsonl
```

The apply probes each epoch again, and applies it only where it is as the change set holds it. A change the preview predicted ahead of an earlier change, and that turns out not to be needed, is as approved: a new file whose write already gives it the `mode` the plan wants needs no change of mode, and the run goes on. Where an epoch is not as approved, as when the machine or the plan has changed since the preview, the run stops before that epoch's first operation, says how on its `run failed (not-as-approved)` line and exits `3`. A fresh preview and an apply of its change set carry on from there. One thing is no failure: a change the preview could not know, of an atom it could not probe until an earlier item was applied. In the TUI the apply asks about it in the confirm prompt. A build inside a root, under `--root`, asks nobody: it applies the change and says that no approval covered it. With no TUI nobody can answer, so the run ends before that epoch on a `run needs approval at epoch N` line and exits `4`. `-y` beside a change set is refused, since it would approve what the change set does not hold. So is `--select`: the change set of a preview that was given a selection holds it, and the apply covers the same part. See the [CLI reference](docs/reference/cli.md#approving-an-apply).

**Plain-log mode.** Pass `--no-tui` to skip the ratatui TUI and emit a line-buffered digest to stderr instead. lusid switches to plain-log automatically whenever stdout is not a terminal, unless `--json` is passed. This only affects rendering; the confirm requirement above is independent. The digest says how the run ended in a line of its own that starts with `run `: `run succeeded: ...`, `run failed (<kind>): ...` with the error, `run aborted at epoch N`, or `run needs approval at epoch N: ...` with each change that needs it. A plan error says where it is before its message, as `run failed (plan): <file>:<line>:<column>: ...`, or its file alone where the error points nowhere in it. The file is named by its place in the project, relative to `lusid.toml`, as `plans/web.lusid`, whichever machine the worker ran on. A line about an atom names it by its key, then by what the plan asks of it, as `[probe] file:/etc/motd FilePresent(/etc/motd)`. A failed operation or probe names its atoms so on the `run failed` line, and each has a `[failed]` line of its own before. A worker that ends without saying how, as when it is killed, gives `run failed: the worker's stream ended with no final event`.

**JSON stream.** Pass `--json` to an `apply` or a `preview` and stdout is the worker's event stream, one JSON object per line, and nothing else: no TUI and no digest. Logs stay on stderr. The first line is the version of the stream, every line carries a sequence number, and the last line is the final event, which says how the run ended. An apply needs `-y` or `--change-set` with it. A preview's stream holds its change set, as the event before the final one. See the [CLI reference](docs/reference/cli.md#output).

**MCP server.** `lusid mcp` serves the project to an agent over the Model Context Protocol, on stdin and stdout. Its tool `machines_list` returns the project's machines, `plan_tree` returns the tree of atoms a machine's plan makes, from a run that only parses, and `plan_preview` returns the change set of a machine's plan, or of a part of it, with its digest, from a preview, which probes every atom and runs no operation. `resource_types` returns the resource types a plan can declare, each with the params it takes, and reaches no machine. `runs_list` returns the runs a machine keeps a record of, from a cursor where one result does not hold them all, and `run_events` one run's events from a cursor, with how it ended and none of what an operation printed. `operation_output` returns what one operation of a run printed, as the run's record holds it, a part at a time or the lines that hold a text. Each of those is a reading tool: it changes nothing a plan manages and says so, and a result that was cut to fit its bound says that too. Four tools write. `change_set_apply` applies the change set a `plan_preview` of the session returned, to the machine the call names, and returns the name of the run it started. A person is asked on every call, by the server itself and by a client that knows the tool's mark, and no run starts without their yes. `plan_rehearse` applies a machine's plan in the machine's dev VM, with nobody asked, and runs nowhere but in that VM. `run_cancel` tells a run on a machine to stop, once a person has said yes, and `dev_run_cancel` one in a machine's dev VM, with nobody asked. A cancel cuts nothing in the middle: what the run has out runs to its end. `lusid mcp --reading` serves the reading tools alone, for a session that is to read and nothing else. See the [CLI reference](docs/reference/cli.md#mcp).

**A skill for an agent.** [`skills/lusid-plans`](./skills/lusid-plans/SKILL.md) is one page that teaches an agent to write a plan and take it to a machine: what an agent gets wrong with no page to read, and the loop of check, rehearse, preview and apply, by the commands and by the MCP tools. An example project lies beside it. Copy the directory to where your agent loads its skills, as `.claude/skills/lusid-plans` in your project for Claude Code, or hand the agent the page. It links these docs by their URL, so it reads the same wherever it lies.

Applying the same plan twice is always safe: lusid reads the current state of every resource and only runs the operations needed to close the gap. A no-op apply after a successful apply ends on `run succeeded: no changes` in plain-log mode, and on "no changes" in the TUI's header. Every run leaves a record on the machine it ran on, and `lusid runs <machine>` lists them, shows one and follows one that is still going: see [`runs <machine>`](./docs/reference/cli.md#runs-machine) and [the record of a run](./docs/reference/cli.md#the-record-of-a-run).

## Concepts

### Plan

A plan describes a modular set of resources you want to be applied to the machine.

Plans are written in [the Rimu language](https://rimu.dev):

```yaml
name: "example-git-setup"
version: "0.1.0"

params:
  whatever:
    type: "boolean"

setup: (params, system) =>
  - module: "@resource/file"
    id: "gitconfig"
    params:
      state: "sourced"
      source: "./gitconfig"
      path: system.user.home + "/.gitconfig"

  - module: "@resource/apt"
    id: "install-curl"
    params:
      package: "curl"

  - module: "@resource/command"
    id: "ripgrep"
    params:
      status: "install"
      install: "curl -LO 'https://github.com/BurntSushi/ripgrep/releases/download/15.1.0/ripgrep_15.1.0-1_amd64.deb' && sudo dpkg -i ripgrep_15.1.0-1_amd64.deb && rm ripgrep_15.1.0-1_amd64.deb"
      is_installed: "which rg"
    requires:
      - "install-curl"
```

A plan has metadata (`name`, `version`), declared `params`, and a `setup` function returning a list of items.

- Each item is either another plan (called recursively) or a core resource (`@resource/*`).
- Items can declare `requires` / `required_by` to order them.
- Items can declare `on_change` to specify an operation that should run when the item is changed.

On apply, lusid expands plans into atomic resources, diffs each against the live system, computes a dependency-ordered set of operations, merges duplicates, and runs them in epochs.

### Resource

A resource is the intended state of a thing on your computer - a package, a file, a service. Each resource type defines its user-facing params, how to observe current state, how to compute a change, and how to lower that change into operations.

### Operation

An operation is an action that actually runs on your computer - installing a package, writing a file, reloading a service. Each operation type defines how to merge same-typed operations within an epoch, and how to apply one.

### Built-in types

| Type | Resource | Operation |
| --- | --- | --- |
| `apt` | [resource](./resource/src/resources/apt.rs) | [operation](./operation/src/operations/apt.rs) |
| `apt-refresh` | [resource](./resource/src/resources/apt_refresh.rs) | [operation](./operation/src/operations/apt.rs) |
| `apt-repo` | [resource](./resource/src/resources/apt_repo.rs) | [operation](./operation/src/operations/apt_repo.rs) |
| `apt-upgrade` | [resource](./resource/src/resources/apt_upgrade.rs) | [operation](./operation/src/operations/apt/upgrade.rs) |
| `aur` | [resource](./resource/src/resources/aur.rs) | [operation](./operation/src/operations/aur.rs) |
| `brew` | [resource](./resource/src/resources/brew.rs) | [operation](./operation/src/operations/brew.rs) |
| `brew-refresh` | [resource](./resource/src/resources/brew_refresh.rs) | [operation](./operation/src/operations/brew.rs) |
| `brew-upgrade` | [resource](./resource/src/resources/brew_upgrade.rs) | [operation](./operation/src/operations/brew/upgrade.rs) |
| `command` | [resource](./resource/src/resources/command.rs) | [operation](./operation/src/operations/command.rs) |
| `defaults` | [resource](./resource/src/resources/defaults.rs) | [operation](./operation/src/operations/defaults.rs) |
| `directory` | [resource](./resource/src/resources/directory.rs) | [operation](./operation/src/operations/directory.rs) |
| `file` | [resource](./resource/src/resources/file.rs) | [operation](./operation/src/operations/file.rs) |
| `flatpak` | [resource](./resource/src/resources/flatpak.rs) | [operation](./operation/src/operations/flatpak.rs) |
| `flatpak-remote` | [resource](./resource/src/resources/flatpak_remote.rs) | [operation](./operation/src/operations/flatpak.rs) |
| `git` | [resource](./resource/src/resources/git.rs) | [operation](./operation/src/operations/git.rs) |
| `group` | [resource](./resource/src/resources/group.rs) | [operation](./operation/src/operations/group.rs) |
| `launchd` | [resource](./resource/src/resources/launchd.rs) | [operation](./operation/src/operations/launchd.rs) |
| `pacman` | [resource](./resource/src/resources/pacman.rs) | [operation](./operation/src/operations/pacman.rs) |
| `pacman-upgrade` | [resource](./resource/src/resources/pacman_upgrade.rs) | [operation](./operation/src/operations/pacman/upgrade.rs) |
| `podman` | [resource](./resource/src/resources/podman.rs) | [operation](./operation/src/operations/podman.rs) |
| `registry` | [resource](./resource/src/resources/registry.rs) | [operation](./operation/src/operations/registry.rs) |
| `scheduled-task` | [resource](./resource/src/resources/scheduled_task.rs) | [operation](./operation/src/operations/scheduled_task.rs) |
| `secret` | [resource](./resource/src/resources/secret.rs) | [operation](./operation/src/operations/file.rs) |
| `systemd` | [resource](./resource/src/resources/systemd.rs) | [operation](./operation/src/operations/systemd.rs) |
| `user` | [resource](./resource/src/resources/user.rs) | [operation](./operation/src/operations/user.rs) |
| `windows-service` | [resource](./resource/src/resources/windows_service.rs) | [operation](./operation/src/operations/windows_service.rs) |
| `winget` | [resource](./resource/src/resources/winget.rs) | [operation](./operation/src/operations/winget.rs) |
| `winget-upgrade` | [resource](./resource/src/resources/winget_upgrade.rs) | [operation](./operation/src/operations/winget.rs) |

## Glossary

- **Rimu**: embedded language used for `.lusid` plans.
- **Plan**: a `.lusid` file declaring metadata, params, and a `setup` function.
- **Resource**: the desired state of one thing on a machine.
- **Operation**: a concrete action that runs on a machine.
- **Change**: the delta from observed state to desired state.
- **Epoch**: a layer of operations with no remaining dependencies, run together.

## Roadmap

- [ ] Implement my complete personal "SnugOS" config
- [ ] Add Nix-like immutable package builder: https://github.com/ahdinosaur/lusid/issues/1
- [ ] Add unit testing framework for plans: https://github.com/ahdinosaur/lusid/issues/11

## Development

**Prerequisites.** Rust stable, [`just`](https://github.com/casey/just), and the aarch64 cross-compile toolchain (the worker builds for both x86-64 and aarch64 even on a single-arch host):

- Debian/Ubuntu: `sudo apt install gcc-aarch64-linux-gnu libc6-dev-arm64-cross`
- Arch: `sudo pacman -S aarch64-linux-gnu-gcc aarch64-linux-gnu-glibc`
- All: `rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu`

The tests need [`cargo-nextest`](https://nexte.st) as well: `cargo install cargo-nextest --locked`. The license check, `just licenses`, needs [`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny) and `jq`: [contributing](./docs/contributing.md#licenses-and-notices) has it.

The aarch64 linker is wired up in `.cargo/config.toml`. CI builds each arch on a native runner, so this isn't needed in `release.yml`.

```sh
git clone https://github.com/ahdinosaur/lusid
cd lusid
just build-lusid-apply           # builds lusid-apply, stages under ./embed/
cargo build -p lusid --release   # picks up ./embed/ by default
```

The example recipes (e.g. `just nginx-cluster-apply-a`) chain both steps. `just build-here` builds `lusid` for this machine alone, with its one worker embedded and no cross-compile toolchain, which is how a Mac and a Windows machine build it.

You get one binary at `./target/release/lusid`. The worker is extracted to `~/.cache/lusid/lusid-apply/<version>/<arch>/` on the first run on this machine (`~/Library/Caches/lusid/lusid-apply/<version>/<arch>/` on a Mac, `%LOCALAPPDATA%\lusid\cache\lusid-apply\<version>\<arch>\` on Windows), and streamed over SFTP for a run in a dev VM or over SSH.

Run the tests with `just test`. It builds the worker for your machine alone, so it needs no cross-compile toolchain. It runs the tests under nextest.

## Related projects

- [comtrya](https://github.com/comtrya/comtrya)
- (legacy) [boxen](https://github.com/boxen/boxen)
