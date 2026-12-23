# lusid examples

Runnable, end-to-end examples of configuring real machines with lusid.

Each example is a self-contained directory with its own `lusid.toml`, one or more `.lusid` plan files, and a README walking through what the plan does and how to try it.

## Prerequisites

- **Rust toolchain** (stable) to build lusid.
- **[just](https://github.com/casey/just)** to run the top-level `justfile` recipes. Recipes wrap `cargo run`; you can run those commands directly if you prefer.
- **QEMU, mkisofs and virtiofsd** for the `--dev` flow (local VMs). Each example's machine has no `remote`, so its dev VM mounts the example's directory, which `virtiofsd` serves.
  - Debian: `sudo apt install qemu-system-x86 qemu-utils genisoimage ovmf virtiofsd`
  - Arch: `sudo pacman -S qemu-full cdrtools virtiofsd`

Only Rust is required for `lusid apply <machine>` on a real machine. The macos example runs on a Mac alone, and the windows example on a Windows machine alone, each with the `lusid` that `just build-here` builds there.

## Examples

| Example | What it is | OS |
| --- | --- | --- |
| [`nginx-cluster/`](./nginx-cluster/) | Two Debian servers, each running nginx with a per-machine greeting page. Shows multi-machine configs, per-machine `params`, and dependency ordering. | Debian 13 |
| [`arch-desktop/`](./arch-desktop/) | One Arch Linux machine running a minimal XFCE desktop with LightDM. Shows installing a group of packages and enabling a display-manager service. | Arch Linux |
| [`macos/`](./macos/) | One Mac, applied twice from one description: a Homebrew formula, a setting, a launchd job and files by the user, and an account, a setting and a job of the machine's by an administrator. A second plan takes it all back. | macOS |
| [`windows/`](./windows/) | One Windows machine, applied twice from one description: a winget package, a registry value, a scheduled task and files by the user, and a package, a value, a task, a service and an account of the machine's by an administrator. A second plan takes it all back. | Windows |
| [`dotfiles/`](./dotfiles/) | Symlinks a config file and a config directory into `$HOME` via `state: "linked"`. Demonstrates `sourced` (copy) vs `linked` (symlink) for `@resource/file` and `@resource/directory`. | any Linux |

Each example follows the same shape:

```
<example-name>/
├── README.md        # what it demonstrates + how to run it
├── lusid.toml       # machines + plans + params
└── <plan>.lusid     # Rimu plan file(s)
```

See the top-level [README](../README.md#concepts) for the concept reference (Plan, Resource, Operation, Epoch).
