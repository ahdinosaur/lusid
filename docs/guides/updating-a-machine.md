# How to update a machine

Upgrade every package a machine holds. You read each package's new version before you say yes, and a record keeps what moved.

This is for a machine that **floats**: one whose entry names no [`lock`](../reference/lusid-toml.md#lock). [A locked machine](./locked-machine.md) is updated by a new lock instead: see [What lusid does not do](#what-lusid-does-not-do).

## Give the update an entry of its own

An update is an item of a plan: one upgrade item, which names no package and acts on every package its manager holds. Keep it, and the refresh ahead of it, in a plan file of its own:

```yaml
# plans/update-debian.lusid
name: "update-debian"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/apt-refresh"
    id: "refresh"

  - module: "@resource/apt-upgrade"
    id: "upgrade"
    requires: ["refresh"]
```

Then give the machine a second entry that names it:

```toml
# lusid.toml
[machines.desk]
hostname = "desk"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./plans/desk.lusid"
set = "my-project"

[machines.desk-update]
hostname = "desk"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./plans/update-debian.lusid"
set = "my-project-update"
```

- **Why a plan file of its own.** `--select` takes parts of a plan in and has no way to leave one out. So an upgrade item in `desk.lusid` would upgrade the machine at every apply of it. Apart, an apply of `desk` sets the machine up and upgrades nothing that is installed.
  - An install still brings what it needs. apt may take a package the new one depends on to a newer version, and Homebrew one that depends on the new one. On Arch an install [upgrades the whole machine](#on-arch-linux).
- **Why a `set` of its own.** Entries that write one [`set`](../reference/lusid-toml.md#set) are one description. Under `my-project` the update plan would read as `desk` with everything dropped: the run is refused where the set holds a thing lusid made, and otherwise forgets what the set held.
- **`desk-update` holds the machine's update, and it alone.** Put the upgrade item in no other plan file of the machine.
- **The two entries are one machine**, so they give the same `hostname`, `arch` and `os`, and the same `remote` where there is one. One plan file serves the update entry of every machine with that package manager.

## Update it

1. **Check the plan**, with nothing reached:

   ```sh
   lusid check desk-update
   ```

2. **Preview, and read each package**, with the version it has and the version it would come to:

   ```sh
   lusid preview desk-update --no-tui
   ```

   Here one package is behind:

   ```
   [would change] apt-refresh:lists AptRefresh: modified: AptRefresh::Refresh
   [would change] apt-upgrade:packages AptUpgrade: modified, follows a change: AptUpgrade::Upgrade(curl:amd64 8.14.1-1 -> 8.14.1-2)
   ```

   - The `apt-upgrade` line names every package, however many wait. The ask on the terminal names none.
   - A `[would leave]` line names a package the upgrade would not move. That one is yours, by hand.
   - For apt the preview refreshes nothing, so it names what the machine knew of at its last refresh. To see today's versions, run the refresh alone first: `lusid apply desk-update --select apt-refresh:lists`. On Arch the item's preview fetches for itself, and names today's versions: [On Arch Linux](#on-arch-linux).

3. **Approve.** On a terminal this previews once more and asks once. On a yes it brings each package the preview named to the version it named:

   ```sh
   lusid apply desk-update
   ```

   - **Your yes is to this second preview.** Before it, open the `apt-upgrade:packages` row and check that the versions are the ones you read. `Tab` moves to its detail and `j` scrolls there, to the last package. For a long list, going by a file may be easier, as next.
   - **To approve the very preview you read**, write one to a file, read it from its record, and hand the file to the apply:

     ```sh
     lusid preview desk-update --json > preview.jsonl
     lusid runs desk-update                                            # the newest run is that preview
     lusid runs desk-update 20261206-023643-123-preview --no-tui       # read it here
     lusid apply desk-update --change-set preview.jsonl
     ```

     This needs no terminal where the machine's `sudo` asks for no password. Where it does ask, the apply [waits ten minutes for someone to type it](../reference/cli.md#a-step-that-needs-root), then ends with nothing changed. On Arch the preview waits that way too, before the apply: its fetch runs under `sudo`.
   - `--yes` shows nobody a version.

4. **Read what moved**, in the run's record:

   ```sh
   lusid runs desk-update
   lusid runs desk-update 20261206-023643-123-apply --no-tui
   ```

   The first lists the runs your account made on the machine, or root's where the entry has a `remote`. Those of `desk` are among them: the `plan` column tells them apart. The second shows one, with each package that moved:

   ```
   [versions] apt: 1902 package(s) installed before the run's first package change
   [versions] apt: 1902 package(s) installed as the run ended, and 1 differs from before its first package change
   [versions] apt: curl:amd64 8.14.1-1 -> 8.14.1-2
   ```

   With `--json` the record gives [both version lists whole](../reference/cli.md#the-versions-before-and-after).

A rehearsal of `desk-update` proves little: `--dev` gives each entry a VM of its own, so that one holds none of what `desk` installs.

## When the apply stops

A yes is held to the versions it showed. Where the machine would now come to others, the apply stops before the upgrade and names the packages that differ, or the first of them and a count of the rest:

```
curl:amd64 8.14.1-1 -> 8.14.1-3 (approved: 8.14.1-1 -> 8.14.1-2)
```

- **Most often a newer version came out**, or the refresh of this very run brought one. So a machine whose package lists are old takes two rounds.
- **Nothing was upgraded.** The refresh ahead of the upgrade has run.
- **Preview again.** On a terminal the screen offers it, as `Preview again?`. That preview shows the new versions, and a yes to it approves them. An apply of a change set exits `3`: preview again, and hand it the new file.
- A version that moves in the last moment, after the apply looked, fails the upgrade's own check instead. The run ends as failed with nothing upgraded, and its screen offers no preview: start one yourself. winget's upgrade [differs here](../reference/resources.md#resourcewinget-upgrade).

[Approving an apply](../reference/cli.md#approving-an-apply) has every case.

## Run checks after an update

Hang them on the upgrade item, as its [`on_change`](./hooks.md):

```yaml
  - module: "@resource/apt-upgrade"
    id: "upgrade"
    requires: ["refresh"]
    on_change:
      - module: "@operation/command"
        params: { command: "/usr/local/sbin/after-an-update" }
```

- They run where the upgrade ran, and not where nothing waited.
- A check that fails ends the run as failed. The packages stay upgraded, and the next apply of `desk-update` [runs the check again](./hooks.md#gotchas).
- **On Windows there are none yet.** No operation is for Windows, so an `on_change` there is a mistake in the plan. Run your checks by hand after the apply.

## What differs by package manager

| | The upgrade | The refresh ahead of it | Who applies it |
| --- | --- | --- | --- |
| [Debian, Ubuntu](#on-debian-and-ubuntu) | `@resource/apt-upgrade` | `@resource/apt-refresh` | someone with `sudo` |
| [Arch Linux](#on-arch-linux) | `@resource/pacman-upgrade` | none: the item fetches for itself | someone with `sudo` |
| [macOS](#on-a-mac) | `@resource/brew-upgrade` | `@resource/brew-refresh` | the account that owns Homebrew |
| [Windows](#on-windows) | `@resource/winget-upgrade` | none: winget's own | an administrator, and each user |

No manager says as data when it was last refreshed, so a preview of apt's, Homebrew's or winget's item does not say how old its answer is. One of pacman's item does: it fetched pacman's databases itself, as it ran.

### On Debian and Ubuntu

The example above is the whole of it. On a machine with two accounts the administrator applies the update entry, since both items need root.

Yours by hand:

- **A package apt keeps back**, named as left: `apt-get -s install <package>` shows why, and changes nothing. [The reference](../reference/resources.md#resourceapt-upgrade) has the way out for each reason.
- **A configuration file you changed.** It stays as it is, and the package's new one lies beside it as `<file>.dpkg-dist`.
- **Packages nothing needs any more**: `apt autoremove`.

### On Arch Linux

The plan file holds one item:

```yaml
  - module: "@resource/pacman-upgrade"
    id: "upgrade"
```

**There is no refresh item, and you type no refresh.** Arch says to never run `pacman -Sy` by itself: until the upgrade behind it has run, a package you install is built against versions the machine does not have. So the item fetches for itself, and one yes updates the machine:

```sh
lusid apply arch-desk-update
```

- **The preview names today's versions.** It fetches pacman's databases into a directory of lusid's own and reads them there. The machine's own databases stay as they were, so a no leaves the machine as it was.
- **The apply brings the machine's own databases up to date just ahead of its `pacman -Su`**, and only where the versions are still the ones you approved.
- **A preview asks for the `sudo` password**, as it starts, on a machine whose `sudo` asks for one: its fetch runs under `sudo`. `lusid apply` on a terminal asks once for its preview and its apply, so you type it before the preview and not after your yes. With no terminal, as under `--no-tui` or `--json`, the preview [waits ten minutes for someone to type it](../reference/cli.md#a-step-that-needs-root), then ends with nothing read.
- **A preview needs the network.** With no server reached it fails by pacman's own words, and never reads as up to date.
- **Where the upgrade itself fails**, as on a download, the machine's databases are already the new ones. The run says so: install nothing until `sudo pacman -Su` has made the upgrade or said why it cannot.
- **An install under the machine's other entry upgrades the machine too.** A `pacman` item that installs a package runs `pacman -Syu` first, to versions no preview named. The run's record holds them.

[What a preview fetches](../reference/resources.md#what-a-preview-fetches) and [A refresh on Arch](../reference/resources.md#a-refresh-on-arch) have the reasons.

Yours by hand:

- **A package another one replaces**, named as left: `sudo pacman -Syu` asks before it replaces. Do it soon, since Arch supports no machine that is upgraded in part.
- **A package `pacman.conf` holds back**, named as left.
- **An upgrade pacman says conflicts.** The preview fails and names the two packages, and nothing is upgraded until the conflict is gone. Where its words say the machine holds one of them, `sudo pacman -Syu` asks whether to remove it. [The reference](../reference/resources.md#resourcepacman-upgrade) has the conflicts a preview does not show: the apply then fails with no package changed and the machine's databases already the new ones, as where the upgrade itself fails, above.
- **AUR packages.** No item upgrades one, and none is named: use your helper.
- **A configuration file you changed**: the new one is `<file>.pacnew`.

### On a Mac

```yaml
  - module: "@resource/brew-refresh"
    id: "refresh"

  - module: "@resource/brew-upgrade"
    id: "upgrade"
    requires: ["refresh"]
```

- **Give the update entry [`side = "user"`](../reference/lusid-toml.md#side), and apply it as the account that owns Homebrew.** Homebrew never runs as root, so lusid starts no `sudo` in such an apply.
- **It needs** `jq`, and a Homebrew from 5.1.13 on. Run `brew update` once by hand on an older one.
- **The refresh moves Homebrew itself** to its newest version, which no preview names, and Homebrew may migrate a package as it does. To see the real versions in the first preview: `lusid apply mac-update --select brew-refresh:homebrew`.
- **An upgrade may install a package no preview named**, one a new version depends on. The run's record holds it.
- **An upgrade may quit an application that is running**, and opens it again after.
- **Each item has been applied on one Mac**, over a Homebrew made for the proof, outside Homebrew's standard place. The refresh moved Homebrew and one tap, and the upgrade moved one formula and left a pinned one. No application has been upgraded by it yet, and nothing in a Homebrew in its standard place, so watch the first of each.

Yours by hand:

- **A package someone pinned**, named as left: `brew unpin <package>`.
- **A cask whose version is `latest`**: it is never named, since only a download tells whether it is behind.
- **A cask whose installer asks for a password.** Its upgrade fails: run `brew upgrade --cask <cask>` yourself.
- **A package that waits on every run.** Homebrew skips or refuses some it says are waiting, such as one it has disabled. [The reference](../reference/resources.md#resourcebrew-upgrade) says which.
- **Old versions**, which stay beside the new: `brew cleanup`.

### On Windows

One plan file holds both scopes, under one update entry with no `side`:

```yaml
  - module: "@resource/winget-upgrade"
    id: "upgrade"

  - module: "@resource/winget-upgrade"
    id: "upgrade-for-everyone"
    params:
      sudo: true
```

- **Each person applies it once, in their own session**, for the packages of their own. **An administrator applies it once, in an administrator's session**, for the machine's. Each run says what it leaves to the other.
- **There is no refresh item.** winget fetches its own index where its copy is more than about 15 minutes old.
- **An upgrade may install or upgrade a package no preview named**, one a new version depends on. The run's record holds it.
- **One apply of the item has run on a Windows machine**, and it upgraded one portable program of a user's own. No packaged app, no program with an installer and nothing of the machine's has been upgraded by it yet, so watch the first of each.

Yours by hand:

- **A package whose installed version winget cannot tell**, named as left, at `Unknown`.
- **A package someone pinned, and a program winget cannot match**: neither is named.
- **A package that fails on every run.** winget refuses some it says are waiting, and the others are still upgraded. [The reference](../reference/resources.md#resourcewinget-upgrade) says which.
- **An app that was open** may stay at its old version until it is closed.

## What lusid does not do

- **Update a locked machine by an item.** Both of apt's items are refused by name there, and so are the others. [Write the lock again](./locked-machine.md#writing-the-lock), then apply. Give such a machine no update entry: one that leaves out the `lock` would take packages ahead of it, and the locked entry's next run is then refused.
- **Install Windows' or macOS's own updates.** Those are the system's, at a person's click.
- **Restart the machine**, or say that it needs a restart.
- **Take an update back.** The record says which versions were there before, and putting one back is yours. Only [a lock](./locked-machine.md) holds a machine to a version.
