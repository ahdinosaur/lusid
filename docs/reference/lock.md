# Lock file reference

A lock is a file in the project that says which version of each package a machine is held to. A machine is locked when its entry in `lusid.toml` names a lock file, as [`lock`](./lusid-toml.md#lock). A machine whose entry names none floats: it takes whatever version apt picks.

Lusid writes no lock yet. Until it does, a lock is written by hand.

## Example

```toml
version = 1

[[source]]
uri = "http://deb.debian.org/debian"
suite = "trixie"
snapshot = "20261201T000000Z"

[[source]]
uri = "https://apt.example.com/tools"
suite = "stable"

[[package]]
name = "curl"
version = "8.14.1-2"
arch = "amd64"
sha256 = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"

[[package]]
name = "tzdata"
version = "2025b-4+deb13u1"
arch = "all"
sha256 = "2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae"
```

## Keys

The file is TOML. A key that is not listed here is refused.

| Key | Type | Required | What |
| --- | --- | --- | --- |
| `version` | integer | yes | The version of this format: `1`. |
| `[[source]]` | table | no | One for each source of apt's that the lock holds. |
| `[[package]]` | table | no | One for each package the machine is to hold. |

### `[[source]]`

| Key | Type | Required | What |
| --- | --- | --- | --- |
| `uri` | string | yes | The archive, as the source's `URIs` names it. |
| `suite` | string | yes | The suite, as the source's `Suites` names it. |
| `snapshot` | string | no | The instant the source is read at, as apt writes a snapshot's ID: `YYYYMMDDTHHMMSSZ`, in UTC. |

- **The instant is apt's own word.** It is the value apt takes as a source's `Snapshot`, and as `apt-get --snapshot` (`sources.list(5)` and `apt-get(8)` of apt 3.0.4, Debian 13). So a source is read at its instant with no translation.
- **A source with no snapshot service has no `snapshot`.** Its packages are in the lock all the same, each with its version and its digest.
- A lock holds a source once, by its `uri` and `suite`.

### `[[package]]`

| Key | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | yes | The package's name. |
| `version` | string | yes | The version the machine is held to, as dpkg writes it. |
| `arch` | string | yes | The architecture, as dpkg writes it: `amd64`, `arm64`, or `all` for a package that is the same on every machine. |
| `sha256` | string | yes | The SHA-256 of the package's file, as 64 lowercase hex digits. |

- A lock holds a package once, by its `name` and `arch`. One name may be held for two architectures.

## What a lock holds a machine to

Every preview and apply of a locked machine reads what dpkg holds as installed and holds it against the lock, package by package, by name and architecture, but for a package an item wants gone. It reads dpkg's own database, so it fetches nothing.

- **A package behind the lock is a change**, to the lock's version. A preview shows it, and an apply makes it.
- **A package ahead of the lock refuses the run**, a preview and an apply alike, before anything is probed or changed. Lusid never takes a package back to an earlier version. The message names each package and the two roads out: write the lock again so that it holds what the machine has, or put the package back by hand.
- **A package an item wants gone is held to no version.** An item with `state: "absent"` removes its package whatever version is installed, ahead of the lock or not.
- **A package the plan installs is installed at the lock's version.** One the plan wants that the lock does not hold refuses the run, by the package's name, before anything is probed.
- **A package the plan does not name is held too**, by one atom of the lock's own: see [`@resource/apt`](./resources.md#on-a-locked-machine). It brings an installed package up to the lock's version, and installs none.
- **A package the lock does not hold is left alone.** So is one the lock holds that is not installed and that no item names.

A lock file that is not there refuses the run by the file's name, before any worker is started. So does a file that is no lock.

## What a lock does not hold yet

Each of these waits on a later change to lusid, and lusid writes no lock until the first and the last are built.

- **The digest is not checked.** A change to the lock's version is made by apt's own install of that version, as `apt-get install curl:amd64=8.14.1-2`. The file apt downloads is not held to `sha256`.
- **What an install pulls in is apt's pick.** The package an item names is installed at the lock's version. A package that install adds beside it is at the version apt picks, which may be ahead of the lock. The next run then refuses, and names it. Where a later item of the same apply names that package, the apply ends at that item's probe, as a failed probe, with what it did before left done.
- **A source is not read at its instant.** `apt-get update` reads each source as the machine's own configuration has it. A `snapshot` is read and held to its form, and nothing more.
- **A source the lock does not hold is not refused**, and neither is a fetch that is not pinned, as a git item that follows a branch.

## See also

- [`lusid.toml`](./lusid-toml.md#lock), for the key that names a lock.
- [`@resource/apt`](./resources.md#on-a-locked-machine), for what an apt item does on a locked machine.
