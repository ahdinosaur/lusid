# Lock file reference

A lock is a file in the project that says which version of each package a machine is held to. A machine is locked when its entry in `lusid.toml` names a lock file, as [`lock`](./lusid-toml.md#lock). A machine whose entry names none floats: it takes whatever version apt picks.

A lock is written by [`lusid preview <machine> --write-lock`](#writing-a-lock), from what the machine holds. [A locked machine](../guides/locked-machine.md) walks through writing one and building from it.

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
- **The lock holds every source the machine has.** A source of the machine's that is no `[[source]]` here refuses the run: see [What a locked machine refuses](#what-a-locked-machine-refuses).

### `[[package]]`

| Key | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | yes | The package's name. |
| `version` | string | yes | The version the machine is held to, as dpkg writes it. |
| `arch` | string | yes | The architecture, as dpkg writes it: `amd64`, `arm64`, or `all` for a package that is the same on every machine. |
| `sha256` | string | yes | The SHA-256 of the package's file, as 64 lowercase hex digits. |

- A lock holds a package once, by its `name` and `arch`. One name may be held for two architectures.

## Writing a lock

`lusid preview <machine> --write-lock` writes the lock of a machine whose entry names one, to the file the entry names:

```sh
sudo lusid preview web --root /mnt/image --write-lock   # inside a base root, for an image
lusid preview web --dev --write-lock                    # in the machine's dev VM
lusid preview web --write-lock                          # on the machine itself
```

The lock is read off the machine the run reaches, so it is written where the machine's packages come from: inside the base root for an image, and on the machine itself for one made from no image.

- **What it holds.** Every source of apt's the machine has, and every package the machine would have once each installed package is brought to what those sources hold and each package the plan names is added. Lusid asks apt what it would install, with a simulated `apt-get dist-upgrade` that names the plan's packages, and reads each package's version and SHA-256 from the archive's index, with `apt-cache show`. So the lock holds what an install pulls in too.
- **What it changes.** It fetches apt's lists, with `apt-get update`, into apt's own lists directory, `/var/lib/apt/lists`. Lusid's own commands write nothing else: no package is installed or downloaded, nothing a plan manages is touched, and apt is told to keep no cache of what it read. The update is apt's own, so a hook the machine's apt configuration runs after every update, as `APT::Update::Post-Invoke-Success`, runs after this one too, and writes what it writes.
- **A package the upgrade would remove stays in the lock**, at the version it is installed at. Lusid removes no package for a lock, and a locked install refuses one that would. The file in the project is written whole, once the run has ended well. A run that fails leaves the file as it was.
- **It is no preview of changes.** The run reads the whole plan, probes no atom and shows no change set. Run `lusid preview <machine>` after it to see what the new lock changes.
- **It is held to no lock.** The file need not be there yet, and a package ahead of the old lock refuses nothing. So it is the first road out of every refusal a lock makes.
- **`--select` is refused beside it.** A lock holds the packages of the whole plan.
- **An entry that names no `lock` is refused**, by the machine's id, before anything is started: there is no file to write.

### The yes

Writing a lock picks a version for every package of the machine, and fetches on it. So on a real machine it waits for a yes, before anything is started:

- **In a root and in the dev VM it asks nothing**: with `--root` and with `--dev`.
- **By any other way in it needs `--yes`, or a `y` at the terminal.** With no `--yes`, lusid asks once on the terminal, and anything but `y` or `yes` is a no, which exits `130`. With no `--yes` and no terminal it is refused, and exits `1`. In each case no worker was started and nothing was fetched.
- **The MCP server has no such yes.** Its `plan_preview` takes no word that writes a lock, and writes none.

### A source's instant

A source is at an instant where its own entry on the machine names one: `Snapshot: <ID>` in a `.sources` file, or `snapshot=<ID>` among the options of a one-line entry, with the ID written `YYYYMMDDTHHMMSSZ`. The lock holds that instant as the source's `snapshot`. Lusid picks no instant, and puts no source at one.

- **A source that names no instant is locked all the same**, by each package's version and SHA-256, and lusid names it as it writes the lock:

  ```
  lock: wrote locks/web.lock: 322 package(s) of 3 source(s)
  lock: the source https://apt.example.com/tools stable is pinned to no instant: its entry on the machine names no instant as its `Snapshot`. Its packages are held by version and SHA-256 all the same, until the source drops a version
  ```

  An entry with `Snapshot: enable`, which turns snapshots on and names none, is such a source. So is a source that two entries name, as a `deb` and a `deb-src` entry do, unless each names the same instant.
- **To pin a source, name the instant in its entry**, then write the lock. apt reads a source at an instant only where it knows the archive's snapshot service. An archive names its own in its `Release` file, which apt has to have fetched for that, and apt's configuration names one for some archives where the file names none: Debian's, Ubuntu's and Launchpad's (`Acquire::Snapshots::URI` in `apt-config dump`, and `apt.conf(5)`, apt 3.0.4). An archive with no such service cannot be pinned: over a scratch archive with none, apt 3.0.4 failed every read with `Snapshots not supported`.
- **An ID that is no timestamp is read as no instant.** apt takes any ID its server knows. A lock takes the timestamp form alone, so such a source is held at no instant and named as one. So is a source read at a snapshot that apt's configuration sets and its entry does not.
- The check of how old an index is, is off for the fetch where any source is at an instant, as it is for [a locked install](#what-a-locked-install-is-held-to).

### What it cannot hold

- **A package no source has a file for is left out, and named**, as `lock: by-hand (amd64) at 0.1 is not held: ...`: one installed by hand from a file, or one whose version its source has dropped. A lock holds a package by its file's SHA-256, and no index gives one. A locked machine [leaves such a package alone](#what-a-lock-holds-a-machine-to).
- **A package the plan names that no source of the machine holds fails the run**, by apt's own words, and no lock is written. The source has to be on the machine first: where the plan itself adds it, with an apt-repo item, apply that item before the entry names a lock, or with [`--select`](./cli.md#selecting-a-part-of-a-plan).
- **Two sources that hold different files under one version of a package fail the run**, by the package's name.

## What a lock holds a machine to

Every preview and apply of a locked machine reads what dpkg holds as installed and holds it against the lock, package by package, by name and architecture, but for a package an item wants gone. It reads dpkg's own database, so it fetches nothing.

- **A package behind the lock is a change**, to the lock's version. A preview shows it, and an apply makes it.
- **A package ahead of the lock refuses the run**, a preview and an apply alike, before anything is probed or changed. Lusid never takes a package back to an earlier version. The message names each package and the two roads out: [write the lock again](#writing-a-lock) so that it holds what the machine has, or put the package back by hand.
- **A package an item wants gone is held to no version.** An item with `state: "absent"` removes its package whatever version is installed, ahead of the lock or not.
- **A package the plan installs is installed at the lock's version.** One the plan wants that the lock does not hold refuses the run, by the package's name, before anything is probed.
- **A package the plan does not name is held too**, by one atom of the lock's own: see [`@resource/apt`](./resources.md#on-a-locked-machine). It brings an installed package up to the lock's version, and installs none.
- **A package the lock does not hold is left alone.** So is one the lock holds that is not installed and that no item names.

A lock file that is not there refuses the run by the file's name, before any worker is started. So does a file that is no lock.

## What a locked install is held to

An apply of a locked machine installs a package, or brings one up to the lock's version, in three steps. Each is an operation of the run, and a step that fails ends the apply before the next starts.

1. **Download.** apt's lists are read again, with `apt-get update`. Then every package file the change needs is downloaded, and nothing is installed.
2. **Compare.** The SHA-256 of each downloaded file is held to the lock's `sha256`.
3. **Install.** The files that were compared are installed, each by its path.

What that holds:

- **A file that is not the lock's refuses the install**, by the package's name, with the digest of the file and the one the lock holds. No package is installed whose file was downloaded with it, the ones whose files were right among them.
- **Each epoch of a run downloads and compares its own files.** The apt changes of one epoch are one download, one comparison and one install. So a file that differs in a later epoch ends the apply there, and what an earlier epoch installed stays installed.
- **What is installed is the files that were compared.** The install is shown no source of apt's, so it fetches nothing: a package comes from a compared file or not at all.
- **What an install pulls in is held to the lock too.** A package that comes with the one an item names is downloaded at the lock's version, whatever version apt would pick, and its file is compared as any other. One the lock does not hold refuses the install, by its name, before anything is downloaded.
- **A version the source no longer has fails the apply**, by the package's name and that version, before anything is downloaded. A source with no snapshot service keeps a version only until its vendor drops it. Write the lock again, so that it holds a version the source has.
- **An install that would remove a package is refused.** A change to the lock's version removes nothing.
- **A package that came with another is marked as apt marks one**, as automatically installed, so a later removal reads it as on any machine.

The check of how old a source's index is, apt's `Check-Valid-Until`, is off for the download of a lock that holds a source with a `snapshot`, and on for a lock that holds none. An index read at an instant is as old as the instant, and apt would refuse it as expired. Turning the check off is safe on a locked machine: an old index can bring in no file the lock does not hold. Lusid turns it off with `Acquire::Check-Valid-Until=false` on the command, which is the default of every source (`sources.list(5)` of apt 3.0.4, `Check-Valid-Until`). So it is off for each source of such a lock whose own entry does not set `Check-Valid-Until`, a source with no `snapshot` among them.

The files pass through `apt-lock` in the cache directory of the user lusid runs as on the machine, and are removed once they are installed.

## What a locked machine refuses

Every preview and apply of a locked machine is refused, before anything is probed or changed, where one of these holds. The message names each.

- **A source of apt's that the lock does not hold.** Lusid reads the sources the machine has from apt's own files: the one-line file and each `.list` and `.sources` file of the parts directory that apt reads by its name, where `apt-config` says apt looks. It fetches nothing. A source is one archive and one suite, as the entry writes them, so an entry of two `URIs` and two `Suites` is four sources. Each has to be a `[[source]]` of the lock, by the same `uri` and `suite`. A `/` at the end of an archive is not told apart.
  - An entry with `Enabled: no` is no source of apt's, and is not held to the lock.
  - A `deb-src` entry is a source as a `deb` one is.
  - The message names each source by its archive and suite. The two roads out: write the source into the lock, or take it off the machine.
  - It is the machine's error and not the plan's: the run ends with the kind `Environment`.
- **A fetch of the plan that is not pinned**: a git item whose `version` is no commit's full id, an apt-repo item with no `key_fingerprints`, a pacman, an aur or a brew item that installs, a pacman-upgrade, a brew-refresh or a brew-upgrade item, and an [apt-upgrade or an apt-refresh item](#updating-a-locked-machine). [What an atom fetches](./resources.md#what-an-atom-fetches) has each resource type's answer. The message names each item, and it is a plan error.
- **A source an apt-repo item adds is on the machine from the apply that adds it.** That apply is not refused for it: the source is read before the item is applied. The next run is, unless the lock holds the source. Until then, every package is held to the lock all the same, so nothing the lock does not hold is installed from it.

A machine whose entry names no lock is refused none of these.

## Updating a locked machine

A locked machine is updated by a new lock, never by an item of its plan.

- **Write the lock again, then apply.** [The new lock](#writing-a-lock) holds each package at the version its source has now, and the apply brings each installed package up to it, as [a package behind the lock](#what-a-lock-holds-a-machine-to).
- **A source at [an instant](#a-sources-instant) gains no version until its entry names a later one.** apt reads such a source as it was then. Name the later instant in the source's entry on the machine first, then write the lock.
- **An [`apt-upgrade`](./resources.md#resourceapt-upgrade) item is refused**, by its name, before anything is probed, an apply and a preview alike. It would take each package to the newest version apt's lists hold, whatever the lock holds. The message says so:

  ```
  this machine is locked, and the plan holds a fetch that is not pinned: upgrade in plans/web.lusid (apt-upgrade:packages): an upgrade takes each package to the newest version apt's lists hold, and a locked machine holds each to its lock's version: an update of a locked machine is a new lock. Write the lock again, with `lusid preview <machine> --write-lock`, and leave the item out of a locked machine's plan. Nothing was probed. Pin each fetch as its line says, or leave its item to another run: name the rest of the plan with `--select`
  ```

- **An [`apt-refresh`](./resources.md#resourceapt-refresh) item is refused** the same way: no lock holds what a refresh brings. A locked install [reads apt's lists again itself](#what-a-locked-install-is-held-to), in its download, and holds each package to the lock whatever the lists say.
- **A machine that floats takes both items.** One description may serve both: keep them in a plan file that only the floating machines' entries name.

## What a lock does not hold yet

Neither of these is built.

- **Lusid does not put a source at its instant.** `apt-get update` reads each source as the machine's own configuration has it. A source is read at an instant where its own entry says so, with apt's `Snapshot` field, and [the lock is written with that instant](#a-sources-instant). On a run the lock's `snapshot` is read and held to its form, and turns the expiry check off, and nothing more: a machine whose entry names another instant than its lock, or none, is not refused for it.
- **A flatpak, a flatpak remote and a container's image are not pinned and not refused.** No lock holds one yet.

## See also

- [A locked machine](../guides/locked-machine.md), the guide.
- [`lusid.toml`](./lusid-toml.md#lock), for the key that names a lock.
- [`@resource/apt`](./resources.md#on-a-locked-machine), for what an apt item does on a locked machine.
