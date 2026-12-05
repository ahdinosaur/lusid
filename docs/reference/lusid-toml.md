# `lusid.toml` reference

The project config file. Lists every managed machine, where its plan lives, and any params to forward.

## Minimal example

```toml
[machines.my-laptop]
hostname = "laptop"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./plans/laptop.lusid"
```

## Full example

```toml
log = "info"   # default log level; overridden by --log / LUSID_LOG

[machines.web-a]
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./web-server.lusid"
params = { greeting = "Hello from web-a!" }
remote = { host = "web-a.example.com", user = "deploy", port = 22 }

[machines.workstation]
hostname = "tower"
arch = "x86-64"
os = { type = "linux", linux = "arch" }
plan = "./workstation.lusid"
vm = { cpu_count = 4, memory_size = 4294967296, graphics = true }
```

## Top-level keys

| Key | Type | Default | What |
| --- | --- | --- | --- |
| `log` | string | `"error"` | Log level for `lusid` and `lusid-apply`. |
| `[machines.<id>]` | table | required | One entry per managed machine. The `<id>` is the name `lusid preview` and `lusid apply` take, and the one passed to `--machine`. |

## `[machines.<id>]` keys

| Key | Type | Required | What |
| --- | --- | --- | --- |
| `hostname` | string | yes | The target's `hostname`. The machine of an entry with no `remote` is reached only where this is the hostname of the machine lusid runs on, and `local apply` matches the machine by it. |
| `arch` | string | yes | `"x86-64"` or `"aarch64"`. |
| `os` | table | yes | See [`os`](#os) below. |
| `plan` | string (path) | yes | Path to the `.lusid` plan file, relative to `lusid.toml`. The file lies in the project, the directory that holds `lusid.toml`: see [below](#where-a-plan-file-lies). |
| `params` | table | optional | Params forwarded to the plan's `setup` function. Schema validated against the plan's `params:`. |
| `remote` | table | optional | SSH connection details. With one, the machine is reached over SSH: see [How a machine is reached](#how-a-machine-is-reached) and [`remote`](#remote). |
| `vm` | table | optional | QEMU options for the machine's dev VM, which `--dev`, `dev apply` and `dev ssh` use. See [`vm`](#vm). |

### How a machine is reached

An entry says how `lusid preview <id>` and `lusid apply <id>` reach its machine:

| The entry | How its machine is reached |
| --- | --- |
| Has a `remote` | Over SSH, to `remote.host`, from any machine. The entry's `hostname` is not read, so the machine is reached the same way when the command is run on the machine itself. |
| Has no `remote` | It is the machine lusid runs on, and the worker runs there with no SSH. The entry's `hostname` must be that machine's: an entry of another hostname is refused, and nothing is reached. |

- `--dev` on either command rehearses in the machine's dev VM in place of the machine, for an entry of either kind. `vm` shapes that VM.
- A machine that is applied on itself and from another machine is two entries with one `hostname` and one `plan`: one with a `remote`, and one with none. The two run as different users: the worker of the entry with a `remote` as root, and the other as whoever runs lusid. A plan that reads [`system.user`](./system.md) gives each entry a tree of its own.
- The [CLI reference](./cli.md#preview-machine-and-apply-machine) has the commands and their refusals.

### Where a plan file lies

A plan file is named by its place in the project: its location relative to the directory that holds `lusid.toml`, as `plans/web.lusid`. That name is what an error and the tree of a run call the file, and it is the same on every machine.

- `plan` is resolved by its text alone: each `.` is dropped, and each `..` is taken out with the part before it. `./plans/../web.lusid` is `web.lusid`.
- A `plan` that leads outside the project is refused, and the error names the machine: `plan = "../shared/web.lusid"` names no plan file. So does an absolute path outside the project. An absolute path inside it is taken, and named by its place.
- A `..` that follows a symlink is refused, since the text and the disk lead to different files there.
- A nested plan is held to the same rules: see [module forms](./plan-syntax.md#module-forms).

### `os`

```toml
os = { type = "linux", linux = "debian", debian = 13 }
os = { type = "linux", linux = "arch" }
os = { type = "linux", linux = "ubuntu", ubuntu = "24.04" }
```

| Key | Values | Notes |
| --- | --- | --- |
| `type` | `"linux"` | macOS / Windows not currently supported as targets. |
| `linux` | `"debian"`, `"ubuntu"`, `"arch"` | The distro. |
| `debian` | integer | Major version (e.g. 12, 13). Required when `linux = "debian"`. |
| `ubuntu` | string `"YY.MM"` | e.g. `"22.04"`, `"24.04"`. Required when `linux = "ubuntu"`. |

Arch is rolling, so no version field.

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

### `vm`

```toml
vm = { cpu_count = 4, memory_size = 4294967296, graphics = true }
```

| Key | Type | Default | What |
| --- | --- | --- | --- |
| `cpu_count` | integer | backend default | Number of vCPUs. |
| `memory_size` | integer (bytes) | backend default | RAM in bytes (e.g. `4294967296` = 4 GiB). |
| `disk_size` | integer (bytes) | backend default | Virtual size of the guest root disk overlay. Raise this when the plan installs a lot of software - cloud images ship with a small partition. |
| `graphics` | bool | `true` | Open a QEMU display window. Set false for a VM with no desktop. |

## ⚠️ Don't put secrets in `params`

`params` values are forwarded to `lusid-apply --params <json>`, which puts them in the process's `argv[]`. Visible via `ps` and `/proc/<pid>/cmdline` to any UID on the target.

Use [`@resource/secret`](../guides/secrets.md) for sensitive values.

## See also

- [Apply modes guide](../guides/apply-modes.md) - when `remote`, `vm`, and `params` matter.
- [`lusid` crate README](../../lusid/README.md) - the CLI's view of the config.
