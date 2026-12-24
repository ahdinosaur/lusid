# Resources

A **resource** is the intended state of one thing on your computer - a package, a file, a service, a user. Resources are declarative: you say what you want, lusid figures out how to make it true.

Resources live in the `@resource/<id>` namespace.

```yaml
- module: "@resource/apt"
  id: "install-nginx"
  params:
    package: "nginx"
```

This says "nginx should be installed via apt". If nginx is already installed, this resource is a no-op. If it isn't, lusid runs `apt install nginx`.

## How a resource is processed

For every resource in a plan, lusid runs the same five-step pipeline:

1. **Params** - what you wrote in the plan.
2. **Resource atoms** - the params expand into one or more indivisible pieces. `apt { packages: [a, b] }` becomes two atoms, one per package.
3. **State** - lusid probes the machine to find each atom's current state (`Installed` / `NotInstalled`, file mode bits, service active/enabled).
4. **Change** - the diff from observed state to desired state. `None` means "already correct".
5. **Operations** - concrete actions that close the diff (`apt install`, write file, `systemctl enable`).

The five-step shape is uniform across every resource type. Different resources probe different things and emit different operations, but the flow is the same.

## Built-in resource types

| Type | Purpose |
| --- | --- |
| `@resource/apt` | Install Debian/Ubuntu packages. |
| `@resource/apt-refresh` | Read apt's lists again from its sources, as a change shown first. |
| `@resource/apt-repo` | Manage `/etc/apt/sources.list.d/` repository definitions and signing keys. |
| `@resource/apt-upgrade` | Upgrade every package apt holds, with each package's old version and its new shown first. |
| `@resource/aur` | Install AUR packages on Arch (via an AUR helper), or remove them. |
| `@resource/brew` | Install or uninstall Homebrew formulae and casks on a Mac. |
| `@resource/brew-refresh` | Refresh Homebrew on a Mac, itself and the package data an upgrade reads, as a change shown first. |
| `@resource/brew-upgrade` | Upgrade every formula and cask Homebrew holds on a Mac, with each package's old version and its new shown first. |
| `@resource/command` | Idempotent shell commands with an `is_installed` probe. |
| `@resource/defaults` | Keep one setting of macOS: one key of one domain, at one value. |
| `@resource/directory` | Create / source / link directories on the target. |
| `@resource/file` | Create / source / link / remove files on the target. |
| `@resource/flatpak` | Install Flatpak apps (experimental). |
| `@resource/flatpak-remote` | Manage Flatpak remotes (experimental). |
| `@resource/git` | Clone / update a git working tree. |
| `@resource/group` | Manage Unix groups. |
| `@resource/launchd` | Keep a launchd job of macOS loaded: the user's or the machine's. |
| `@resource/pacman` | Install or remove Arch Linux packages. |
| `@resource/pacman-upgrade` | Upgrade every package pacman holds on Arch Linux, with each package's old version and its new shown first. |
| `@resource/podman` | Manage podman containers. |
| `@resource/registry` | Keep one value of the Windows registry: one name under one key, at one type and data. |
| `@resource/secret` | Materialise an [age-encrypted secret](../guides/secrets.md) as a file. |
| `@resource/systemd` | Enable / start / stop systemd units. |
| `@resource/user` | Manage user accounts, on Linux, on macOS and on Windows. |
| `@resource/scheduled-task` | Keep one task of a Windows machine's Task Scheduler registered: one program started at the user's sign-in, or as the machine starts. |
| `@resource/windows-service` | Keep one service of a Windows machine: there or not, how it starts and whether it runs. |
| `@resource/winget` | Install or uninstall one package of the Windows Package Manager's, for the user or for the machine. |
| `@resource/winget-upgrade` | Upgrade every package winget holds on a Windows machine, the user's or the machine's, with each package's old version and its new shown first. |

The full param schema for each lives in the [resource reference](../reference/resources.md).

## Resources are idempotent

Every resource type observes current state before doing anything. A re-apply after a successful apply is a no-op for that resource - it sees no diff, emits no operations.

This is the core difference from the imperative side: resources are *what should be true*; [operations](./operations.md) are *what to do right now*.

## Atoms and intra-resource ordering

A single resource declaration can expand into multiple atoms with their own internal ordering. For example, `@resource/file` with `state: "sourced"` and a `mode` field expands to:

- write the file's bytes, then
- set the mode.

These are linked by a small internal dependency tree so the mode is applied after the write, never before. As a plan author you don't see this - you just write one `@resource/file` item.

## See also

- [Operations](./operations.md) - the imperative counterpart.
- [Dependencies](./dependencies.md) - ordering across resources, not within.
- [Reference: built-in resource params](../reference/resources.md).
