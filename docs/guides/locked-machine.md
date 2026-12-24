# A locked machine

Hold a machine to one version of every package: write its lock, build from it, and know what to do when a run is refused. [The lock's reference](../reference/lock.md) has the format and every rule.

## The steps, for an image

```sh
# 1. Name the lock in the machine's entry in lusid.toml:
#      lock = "locks/web.lock"

# 2. Open the base image and mount its root. This step is yours.
sudo mount /dev/loop0p1 /mnt/image

# 3. Write the lock, inside the base root.
sudo lusid --config ./lusid.toml preview web --root /mnt/image --write-lock

# 4. See what the plan changes under the lock, then build.
sudo lusid --config ./lusid.toml preview web --root /mnt/image
sudo lusid --config ./lusid.toml apply web --root /mnt/image --yes

# 5. Commit lusid.toml and locks/web.lock.
```

[Building an image](./building-an-image.md) has the rest of a build. A machine made from no image is locked on the machine itself: leave out `--root`.

## Writing the lock

`lusid preview <machine> --write-lock` reads the lock off the machine and writes it to the file the entry names.

- **Write it where the packages come from**: inside the base root for an image, on the machine itself for one made from no image. Every box made from one image names the image's lock.
- **It holds every package the machine would have**: each installed package at the version an upgrade brings it to, and each package the plan's installs add, with the SHA-256 of its file. It holds every source of apt's the machine has.
- **It fetches apt's lists, and lusid writes nothing else.** The root differs after only under `/var/lib/apt/lists`, and in whatever a hook of the root's own apt configuration writes after an update.
- **It shows no changes.** Preview again, with no flag, to see what the lock changes.
- **Under `sudo`, the file is root's**, and so is its directory where lusid made it. Give both back to yourself before you commit: `sudo chown -R "$USER" locks`.

Read what lusid says as it writes:

```
lock: wrote locks/web.lock: 322 package(s) of 3 source(s)
lock: the source https://apt.example.com/tools stable is pinned to no instant: ...
lock: by-hand (amd64) at 0.1 is not held: ...
```

- **A source pinned to no instant** is locked by version and digest alone. When its vendor drops a version, an apply fails and names the package. To pin a source, name the instant in its own entry: [A source's instant](../reference/lock.md#a-sources-instant).
- **A package that is not held** is one no source has a file for. A locked machine leaves it alone.

### The yes

In a root and in the dev VM, `--write-lock` asks nothing. On a real machine it waits for your yes:

```sh
lusid preview web --write-lock          # asks on the terminal
lusid preview web --write-lock --yes    # asks nothing
```

Writing a lock picks new versions for every package, and fetches on the machine. It is rare, and yours to start. With no `--yes` and no terminal it is refused, and nothing is fetched.

## Building from the lock

Once the entry names a lock that is there, every preview and apply of the machine is held to it, by every way in.

- **The comparison.** Each run reads what dpkg holds as installed and holds it against the lock. A package behind the lock is a change, to the lock's version. A package the plan installs is installed at the lock's version. Nothing is fetched to compare.
- **The download and its check.** An apply downloads every package file first, holds each to the lock's SHA-256, and only then installs the files it compared. What an install pulls in is held to the lock too. A file that differs refuses the install, by the package's name, and nothing of that download is installed.
- **A fetch that is not pinned is refused**, before anything is probed: a git item that follows a branch or a tag, an apt-repo item whose key has no `key_fingerprints`, a pacman, an aur or a brew item that installs, a pacman-upgrade, a brew-refresh or a brew-upgrade item, and an apt-upgrade or an apt-refresh item, since [an update of a locked machine is a new lock](../reference/lock.md#updating-a-locked-machine). Pin it, or take it out of a locked machine's plan.

[What a locked install is held to](../reference/lock.md#what-a-locked-install-is-held-to) and [What a locked machine refuses](../reference/lock.md#what-a-locked-machine-refuses) have each rule.

## When a run is refused

A refusal names what it found, and changes nothing. Each has two roads out: bring the lock to the machine, or the machine to the lock.

| The refusal | What it means | The roads out |
| --- | --- | --- |
| `... package(s) of this machine are ahead of its lock` | A package is installed at a later version than the lock holds: it was upgraded by hand or by `unattended-upgrades`, or the base image is newer than the lock. Lusid never takes a package back. | Write the lock again. Or put the package back by hand. |
| `the plan names ... package(s) that the machine's lock does not hold` | An item installs a package the lock was written without. | Write the lock again. Or take the item out. |
| a source of apt's that the lock does not hold | The machine has a source the lock was written without. | Write the lock again. Or take the source off the machine. |
| a fetch that is not pinned | An item fetches what no lock holds. | Pin the item: a commit's full id, `key_fingerprints`. Or take it out. |
| `an upgrade takes each package to the newest version apt's lists hold` | The plan holds an `apt-upgrade` item, which a locked machine refuses. | Write the lock again, which is how a locked machine is updated. And take the item out. |
| `a refresh brings apt's lists to what its sources hold now` | The plan holds an `apt-refresh` item, which a locked machine refuses. | Take the item out: a locked install reads apt's lists again itself. |
| `the lock file ... is not there` | The entry names a lock that was never written, or was not committed. | Write the lock. Or take `lock` out of the entry, and the machine floats. |
| a downloaded file differs from the lock's `sha256` | The archive serves another file under the lock's version. | Find out why before anything else. A new lock takes the new file. |
| a version its source no longer holds | A source with no instant dropped the version. | Write the lock again. |

Writing the lock again installs nothing: it fetches apt's lists and changes the file, and no refusal stops it, since it is held to no lock. The new lock holds each package at the version its source has now, so the next apply moves the machine forward to it. Read the diff of the lock file before you commit it.

## `unattended-upgrades` on a locked box

Debian's image upgrades itself: `unattended-upgrades` is on in it, and takes Debian's own origins alone. That was read in the image of 2026-11-30. What follows is reasoned from it and from `sources.list(5)`, and was not tried on a locked box.

- **As Debian ships the image, every source is at no instant.** Lusid puts no source at one: a source whose entry names none is read live. So a box built from the image upgrades itself from Debian's archives, gets ahead of its lock, and its next run is refused by name.
- **A source at an instant gains no version.** Where the machine's own entry names the source's `Snapshot`, apt reads the archive as it was then, so an upgrade finds nothing newer there.
- **A vendor's source is left alone** until someone adds its origin to what `unattended-upgrades` takes.
- **So on a locked box**, turn `unattended-upgrades` off with an item of the plan, and move the box forward by writing its lock again. Naming each of Debian's sources at an instant is the other road. It was not tried on the image's own sources, which are `mirror+file:` lists.
