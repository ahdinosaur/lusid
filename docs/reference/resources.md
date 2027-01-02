# Resources reference

Every built-in `@resource/<id>` module and its parameters.

Param types use the [plan-syntax vocabulary](./plan-syntax.md#param-schema): `string`, `number`, `boolean`, `list`, `host-path`, `target-path`.

The catalog leads, and this page follows it. Each type declares its params as data beside its parser, a test holds the two together, and the MCP tool [`resource_types`](./cli.md#tools) returns that catalog. This page says the same in prose, with examples and with what each type does. Where the two differ, the catalog is right and this page is the bug. A test holds that each type's section here names every param and every `state` the catalog holds for it.

---

## Systems

Every type says which systems it is for, and lusid refuses an item of a type on a system the type is not for. The system is the `os` the machine's [entry](./lusid-toml.md#os) declares, never one read off a machine, so [`lusid check`](./cli.md#check) finds the mistake, at the item's `module`:

```
[mistake] mac (plan): plans/mac.lusid:5:13: Failed to convert plan item to resource: `@resource/apt` is not for macos: it is for linux
```

A preview and an apply end with the same error, before any probe.

| Resource | The systems it is for |
| --- | --- |
| `apt` | linux |
| `apt-refresh` | linux |
| `apt-repo` | linux |
| `apt-upgrade` | linux |
| `aur` | linux |
| `brew` | macos |
| `brew-refresh` | macos |
| `brew-upgrade` | macos |
| `command` | linux, macos |
| `defaults` | macos |
| `directory` | linux, macos, windows |
| `file` | linux, macos, windows |
| `flatpak` | linux |
| `flatpak-remote` | linux |
| `git` | linux, macos |
| `group` | linux |
| `launchd` | macos |
| `pacman` | linux |
| `pacman-upgrade` | linux |
| `podman` | linux |
| `registry` | windows |
| `scheduled-task` | windows |
| `secret` | linux, macos |
| `systemd` | linux |
| `user` | linux, macos, windows |
| `windows-service` | windows |
| `winget` | windows |
| `winget-upgrade` | windows |

- A system is the `type` of an entry's `os`: `linux`, `macos` or `windows`. Its distribution and its version are no part of it, so `apt` is for an Arch entry as it is for a Debian one, and an Arch machine with no `dpkg-query` then fails the item's probe.
- No type is for every system. A system lusid learns later is refused by each type until the type names it.
- `file`, `directory`, `registry`, `scheduled-task`, `user`, `windows-service`, `winget` and `winget-upgrade` are for `windows`, and no other type is yet. A plan for a Windows entry that holds an item of another type has a mistake at that item, which names the type and `windows`.
- A type that is for a system may still refuse a param there, at the param and by its name: a [`file`](#on-windows) and a `directory` take no `mode`, no `user`, no `group` and no `state: "linked"` for `windows`, and a [`user`](#resourceuser) takes no `system` for `macos`, and [seven params less](#a-user-on-windows) for `windows`.
- No [operation](./operations.md) is for `windows` yet, so an `on_change` in a Windows entry's plan is a mistake at the hook, which names the operation.
- One plan for several systems picks its items by [`system.os`](./system.md#branching-on-os), so that each machine's plan names only types for its system.
- The MCP tool [`resource_types`](./cli.md#tools) lists each type's `systems`. A test holds this table to that list.

---

## Target paths

A `target-path` a resource takes is absolute and spelled one way: with no `.` or `..` part, no empty part, so no `//`, and no `/` at its end, but for `/` itself. `/etc/nginx/nginx.conf` passes. `/etc/nginx/../nginx/nginx.conf`, `/etc//nginx/nginx.conf` and `/etc/nginx/` are each an error at the path's place.

A path is spelled for the system its machine's [entry](./lusid-toml.md#os) declares, whatever machine reads the plan. So a check on Linux takes `C:\Users\ada` in a Windows entry's plan, and refuses it in a Linux entry's. And a Unix path in a Windows entry's plan is an error at the path:

```
[mistake] desk (plan): plans/desk.lusid:9:13: Failed to convert plan item to resource: Failed to parse parameters for resource: Failed to parse field "path": Target-path string "/etc/motd" must start at a drive's root for windows, as "C:\Users"
```

For a Windows entry the one spelling is:

- A drive's letter, `:\`, then the parts with one `\` between them: `C:\Users\ada\notes`. A plan's string writes each `\` twice, as `"C:\\Users\\ada"`. A path [joined](./plan-syntax.md#rimu-features-useful-in-plans) by `target_path(...) + "notes"` needs none written.
- No `/`, no `.` or `..` part, no empty part, and no `\` at the end, but for a drive's root, `C:\`.
- No path with no drive, and none that starts `\\`: a share's path, `\\server\share\x`, and a device's or a verbatim one, `\\.\x` and `\\?\C:\x`.
- Each part is a name Windows takes as it is written. It holds none of `< > : " | ? *` and no character below a space. It does not end in a space or a period, which Windows drops. And it is no device's name, with an extension or without: `CON`, `PRN`, `AUX`, `NUL`, and `COM` or `LPT` before a digit from `1` to `9` or one of `¹`, `²` and `³`, in any case.

Then:

- One location has one spelling in every plan, so the thing there has one [key](#keys).
- Another spelling is refused, never rewritten. Taking a `..` out by the text would name another file where the part before it is a symlink, and a `/` at the end asks that the path be a directory.
- The rule goes by the text alone. No symlink is followed, so two paths that pass may still reach one file. And Windows reads a name in any case, so `C:\Users\ada\Notes`, `C:\Users\ada\notes` and `c:\Users\ada\notes` all pass and are one directory there. They are three [keys](#keys), which lusid compares by their text: write a path one way.
- A `target-path` param a plan [declares](./plan-syntax.md#param-schema) is held to the same rule, typed or a string, so another spelling is an error at the value its caller wrote, even where no resource reads it as a path.

---

## Keys

Every atom has a key, which says what it is on the machine: its resource type, what names the thing there, and the aspect of the thing where one item makes several atoms. The key is the atom's identity. It is the same in two runs and on two machines, and in two plans wherever the item that declares the atom stands. A `command` atom is the one exception: nothing on the machine names it, so its key holds its item's path and moves with the item. Where an atom is declared is its [path](./plan-syntax.md#paths).

Written as one string, a key is its head, a `:`, then its name:

```
apt:curl
file:/etc/nftables.conf
file.mode:/etc/nftables.conf
file:C:\Users\ada\notes\motd.txt
systemd@user:syncthing.service
command:web/migrate
```

- The head starts with the resource type, as a plan names it after `@resource/`.
- `@user` follows the type for a thing that is the user's own, the user the run is as: a unit of that user's systemd instance, an app or a remote of that user's flatpak installation, a rootless container, a setting of that user's defaults, a launchd job of that user's login domain, a winget package installed for that user, the upgrade of that user's winget packages. With no `@user`, the thing is the machine's own, but for two types. A `registry` value's name opens with its hive, which says whose it is. A `scheduled-task` has one key whoever the task is for.
- `.` and an aspect follow for an atom that holds one aspect of a thing, as a file's `mode`. With no aspect, the atom is the thing itself: that it is there, and what it holds.
- The name is everything after the first `:`, as the plan gives it. A `brew` key's name opens with the package's kind, `formula/` or `cask/`. A Windows path holds a `:` of its own, after its drive, which is part of the name.

A key with an aspect is a key of its own: a preview answers for it apart, and a machine's [list](./list.md) names it apart. A list that takes a file's content and its mode holds `file:<path>` and `file.mode:<path>`, each with the change it takes.

The type and the aspect hold only the letters `a` to `z` and `-`, so the head ends at the first `:` and a key reads one way, whatever its name holds. Every key holds a `:`, which no `id` and no path can, so a key reads as neither.

| Resource | The keys of its atoms |
| --- | --- |
| `apt` | `apt:<package>`, one for each package. On a [locked machine](#on-a-locked-machine) there is one key more, `apt.lock:packages`, which no item declares. |
| `apt-refresh` | `apt-refresh:lists`, whatever item declares it. The name is the fixed word `lists`: apt holds one set of lists on a machine, and the item refreshes all of them. |
| `apt-repo` | `apt-repo:<name>`. |
| `apt-upgrade` | `apt-upgrade:packages`, whatever item declares it. The name is the fixed word `packages`: apt holds one set of packages on a machine, and the item acts on all of them. |
| `aur` | `aur:<package>`, one for each package. |
| `brew` | `brew:formula/<package>` for a formula and `brew:cask/<package>` for a cask, one for each package. A formula and a cask of one name are two things on one machine, so the kind is in the name. |
| `brew-refresh` | `brew-refresh:homebrew`, whatever item declares it. The name is the fixed word `homebrew`: a refresh moves Homebrew whole, its own code and each tap beside its package data, and Homebrew holds no lists to name it for. |
| `brew-upgrade` | `brew-upgrade:packages`, whatever item declares it. The name is the fixed word `packages`: Homebrew holds one set of packages for the user who owns it, and the item acts on all of them. |
| `command` | `command:<path>`, the item's path. Nothing on the machine names what a command does, so where it is declared names it. |
| `defaults` | `defaults@user:<domain>/<key>` for a setting of the run's user, and `defaults:<domain>/<key>` with `sudo: true`, for the machine's. A domain holds no `/`, so the name reads one way. One key name in two domains is two keys, and so is one setting of the user's and of the machine's. |
| `directory` | `directory:<path>`, then `directory.keep-only:<path>`, `directory.mode:<path>`, `directory.user:<path>` and `directory.group:<path>`, one for each of those fields the item sets. For a Windows entry only the first two: it takes no `mode`, `user` or `group`. |
| `file` | `file:<path>`, then `file.mode:<path>`, `file.user:<path>` and `file.group:<path>`, one for each of those fields the item sets. For a Windows entry only `file:<path>`. |
| `flatpak` | `flatpak:<name>`, or `flatpak@user:<name>` with `user: true`. |
| `flatpak-remote` | `flatpak-remote:<name>`, or `flatpak-remote@user:<name>` with `user: true`. |
| `git` | `git:<path>`. |
| `group` | `group:<name>`. |
| `launchd` | `launchd@user:<name>` for a job of the run's user, with `user: true`, and `launchd:<name>` for the machine's. The name is the job's label. One label in the two domains is two jobs, and so two keys. |
| `pacman` | `pacman:<package>`, one for each package. |
| `pacman-upgrade` | `pacman-upgrade:packages`, whatever item declares it. The name is the fixed word `packages`: pacman holds one set of packages on a machine, and the item acts on all of them. |
| `podman` | `podman@user:<name>`, or `podman:<name>` with `sudo: true`, which picks root's containers. |
| `registry` | `registry:<key>\\<name>`: the key as the plan writes it, from its hive, then two `\` and the value's name, as `registry:HKCU\Software\Example\\greeting`. A key holds no two `\` together, so the name reads one way, whatever the value's name holds. One value name under two keys is two keys, and so is one key in the two hives. |
| `scheduled-task` | `scheduled-task:<name>`, for a task of the run's user and for one of the machine's alike. The name is the task's own, as the item writes it. The Task Scheduler has one tree of names for the machine and every user of it, so one name is one task there, and no scope tells two apart. |
| `secret` | A file's keys: `file:<path>` and `file.mode:<path>`, then `file.user:<path>` and `file.group:<path>` where the item sets them. |
| `systemd` | `systemd:<name>`, or `systemd@user:<name>` with `user: true`. The name is the unit's whole name, as `nginx.service`, so one unit has one key. |
| `user` | `user:<name>`. |
| `windows-service` | `windows-service:<name>`. The name is the service's own, as the item writes it. |
| `winget` | `winget@user:<id>` for a package of the run's user, and `winget:<id>` with `sudo: true`, for the machine's. The id is the package's full id, as the item writes it. One id in the two scopes is two packages, and so two keys. |
| `winget-upgrade` | `winget-upgrade@user:packages` for the packages of the run's user, and `winget-upgrade:packages` with `sudo: true`, for the machine's, whatever item declares it. The name is the fixed word `packages`: winget holds one set of packages in each scope, and the item acts on all of its scope's. |

What a key leaves out:

- What the item asks of the thing: its `state`, its content, a package's being installed. Two items that ask different things of one file have one key.
- `sudo` on a file, a directory, a secret or a command, which is how the thing is reached. Nor is it in a scheduled task's key, though there it says whose the task is: one name is one task. On a podman container `sudo` picks root's, another container of the same name, so it is in the key.

One key is of no item: `apt.lock:packages`, on a [locked machine](#on-a-locked-machine). The worker makes its atom from the machine's lock, so the atom has no path, its name is the fixed word `packages` and no plan gives it, and its aspect `lock` marks it as the lock's own. No package can have that key: a package's key has no aspect.

Two items whose atoms have one key manage one thing, and [must agree on it](#two-items-one-key).

A key goes by the plan's text and its type, so it does not tell that two keys are one thing in these cases:

- Two types that manage one thing: a `file` and a `directory` at one location, a `pacman` and an `aur` item for one package, an `apt-repo` and a `file` at its sources file.
- A name the machine reads two ways: a unit's alias, as `sshd.service` for `ssh.service` on Debian 13, a package with its architecture, as `curl:amd64` for `curl`, and a Homebrew package by another of its names, as `python` for `python@3.13`.
- A run as root, where the user's own containers are root's.
- Two locations that reach one file through a symlink.
- Two Windows paths that differ only in the case of a letter, which Windows reads as one.
- Two names of a [user on Windows](#a-user-on-windows) that differ only in the case of a letter, which Windows reads as one account.
- Two keys or two value names of the [registry](#resourceregistry) that differ only in the case of a letter, which Windows reads as one value.
- Two names of a [scheduled task](#resourcescheduled-task) that differ only in the case of a letter, which Windows reads as one task.
- Two names of a [Windows service](#resourcewindows-service) that differ only in the case of a letter. Windows reads a service's name in any case, so both are one service.
- Two ids of a [winget](#resourcewinget) package that differ only in the case of a letter. winget finds a package by one spelling of its id alone, so the other names nothing it can install.

### Two items, one key

Two items may declare one thing, in one plan file or in two. Their atoms of one key must agree, and are then [one atom](../concepts/plans.md#two-items-one-thing). Where they do not, the run ends as a key conflict that names the key and every item that declares it, before any resource is probed or changed:

```text
run failed (key-conflict): items that declare file:/etc/motd want different things for it: motd in plan.lusid, web/motd in plans/web.lusid
```

Two atoms agree when they ask the same of the thing and reach it the same way:

- **Every field the item sets is the same.** A field left out is its default, so `remote: "flathub"` agrees with no `remote`.
- **A list is compared as it is written**, in its order. `keep_only: ["a", "b"]` and `keep_only: ["b", "a"]` do not agree. Nor do two `append_users` or `append_groups` lists that name different accounts: the lists are not joined.
- **A source is compared by its name**, never by what it holds. Two files sourced from two host files do not agree, though the two hold the same bytes today, since they part once one is edited.
- **A source's name is its place in the project: the plan file's directory, then what the plan writes, spelled one way by its text**, each `.` dropped, and each `..` taken out with the part before it. So `./motd` and `./files/../motd` agree, and so does one host file that plan files in two directories each reach by a relative path. No symlink is followed, so two paths that reach one file through a symlink do not agree. A source outside the project has no name: a path that leads there is [an error at the path](./plan-syntax.md#module-forms).
- **`sudo` is compared too.** Two items that reach one file, one with `sudo: true` and one without, do not agree: `sudo` decides who a new file belongs to.
- **Each key is compared apart.** Two `file` items that agree on a file's content and not on its `mode` conflict on `file.mode:<path>` alone.

What the atoms of each type compare:

| Resource | Two atoms of one key agree when they have the same |
| --- | --- |
| `apt`, `aur`, `brew`, `pacman` | `state`: an item that wants a package installed and one that wants it gone do not agree. |
| `apt-refresh`, `apt-upgrade`, `brew-refresh`, `brew-upgrade`, `pacman-upgrade` | Nothing: an item takes no param, so two of them always agree. |
| `apt-repo` | `state`: an item that wants the repository there and one that wants it gone do not agree. Then `uris`, `suites`, `components`, `types`, `architectures`, `enabled`, `key_url` and `key_fingerprints`. |
| `command` | Every field. Two command atoms have one key only where two items have one path, a [duplicate id](../concepts/dependencies.md#causality-ids-must-be-unique). Where the two differ, the key conflict comes first and names that path twice. |
| `defaults` | `state`, then `type` and `value`. One number as an `int` and as a `float` does not agree. |
| `directory` | `directory:<path>`: `state`, and `source` where it has one. `directory.keep-only:<path>`: the list. `directory.mode:<path>`, `directory.user:<path>` and `directory.group:<path>`: the value. Each of them: `sudo`. |
| `file` | `file:<path>`: `state`, and `source` where it has one. `file.mode:<path>`, `file.user:<path>` and `file.group:<path>`: the value. Each of them: `sudo`. |
| `flatpak` | `state`, then `remote` where present and `delete_data` where absent. |
| `flatpak-remote` | `state`, and `url` where present. |
| `git` | `repo`, `version`, `update` and `force`. |
| `group` | `state`, then `gid`, `system` and `append_users` where present. |
| `launchd` | `loaded`, and `plist` where the job is to be loaded. |
| `podman` | `state`, then every field of a present container. |
| `registry` | `state`, then `type` and `data`. One number as a `REG_DWORD` and as a `REG_QWORD` does not agree, nor one string as a `REG_SZ` and as a `REG_EXPAND_SZ`. |
| `scheduled-task` | `state`, then `program`, `arguments`, `sudo` and `account`. A task of the user's and one of the machine's by one name do not agree. |
| `secret` | As a `file`, with the secret's `name` where a file has its `source`. A secret and a `file` item at one path never agree on `file:<path>`. |
| `systemd` | `enabled` and `active`. |
| `user` | `state`, then every field of a present account, or `remove_home` where absent. |
| `windows-service` | `state`, then `start` and `running`, and `program` and `account` where the item has them. |
| `winget` | `state`. |
| `winget-upgrade` | Nothing: the item's one param, `sudo`, picks the key, so two atoms of one key always agree. |

Two items that agree are one atom: it is probed once, and applied once where it differs from the machine.

## Probes a preview cannot make yet

A [preview](./cli.md#preview) probes every atom before anything is applied. A probe may then need something that an earlier item of the plan is still to put on the machine: a `flatpak` item's probe runs `flatpak`, which an `apt` item of the same plan installs.

Such an atom is **unknown** in the preview's change set, where both of these hold:

- Its resource type says so, from what the probe met: a program the probe starts is not on the machine, or, for a `windows-service` item with no `program`, no service has the name, or, for an `apt` item that wants a package installed, apt cannot build its package cache. The table below has each type.
- Something the atom [requires](../concepts/dependencies.md) is still to be applied: an atom it requires would change or is unknown itself, or requires one that is, however far back.

So give the item its order: an item whose probe runs a program that another item installs `requires` that item.

- An atom whose probe can answer, behind no probe that failed, is never unknown. Its change is predicted from what is on the machine now, and marked `follows_a_change`.
- Where nothing the atom requires is still to be applied, nothing in the plan can put the missing thing there. The probe has failed. An apply ends there. A preview marks the atom as failed and goes on: see [A probe that fails](./cli.md#a-probe-that-fails).
- An atom that requires one whose probe failed, directly or through other atoms, is unknown too, whatever its own probe could say: a preview does not probe it.
- A probe that fails any other way has failed, whatever its atom requires. A program that started and then failed is never read for why: its message is never read, and its exit is an answer only where the table below says so.
- On Linux and on macOS the program that starts under `sudo: true` is `sudo`, which exits 1 where it refused and where the program it was to run is not there, and 1 is a program's own exit too. So a probe that reads its answer from an exit asks through `sh`: `sudo -A sh -c <script> <program> <arguments>`. The script looks for the program, runs it, and exits with a code of its own for each ending, none of them 1. The probe then answers only where the program ran:
  - A `sudo` that ran nothing has failed the probe, whatever the reason: it asked for a password, its policy said no, or it may not run `sh`. Its message is in the error and is never read.
  - A program that is not there, as the user `sudo` runs it as finds it, is a program that is not on the machine: the atom is unknown or its probe has failed, as above.
  - So `sudo` must grant the user `sh`, and not the program alone.
- On Windows no `sudo` starts: an administrator's run makes the probe of an item with `sudo: true` itself, as it makes any other.
- An apply probes an atom once what it requires has been applied, so no atom is unknown in an apply.

What each type's probe does where what it rests on is not there:

| Resource | Its probe | Its atom can be unknown where |
| --- | --- | --- |
| `apt` | Runs `dpkg-query`, then `apt-get -s`, a simulation that writes nothing, where the atom would change the package, and `apt-cache gencaches` where apt refuses an install's simulation, which writes nothing either. A package that is not installed is an answer, and so is one apt's lists do not hold yet. A simulation that gave no answer fails the probe: see [`apt`](#resourceapt). | `dpkg-query` is not on the machine, or `apt-get` is not where the atom wants an installed package gone. Or, for an atom that wants a package installed, apt refuses the simulation and then cannot build its package cache, or `apt-cache` is not on the machine to build it. |
| `apt-refresh` | Reads nothing off the machine and fetches nothing: nothing says what a refresh would bring but the refresh. Its answer is that apt does not tell when its lists were last refreshed. | Never. |
| `apt-repo` | Reads the sources file and the key file. A file that is not there is an answer. | Never. |
| `apt-upgrade` | Runs `dpkg-query`, for the version each package is installed at, then `apt-get -s upgrade --with-new-pkgs`, a simulation that takes no lock and writes nothing, then `apt-cache show --no-all-versions` for each installed package, which gives the version apt would install and keeps no cache: a newer one that the upgrade does not install is a package it leaves. It runs no `apt-get update`, so it reads the lists apt has. Nothing waiting is an answer. A simulation that would remove a package, or take one back to an older version, fails the probe. | `dpkg-query`, `apt-get` or `apt-cache` is not on the machine. |
| `aur`, `pacman` | Runs `pacman -Q <package>`, and reads the package by its own name: a package that only provides the name is another package, so the item's is not installed. Then a `pacman` that only prints what it would do (`--print`), which changes nothing, where a `pacman` atom would install the package or either would remove it. A package that is not installed is an answer, and so is one pacman's databases do not hold yet. A print that gave no answer fails the probe: see [`pacman`](#resourcepacman). Where an installed package only provides a `pacman` item's name, and the print of the install names no package of that name, the probe fails by both names. Where the machine holds nothing under a `pacman` item's name and the print names other packages alone, `pacman -Sgq` says whether the name is a group's, and the probe fails by the group's packages or by what the print names. The removal of a dropped item of such a name runs `pacman -Q` once more, for each installed package, and fails while the machine holds one its install added. | `pacman` is not on the machine. |
| `pacman-upgrade` | Asks `pacman-conf` for the path of pacman's databases and for its repositories, as the run's user. Fetches pacman's databases into a new directory of lusid's own under `/var/lib/lusid/pacman`, with `pacman -Sy --dbpath <that directory>` under `sudo`, and removes the directory once it has read from it. The machine's own databases are not written. It then runs `pacman -Q`, for the version each package is installed at, `pacman -Su --print --dbpath <that directory>`, pacman's own print of what an upgrade would install, which takes no lock and changes nothing, and `pacman -Qqu --dbpath <that directory>`, the names pacman counts as out of date, each as the run's user. Where a package of the print would replace an installed one, the print is made again with that one ignored, with a `pacman -T` first where the print's `replaces` holds a version, and where `pacman.conf` holds a package back, one more print names the version that waits for it. Where a package of the print names another in its `conflicts`, a `pacman -T` says which of those the machine meets, and a `pacman -Qq` of each one met names the installed package that meets it. A fetch that fails ends the probe by pacman's words, and so does one that brings no database for a repository pacman lists, by the repository's name: nothing is read after either. Nothing waiting is an answer. A line of a print that is no package at a version fails the probe, and so does a conflict, by both packages. | `pacman` or `sudo` is not on the machine. |
| `brew` | Runs `brew info --json=v2 --installed`, Homebrew's inventory of what is installed, as the run's user and never under `sudo`. A package the inventory does not hold is an answer: not installed. Output that is not that JSON fails the probe. | `brew` is not on the machine. |
| `brew-refresh` | Starts no `brew`, reads nothing off the machine and fetches nothing: nothing says what a refresh would bring but the refresh. Its answer is that Homebrew does not tell when it was last refreshed, and it holds no version of Homebrew. | Never. |
| `brew-upgrade` | Runs `brew list --versions --json`, for the versions each package is installed at, then `brew outdated --json=v2`, Homebrew's list of what waits, each as the run's user and never under `sudo`. It runs no `brew update`, so it reads the package data Homebrew has. Nothing waiting is an answer. Output that is not that JSON fails the probe, and so does a package that waits and that the list of installed packages does not hold. | `brew` is not on the machine. |
| `command` | Runs `is_installed`. A non-zero exit is an answer: not installed. Under `sudo: true` it runs under `sudo`, and a `sudo` that ran nothing fails the probe. | The program `is_installed` names is not on the machine, or `sudo` under `sudo: true`. |
| `defaults` | Runs `defaults read-type`, then `defaults read` where the key holds a boolean, an integer, a float or a string. A key that is not set is an answer, and so is a domain that is not there. Any other failure of `defaults` fails the probe, and so does output that is no type or no value of its type. With `sudo: true` each runs under `sudo`. | `defaults` is not on the machine, or `sudo` under `sudo: true`. |
| `directory`, `file`, `secret` | Reads the file system. A path that is not there is an answer, for the thing and for its mode and its owners. Under `sudo: true` each read runs under `sudo`, but on Windows, where an administrator's run reads as itself. | Under `sudo: true`, `sudo` is not on the machine, on Linux and macOS. Otherwise never. |
| `flatpak` | Runs `flatpak`. An application that is not installed is an answer. | `flatpak` is not on the machine. |
| `flatpak-remote` | Runs `flatpak`. An installation that is not set up is an answer: the remote is absent, or shipped where a package ships it: see `@resource/flatpak-remote`. | `flatpak` is not on the machine. |
| `git` | Where the checkout's directory is not there, answers absent and runs nothing. Otherwise runs `git`. | The directory is there, and `git` is not on the machine. |
| `group` | Asks the C library for the group, and starts no program. A group that is not there is an answer. A lookup that failed is not, and fails the probe. The C library reports a failure only of the last service `nsswitch.conf` lists for the database: where an earlier one fails and the last says no such group, the answer is still absent. | Never. |
| `launchd` | Runs `launchctl print` for the job in its domain, as the run's user, with no `sudo`: `gui/<uid>/<name>` for a user's job, and `system/<name>` for the machine's. A job that is not loaded is an answer. Where that print fails for a user's job, a second one asks for the domain `gui/<uid>` itself. A domain that is not there is an answer for a job wanted not loaded, and fails the probe by name for a job wanted loaded. Any other failure of `launchctl` fails the probe. | `launchctl` is not on the machine. |
| `podman` | Runs `podman container exists`, and inspects what is there. An exit of 1 is an answer: absent. Any other failure of `podman` fails the probe. Under `sudo: true` it runs under `sudo`, and a `sudo` that ran nothing fails the probe. | `podman` is not on the machine, or `sudo` under `sudo: true`. |
| `registry` | Asks Windows for the value, by the registry's own calls, and starts no program: the key is opened, never made, and the value's type, size and bytes are read. A key that is not there is an answer, and so is a value that is not set. Any other refusal of either call fails the probe, as a key the run may not read. | Never. |
| `scheduled-task` | Asks the Task Scheduler for the task, by its own interface, and starts no program: the task is opened, never registered, and its definition is read. A name no task has is an answer. Any other refusal fails the probe, as a task the run may not read. | Never. |
| `systemd` | Runs `systemctl`. A unit that is not there is an answer: disabled and inactive. | `systemctl` is not on the machine. |
| `user` | Asks the C library for the account and its primary group, and runs `id` for an account that is there, on Linux and on macOS alike. For an account an item wants gone it reads the machine's processes too, for whether the account runs one: `/proc` on Linux, and `ps` on macOS. An account that is not there is an answer. A lookup that failed is not, as for `group`. On Windows it asks the system for the account and for its local groups, starts no program and reads no process: an account that is not there is an answer, and a read that failed is not. | `id` is not on the machine, on Linux and on macOS. |
| `windows-service` | Asks the service manager for the service, by its own calls, and starts no program: the service is opened, never made, and its configuration and its status are read. A name no service has is an answer for an item that makes the service from a `program`, and for one that wants it gone. Any other refusal fails the probe, as a service the run may not read, and so does a driver, and a service that is there from another program or as another account than the item's. | The item names no `program`, and no service of the name is there: something the item requires may install it. |
| `winget` | Runs `winget list` for the package's id, exactly, in winget's own source and in the package's scope, and reads how it exits and nothing it prints: 0 is a package installed there, and winget's code for no package found, 0x8A150014, is one not installed. Any other exit of a listing that ran fails the probe, by its code. One that started in the same millisecond as another `winget`, or that exited with 0x80071130 as one may that reads while winget's source is brought up to date, is started again. An installed package winget cannot match to its id reads as not installed: see [`@resource/winget`](#resourcewinget). | `winget` is not on the machine. |
| `winget-upgrade` | Runs `winget dscv3 package --export`, for the version each package is installed at. Then it reads winget's own copy of its source's index, a file, for the newest version of each: it asks Windows PowerShell where that file lies, and starts no `winget` for it. For each package whose two versions differ it runs `winget dscv3 package --get`, winget's own answer on whether an upgrade waits, and for each that waits a `winget list` in the item's scope, read by how it exits. It runs no `winget upgrade` and reads no printed table. Nothing waiting is an answer. An index of a layout lusid does not read fails the probe, and so does an answer of winget's that is not that JSON. | `winget` is not on the machine. |

---

## Offline

A machine is **offline** where it is not booted: a root, a directory that holds a root file system. The worker is told so, by `lusid-apply --offline`, and detects nothing. `lusid preview` and `lusid apply` pass the flag where they run inside a root, under [`--root`](./cli.md#--root-dir), and nowhere else.

Each resource type says what an atom of it does offline, from the atom alone:

| Resource | Offline |
| --- | --- |
| `apt`, `apt-refresh`, `apt-repo`, `apt-upgrade`, `command`, `directory`, `file`, `git`, `group`, `user` | Applies as on a live machine. |
| `systemd` | Applies in part: `enabled` is read from the unit files and set on them, and `active` is neither read nor changed, since nothing can start. A unit wanted `active` is shown as left not started. A unit with `user: true` is a plan error. See [A unit offline](#a-unit-offline). |
| `aur`, `brew`, `brew-refresh`, `brew-upgrade`, `defaults`, `flatpak`, `flatpak-remote`, `launchd`, `pacman`, `pacman-upgrade`, `podman`, `registry`, `scheduled-task`, `windows-service`, `winget`, `winget-upgrade` | A plan error. |
| `secret` | A plan error, for the file that holds the secret. A secret is decrypted with the machine's own key, which a root has none of, and its plaintext would be in every machine made from the root. The file's mode and owners answer as a `file`'s do. |

- The plan error ends the run before any probe, an apply and a preview alike. Its message names each such item by its path and its plan file, with the key of the atom.
- Only an atom the run covers is asked. An item that a [selection](./cli.md#selecting-a-part-of-a-plan) leaves out raises nothing, so a plan that holds such an item is applied offline as the part that names the rest.
- An `on_change` operation answers too: see the [operations reference](./operations.md#offline).
- Offline, every command the worker starts has `SYSTEMD_OFFLINE=1` and `SYSTEMD_IN_CHROOT=1` in its environment, and none runs under `sudo`: an item's `sudo: true` changes nothing there, since the worker is root in the root.
- A plan is not told whether its machine is booted: `system` holds no such fact, and one plan reads to one tree either way.
- An apply that changes a package of apt's offline takes its two [version lists](./cli.md#the-versions-before-and-after) as on a live machine: `dpkg-query` reads the root's own database, and needs nothing that runs.

---

## What an atom fetches

A machine whose entry names a [lock](./lock.md) refuses a fetch that is not pinned. A fetch is pinned where it brings the same thing whenever it runs. Each resource type says what an atom of it fetches, from the atom alone:

| Resource | What it fetches |
| --- | --- |
| `command`, `defaults`, `directory`, `file`, `group`, `launchd`, `registry`, `scheduled-task`, `secret`, `systemd`, `user`, `windows-service` | Nothing. What a `command` runs is the plan's own words, and lusid does not read them for a fetch. |
| `apt` | Pinned: a locked machine installs a package at the lock's version, from a file held to the lock's SHA-256. See [On a locked machine](#on-a-locked-machine). |
| `apt-repo` | Its key. Pinned where the item names [`key_fingerprints`](#holding-the-key-to-its-fingerprints), and not pinned where it names none. |
| `git` | Its repository. Pinned where `version` is a commit's full id: 40 hex digits, or 64 in a SHA-256 repository. Not pinned for any other `version`, and for none. |
| `apt-upgrade` | Not pinned: an upgrade takes each package to the newest version apt's lists hold, and a locked machine holds each to its lock's. An update of a locked machine is [a new lock](./lock.md#updating-a-locked-machine). |
| `apt-refresh` | Not pinned: a refresh brings apt's lists to what its sources hold now, which no lock holds. A locked machine's install [reads apt's lists again itself](#on-a-locked-machine), in its download. |
| `aur`, `brew`, `brew-refresh`, `brew-upgrade`, `pacman`, `pacman-upgrade`, `winget`, `winget-upgrade` | Not pinned: a lock holds no package of any of them yet. For `brew-upgrade`, `pacman-upgrade` and `winget-upgrade` that is each package the upgrade would move, and for `brew-refresh` Homebrew and the package data that upgrade reads. A Windows entry names no [lock](./lusid-toml.md#lock), so no run meets the refusal of a `winget` or a `winget-upgrade` item. |
| `flatpak`, `flatpak-remote`, `podman` | Not pinned, and not refused: no lock holds an app, a remote or an image yet, and a locked machine takes each as it comes. |

- **An atom that wants its thing gone fetches nothing**, whatever its type. So an item with `state: "absent"` is never refused.
- **A fetch that is not pinned refuses the run on a locked machine**, an apply and a preview alike, before anything is probed. The message names each such item by its path and its plan file, with the key of the atom, and says what would pin it. It is a plan error.
- **Only an atom the run covers is asked.** An item that a [selection](./cli.md#selecting-a-part-of-a-plan) leaves out raises nothing.
- **A branch, a tag and a shortened commit id are each not pinned.** Each can come to name another commit: a branch moves, a tag can be written again, and a shortened id names a commit only until another shares its digits. A full id names one commit for good.
- **A machine with no lock is refused nothing.**

---

## What lusid did first

Each resource type says what lusid did first to the thing an atom manages, from the atom and its first probe:

- **Made**: nothing was there, and lusid made it.
- **Changed**: something other than the atom wants was there, and lusid changed it.
- **Found**: it was already as the atom wants, and lusid did nothing. This is where the atom has no change.

The table has, for each type, the probed state that counts as nothing there. An atom that would change any other state reads as changed.

| Resource | Nothing there | Reads as changed where |
| --- | --- | --- |
| `apt`, `aur`, `brew`, `pacman`, `winget` | The package is not installed, for a `winget` package in its scope. | The package is installed, and the item has `state: "absent"`. |
| `apt-upgrade`, `brew-upgrade`, `pacman-upgrade`, `winget-upgrade` | Never: the packages were there before lusid. | A package waits for an upgrade. |
| `apt-refresh` | Never: the lists are apt's own. | Always: the item is a change on every run, so it never reads as found. |
| `brew-refresh` | Never: Homebrew was there before lusid. | Always: the item is a change on every run, so it never reads as found. |
| `apt-repo` | Nothing is at either path, the sources file's or the key file's, each read itself: a link there is something there, wherever it leads. So made says that lusid made both files. A set an earlier lusid wrote, before version 6, read it on the sources file alone, so such an entry reads as changed. | Something is at one path or both, and the sources file differs or is missing, or the key file does. The item has `state: "absent"`, and something is at either path. |
| `command` | `is_installed` says no. | The item has `status: "uninstall"`, and `is_installed` says yes. |
| `defaults` | The key is not set, in a domain that is there or in one that is not. | The key holds another value, or a value of another type. The item has `state: "absent"`, and the key is set. |
| `directory` | Nothing is at the path, for `state: "present"`, `state: "sourced"` and `state: "linked"`. | The directory is `state: "linked"` and the path holds something that is not the wanted link: see below. Its `keep_only`, `mode`, `user` and `group`, each an atom of its own, differ. |
| `file`, `secret` | Nothing is at the path, for a file with a `source`, a secret, `state: "present"` and `state: "linked"`. | The file differs from its source or its secret. The file is `state: "linked"` and the path holds something that is not the wanted link: see below. Its `mode`, `user` and `group`, each an atom of its own, differ. |
| `flatpak` | The application is not installed. | The item has `state: "absent"`, and the application is installed. |
| `flatpak-remote` | No remote has the name, and none is a system remote a package ships. | The remote has another URL. It is a system remote a package ships, which flatpak adds as it opens the installation: see `@resource/flatpak-remote`. |
| `git` | Nothing is at the path. | The checkout is at another version: not on the branch `version` names, and `HEAD` not the commit a tag or a commit, short or full, names. Or it is on a branch and the item has `update: true`, the default: the probe does not ask whether a pull would bring anything, so such a checkout always has a pull to make, and never reads as found. |
| `group` | No group has the name. | The group has another gid, or lacks a member. |
| `launchd` | The job is not loaded, or the user's login domain is not there. | The item has `loaded: false`, and the job is loaded. |
| `podman` | No container has the name. | The container has another configuration, or is not running as wanted. |
| `registry` | The value is not set, in a key that is there or in one that is not. | The value holds other data, another type, or what lusid does not read as data. The item has `state: "absent"`, and the value is set. |
| `scheduled-task` | No task has the name. | A task of the name is registered as anything but what the item says: with another program or other arguments, for the other side, as another account, or as a task that is none lusid registers. The item has `state: "absent"`, and a task has the name. |
| `systemd` | For its enabling, the unit is disabled. For its starting, the unit is stopped. | The unit is wanted disabled and was enabled, or wanted stopped and ran. |
| `user` | No user has the name. | The user differs in a field the item names. |
| `windows-service` | No service has the name, for an item that makes one from a `program`. For a service that is there, as for a unit: for its enabling, the service is disabled, and for its starting, it is stopped. | The service starts another way than wanted and was not disabled, as one set from `demand` to `auto`. It ran, or was starting, stopping or paused, and is wanted otherwise. The item has `state: "absent"`, and the service is there. |

- **A unit has two readings**, one for its enabling and one for its starting, since one atom holds both, under one [key](#keys). A unit that was disabled and stopped reads as made twice. Where the probe did not read whether the unit runs, as on a machine that is [offline](#a-unit-offline), there is no reading of its starting.
- **An atom that wants a thing gone never reads as made.** With `state: "absent"`, with a `command`'s `status: "uninstall"`, and for a unit with `enabled: false` or `active: false`, it reads as found where the thing was already gone and as changed where lusid took it out.
- **A link reads as made where the path held nothing.** With `state: "linked"`, a file or a directory reads as made where nothing was at the path, as changed where a file, a directory or a link to somewhere else was there, and as found where the path was the wanted link. The probe reads the link itself and follows none, so a link whose target is missing is something there.
- **Under a state that wants the thing there, a link that leads nowhere reads as nothing there.** The probes of a `file` and a `directory` with `state: "present"` or a source, and that of a `git` checkout, follow a link at the path, so a link whose target is missing is read as a path with nothing at it: an atom that wants the thing there reads as made. A file's `state: "absent"` reads the path itself, as `state: "linked"` does: a link there is something there.
- **A mode, an owner and a `keep_only` are never made.** Each is an aspect of a file or a directory that is there.
- The reading is a pure function, `ResourceType::first`. An apply keeps it in the machine's [managed set](./lusid-toml.md#set), in the entry of the atom's key, and the reading of the first apply that applied the atom stays: no later run writes over it.

## A type's undo

A description that stops naming a thing lusid [made](#what-lusid-did-first) has the thing removed, where its type's undo removes it. An apply makes each removal before anything else it does, behind an ask that shows it or as the change set of a preview holds it: see [What the description stopped naming](./cli.md#what-the-description-stopped-naming).

A type's undo is one of three answers, read from the machine's [managed set](./lusid-toml.md#set) alone: the thing's key, whether its item reached it under `sudo`, what lusid did first, what lusid last wrote, and for a package the packages its install added.

- **The thing is removed.** The answer is the atom that wants the thing gone, so a removal is an atom's probe and its change, as an item's is. A file's undo wants less than `state: "absent"` does: it deletes only what lusid wrote. So does a directory's: it removes only a directory that is empty. Those two removals change nothing but their own path. Every other type's can write or delete other files, as a package's deletes each file it shipped, and an apply held to a change set [reads the difference](./cli.md#--change-set-file).
- **The thing is left.** lusid never takes a thing of the type back, since it may hold what lusid did not write. The thing stays on the machine as it is, with no probe and no operation. The run says so, and an apply drops the thing from the set, so lusid tracks it no longer.
- **The thing waits.** The type's undo is not built yet, or the machine is [offline](#offline) and the undo cannot be made there. The thing stays on the machine and in the set, and each run says that it waits.

| Resource | Undo of a thing lusid made |
| --- | --- |
| `file` | The file is deleted where it is still what lusid last wrote, under `sudo` where the item had `sudo: true`. Any other file there is left. |
| `secret` | As a `file`: the file is deleted where it is still the secret lusid last wrote. Any other file there is left. |
| `directory` | The directory is removed where it is empty, or holds nothing but what the same apply removes, under `sudo` where the item had `sudo: true`. One that holds anything else is left with all it holds, and so is anything at the path that is no directory. |
| `apt` | The package is removed, with the packages its install added that nothing left needs. Their configuration files stay: it is a remove and no purge. The run is refused where the removal would take a package the description still wants installed, or one another set of the machine holds. |
| `pacman` | The package is removed, with the packages its install added that nothing left needs. A configuration file that was changed is kept beside its place, as `<file>.pacsave`: the removal never runs with `--nosave`. The run is refused where the removal would take a package the description still wants installed, or one another set of the machine holds. |
| `aur` | As a `pacman` package, by pacman's own remove. The set holds the package alone, so what its helper installed with it stays. |
| `brew` | The formula or the cask is uninstalled, and nothing with it. The formulae its install pulled in stay, since the set does not hold them: `brew autoremove` takes those nothing needs. What a cask's application wrote for the user stays: the uninstall is never a `--zap`. Where an installed formula or cask depends on the package, `brew` refuses and the removal fails. A cask whose uninstall needs root fails where `sudo` asks, as its install does. A package pinned with `brew pin` stays, and its entry is dropped all the same: see [`@resource/brew`](#resourcebrew). |
| `defaults` | The key is deleted with `defaults delete`, under `sudo` where the item had `sudo: true`, whatever value it holds by then. A key that held a value before lusid wrote it reads as changed, so it is left as it is and forgotten: lusid does not keep the value of before. |
| `apt-repo` | The sources file and the key file are deleted, where each that is there is still what lusid last wrote. Where either is not, both files are left. |
| `apt-upgrade`, `brew-upgrade`, `pacman-upgrade`, `winget-upgrade` | Never asked for: the atom never reads as made, so its entry is forgotten once the description stops naming the item. Nothing undoes an upgrade: lusid never takes a package back to an earlier version. |
| `apt-refresh`, `brew-refresh` | Never asked for: the atom never reads as made, so its entry is forgotten once the description stops naming the item. Nothing undoes a refresh. |
| `systemd` | The unit is disabled where lusid enabled it, and stopped where lusid started it. An aspect lusid found is left as it is. |
| `launchd` | The job is taken out of its domain with `launchctl bootout`, under `sudo` for the machine's job. A job lusid found loaded is left loaded and forgotten. Its property list is a `file` item's, with that item's own undo. |
| `flatpak` | The application is uninstalled from its installation. Its data stays. |
| `flatpak-remote` | The remote is deleted from its installation, once nothing installed comes from it. One that an application or a runtime still comes from stays, on the machine and in the set, until an apply finds nothing does. A system remote a package ships is left. |
| `podman` | The container is removed, among root's containers or the user's as its item had them. Its volumes stay. |
| `registry` | The value is deleted, whatever it holds by then. Its key stays, and so does each key lusid made above it: lusid removes no key. A value that held data before lusid wrote it reads as changed, so it is left as it is and forgotten: lusid does not keep the data of before. |
| `scheduled-task` | The task is removed from the Task Scheduler, on the side its item was. lusid stops nothing it started. A task lusid found registered, or registered over another, is left as it is and forgotten: what it was is not kept. |
| `windows-service` | A service lusid made is stopped and removed. One lusid found is never removed: it is disabled again where lusid found it disabled, and stopped again where lusid found it stopped and started it. An aspect lusid found or changed is left as it is. |
| `winget` | The package is uninstalled with `winget uninstall`, in the scope its item had, and nothing with it: what its install brought stays, since winget names a package's dependencies in text alone and the set does not hold them. A package lusid found installed is left and forgotten. |
| `user`, `group` | Left. The user or the group stays as it is, and its entry is dropped. An item with `state: "absent"` is what removes one. |
| `git` | Left. The checkout stays as it is, and its entry is dropped. |
| `command` | Left. What its `install` did stays, and its entry is dropped. |

- **On Windows no removal starts `sudo`.** What an item with `sudo: true` made is removed by a run started as an administrator, as itself.
- **Only a thing lusid made has an undo.** A thing lusid found or changed is left as lusid last left it and forgotten. A file's `mode`, `user` and `group` are never made, so they have none, and neither have a directory's, nor its `keep_only`.
- **A thing that is left is still counted** by the refusal of a run that would remove [every thing lusid made](./cli.md#what-the-description-stopped-naming): a description that drops its last made thing is refused, whatever the thing's type, unless it names the thing's key in a [`forget`](./plan-syntax.md#keys-to-forget).
- **A removal of a file or a directory never deletes data lusid did not write.** A package's removal is held another way, below: every package that needs it goes too, and the ask shows each. The set holds what lusid last wrote of each file, and a removal deletes only a file that is still that. Any other is left as it is, with no ask and no operation: the run says so by its key and drops it from the set, so lusid tracks it no longer.
  - **A `sourced` file** is what lusid wrote where it is a regular file of the bytes lusid last wrote, which the set holds as their SHA-256 and their count. A file a person edited since is left, and so is one a person put by hand at a path the set names as made, where a run stopped before it wrote the file. The removal reads a file no further than one byte past what lusid wrote of it, so one that has grown since costs no more to check.
  - **A `linked` file** is what lusid wrote where a link is at the path, wherever it leads now. The link is removed, and never what it leads to: the removal reads the path itself and follows no link, so a link whose target is missing is removed too. A file put in the link's place is left.
  - **A `present` file** lusid made is empty, so it is deleted only while it is empty still.
  - **A file with a secret's content is held to the same rule**: one a `secret` wrote, and one sourced from the secrets directory. It is deleted where its bytes are still the secret lusid last wrote, and left where they are not. Every user of the machine can read the set, and could check a guess at a secret against a digest, so the set says of such a file only that it is a secret's. The SHA-256 and the count of its bytes are in a file beside the set, `/var/lib/lusid/sets/<name>.secrets`, which is root's and which no other user reads.
    - A worker that is not root reads that file under `sudo`, a preview too. So a preview of a plan that dropped a secret asks for a password where `sudo` wants one, even where the secret's item had no `sudo: true`, until an apply has dropped the file from the set. Where `sudo` grants nothing the run is refused before any probe. A preview whose one need of root is this read says so by a message that names that file and each secret's file, and any other run by the message of the step it names first ([A step that needs root](./cli.md#a-step-that-needs-root)). Where `sudo` asks and nobody is there to answer, the run ends at the password's ask, as any run does.
    - Where the set says a secret and that file holds nothing of it, as after a person removed it, the secret's file is left, and the run says that nothing is recorded of it.
  - **The set holds the SHA-256 of every other file lusid wrote**, whatever the file's `mode`. So keep bytes that other users of the machine must not be able to check a guess against under the secrets directory, and not only behind a mode. A Windows entry's plan has [neither](#on-windows): keep such bytes out of it.
  - **A file lusid made before it kept what it wrote** is left, until an apply that still names it has recorded it again: any file an earlier lusid recorded with nothing of what it wrote, and a secret's file recorded before lusid kept a secret's digest. The run's line says that nothing is recorded of it, as it says of a secret's file whose digest is beside the set no longer, and says the two ways to take the file off the machine: delete it yourself, or give the description a `@resource/file` item with `state: "absent"` at its path for one run.
  - The file's `mode`, `user` and `group` do not count: a file whose bytes are as lusid wrote them is deleted whoever owns it now.
- **A directory lusid made is removed only when empty.** What a directory holds may be what lusid did not write, so a removal takes the directory itself and nothing under it.
  - **One that holds anything is left**, with all it holds, with no ask and no operation: the run says so by its key and drops it from the set, so lusid tracks it no longer. Its line says the two ways to take it off the machine: remove it yourself, or give the description a `@resource/directory` item with `state: "absent"` at its path for one run.
  - **One dropped together with what lusid made in it is removed with those things.** Where the same apply removes a file or a directory that is an entry of it, that entry does not count: the apply removes what is under a directory before the directory, whatever order the plan gave, and the directory is empty by then. An entry the apply does not remove keeps the directory, and each directory above it: a file a person put there, and a file that is left since it is not what lusid wrote.
  - **The files of a `sourced` directory are not removed.** lusid copied them and keeps nothing of them in the set, so a `sourced` directory that still holds its copy is not empty, and is left with it.
  - **The path itself is read, and no link is followed.** A link at the path is no directory, wherever it leads: it is left, and what it leads to is never removed. So is a file at the path. The set does not say whether a directory's item was `linked`, so the link of a `linked` directory is left too, and the run says that what is at the path is no directory.
  - **The removal never deletes what a directory holds.** It is an `rmdir`: a directory that gained an entry after the removal read it fails the removal and stays, and the apply ends as failed.
  - The removal keeps no more of a directory's listing than one entry past those the apply takes from it, so a directory that holds a great many puts no more on the run's stream or in its memory.
  - The directory's `mode`, `user` and `group` do not count.
- **An apt package lusid installed is removed by name, and never purged.**
  - **The set holds every package the install added**: the package, and those apt pulled in with it. lusid reads them before the install, from a simulation of it (`apt-get -s install`), and an entry keeps each that any apply recorded.
  - **A removal takes, of those, the ones nothing left needs.** lusid reads which from apt, by a simulation, and then names each in the command: `apt-get remove -y --no-auto-remove --no-purge <packages>`. It never asks apt to autoremove, which would take unused packages lusid did not add. A package the install added that something else still needs stays, and so does one the description has come to name or another set of the machine holds. Two packages dropped in one apply that share such a package leave it: each is read with the other still installed.
  - **The removal is simulated first**, and the change holds every package apt would remove: the ones it names, and each package that needs one of them, which apt removes too. The ask and a preview's change set show them all.
  - **A run is refused where one of them is kept**: a package an item of the description still wants installed, in any part of the plan, or one another set of the machine holds. A package another item wants gone too is not kept, unless another set holds it. The message names the package, the removal that would take it and what keeps it. Nothing is removed. The roads out: name the dropped package again, name its key in a [`forget`](./plan-syntax.md#keys-to-forget), or stop naming what needs it too.
  - **The removal is read once more just before it runs**, and fails with nothing removed where apt would by then remove a package the ask did not show, or add one.
  - **Configuration files stay.** dpkg then holds the package as removed with its configuration left (`config-files`). To take those off the machine too, purge the package yourself.
  - **A package apt did not know as lusid probed it has an entry that holds no package beside it.** That is so where `apt-get update` had not yet run for the package's source, as on a fresh machine, or for a package from an `apt-repo` the same apply added. Its removal takes the package alone, and what came with it stays: `apt autoremove` is then yours to run. The same holds for a package an earlier lusid installed, before the set held what an install added.
  - **A package a person installed by hand since stays** where apt holds it as manually installed: apt never counts such a package as one nothing needs.
  - **A package lusid found is only forgotten.** To have it removed, keep its item with `state: "absent"`. That item removes the package it names and what needs it, and none of the packages that came with it: a plan reads no set.
- **A pacman or an aur package lusid installed is removed by name, and never with `--nosave`.** The rules are an apt package's, in pacman's own way.
  - **pacman keeps a changed configuration file under another name.** A file a package lists as a `backup` file is renamed to `<file>.pacsave` where it was changed since its install, and deleted where it was not. No flag of pacman's leaves such a file in its place, so this is the nearest pacman has to a remove that is no purge. lusid never gives `--nosave`, which would delete the changed file too.
  - **The set holds every package a `pacman` item's install added**: the package, and those pacman pulled in with it. lusid reads them before the install, from a pacman that only prints (`pacman -S --print`), and an entry keeps each that any apply recorded. A package pacman's databases did not hold as lusid probed it, as on a machine where they were never fetched, has an entry of the package alone.
  - **The set holds an `aur` package alone.** pacman's databases hold no AUR package, so pacman cannot say what an install adds, and the helper is not asked. Its removal takes the package and leaves what the helper installed to build and to run it: `pacman -Qdt` lists what nothing needs.
  - **A removal takes, of the packages the entry holds, the ones nothing left needs.** lusid reads which from pacman, by a print of a remove with `--cascade --recursive`, and names only those of them the entry holds. pacman counts a package as needed by nothing only where it holds it as installed as a dependency, so one it holds as installed explicitly stays.
  - **The removal is printed first**, and the change holds every package it takes: the ones it names, and each package that requires one of them, read from a print of a remove with `--cascade`. The ask and a preview's change set show them all.
  - **The command names every package it takes**: `pacman -R --noconfirm --color=never -- <packages>`, with no `--cascade` and no `--recursive`. pacman then removes those and no other. Where a package has come to require one of them since the probe, pacman refuses, the operation fails and nothing is removed.
  - **A run is refused where a package the removal takes is kept**, as for apt. pacman holds one package whichever of `pacman` and `aur` an item names it by, so a package is kept by a key of either type: a `pacman` package dropped and named again as an `aur` item is not removed, and the run is refused by the `aur` key.
  - **A package pacman.conf lists as `HoldPkg` is not removed**: pacman asks before it removes one, and lusid answers nothing, so the removal's probe fails and the run ends there.
  - **A package lusid found is only forgotten.** To have it removed, keep its item with `state: "absent"`.
- **An apt repository lusid made is deleted whole, or left whole.** Its two files are `/etc/apt/sources.list.d/<name>.sources` and `/etc/apt/keyrings/<name>.asc`, and lusid made both where nothing was at either path, each read itself.
  - **The sources file is held to what lusid last wrote**, as a `file`'s is: the set holds its SHA-256 and its count, and the removal reads it no further than one byte past that. A sources file a person edited since, and a link at its path, leave both files as they are, and the run says why and drops the repository from the set.
  - **The key file is held to what lusid last wrote too.** The set holds the SHA-256 and the count of the key lusid downloaded, read from the key file as the download ended. A key file a person replaced since, and a link at its path, leave both files as they are, and the run names the key file and drops the repository from the set. To take them off then, delete them by hand, or keep the item with `state: "absent"` for one run.
  - **A file that is gone already is no difference.** Where one of the two is gone since and the other is as lusid wrote it, that one alone is deleted.
  - **A key file the set holds nothing of is never deleted.** That is a repository recorded in a set before version 7 whose key lusid has not downloaded since, or one whose key file lusid could not read as its first download ended: both files are left, and the run says that nothing is recorded.
  - Each file is deleted by `sudo rm -f --`: a link at the path is deleted, and never what it leads to.
- **A unit lusid made is taken back aspect by aspect.** A unit lusid enabled is disabled, and one lusid started is stopped: the reading of each aspect says which lusid made. An aspect lusid found stays as it is, so a unit lusid enabled and found running is disabled and keeps running.
  - **Offline, a unit is disabled and never stopped**, as an item starts and stops nothing there: whether a unit runs is not read on a machine that is not booted. A unit lusid only started finds nothing to undo there, and is dropped from the set: nothing runs in a root.
  - **A unit a build enabled reads as found started** on the machine's first live apply, since the boot started it. So its removal disables it and does not stop it: it stops at the next boot.
  - **A unit of a user's own instance** is undone in the instance of the user the run is as, since its entry names no user.
- **A flatpak and a container go by the remove of their own item's `state: "absent"`.**
  - **An application's data stays**: its uninstall has no `--delete-data`.
  - **A container's volumes stay**: its remove is `podman rm --force`, with no `--volumes`. Named volumes, and the host paths it mounted, are never taken.
- **A flatpak remote lusid added is deleted once nothing comes from it.** The delete is `flatpak remote-delete` with no `--force`, which flatpak refuses while an application or a runtime installed from the remote is there. So the removal first reads what flatpak lists as installed from the remote (`flatpak list --all --columns=ref,origin`). Where anything is, the remote stays as it is, with no ask and no operation, and stays in the set: the run says `[removal] kept ...`, and each apply after reads it again.
  - **An application's uninstall mostly leaves its runtime**, so a remote dropped with the applications installed from it is kept while their runtimes are there. `flatpak uninstall --unused` takes a runtime that no application needs, and the next apply then deletes the remote.
  - **A system remote a package ships is left**, and dropped from the set: a file of a `remotes.d` that names it says it may be the package's, as [below](#resourceflatpak-remote-experimental). An earlier lusid read such a remote as made where its first probe came before the installation was set up, so the removal reads those files again as it removes the remote.
- **Offline, a thing whose undo cannot be made there waits**, with its entry, for a run on a live machine: a pacman and an aur package, a Homebrew package, a setting of macOS, a launchd job, a value of the Windows registry, a scheduled task, a Windows service, a winget package, a flatpak, a flatpak remote, a container and a unit of a user's own instance, each of which is a plan error offline. A run on the booted machine removes it.
- **Nothing at the path is nothing to do.** The run says so and drops the thing from the set, with nothing asked.
- The undo is a pure function, `ResourceType::undo`.

---

## `@resource/apt`

Install Debian/Ubuntu packages, or remove them.

```yaml
- module: "@resource/apt"
  id: "nginx"
  params:
    package: "nginx"
# or
- module: "@resource/apt"
  id: "packages"
  params:
    packages: ["nginx", "curl", "git"]
# or, to have a package gone
- module: "@resource/apt"
  id: "no-telnet"
  params:
    package: "telnet"
    state: "absent"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `package` | string | one-of | A single package name. |
| `packages` | list of string | one-of | Multiple packages - expands to one atom per package. |
| `state` | string | no | `"present"`, which it is where the field is left out, installs each package. `"absent"` removes each. |

Same-epoch atoms merge into a single `apt-get install ...` invocation, and those that remove into a single `apt-get remove ...`, which runs first.

An install reads apt's lists again first: the change that installs a package runs `apt-get update` ahead of its `apt-get install`, and a yes to the install covers both. A preview runs neither. An item whose package is installed changes nothing, so it runs no update. Where a source cannot be reached, that update warns and keeps the lists apt has, as apt does, and the install goes on from those. To refresh apt's lists as a change of its own, there is the [`apt-refresh`](#resourceapt-refresh) item, beside which an install's update is the refresh's, and fails there.

The probe of a package that is not installed simulates its install (`apt-get -s install <package>`), for the packages the install would add, which the [managed set](./lusid-toml.md#set) keeps for [its undo](#a-types-undo):

- **One `apt` atom is probed at a time**, its `dpkg-query`, then its simulation, then the build of apt's cache where apt refused that, however many packages the plan names and the machine lacks. A simulation holds apt's whole package index in its own memory, 92 MB on a Debian 13, so the `apt` items' probes take the memory of one `apt-get`. Each took about a second there, so a machine that lacks many packages is probed for about that long for each. A cancel, and an apply one of whose probes failed, wait for each probe still in line: a run waits for every probe it has out. The probe of an [`apt-upgrade`](#resourceapt-upgrade) item, of which a run has one, starts its own simulation beside them.
- **A simulation apt refuses for its package is an answer.** apt knows no package its lists do not hold yet, and exits with 100. The package is installed all the same, after the install's own update, and its entry in the set holds no package beside it. An `apt-get` that is not on the machine is read so too, and the install fails on it by name.
- **A machine whose apt cannot build its package cache fails the probe.** apt exits with 100 for every error it reports itself, and lusid reads no message. So where apt refuses an install's simulation, lusid has apt build its package cache and nothing more (`apt-cache gencaches`, told to take no lock and to keep no cache), which took 0.4 seconds and 61 MB on a Debian 13:
  - apt builds it: the refusal is read as one about this install, as above. That holds on a machine with a package on hold, or with one whose dependency is not met.
  - apt refuses that too: it cannot read its sources, its lists or dpkg's status, or was refused the memory to hold them. That is a sources file, an `apt.conf.d` file, a list or a dpkg status file that does not parse, and a list file the worker's user may not read. The probe fails, and the message holds apt's words.
  - An item of the plan may mend such a machine, as one that writes the sources file. Give the package's item its order: where it `requires` that item, a preview answers that the package is [unknown](#probes-a-preview-cannot-make-yet), and an apply probes it once the item is applied. With no such item ahead of it the probe has failed, in a preview and in an apply: the install's own update comes after the probe, and is not reached.
  - Memory apt was refused is read the same, since apt's code is the same. So behind an item that is still to be applied, a preview answers unknown for it too. An apply then applies that item, and fails at the package's probe by apt's words.
  - A list apt cannot read is mended by hand, since the probe fails ahead of the install that might have gone through:
    - One that does not parse: delete it, then update. An update alone keeps such a package list, and fails, where the archive's `Release` file has not changed (apt 3.0.4). Where it has changed, the install's own update would replace the list.
    - One the worker's user may not read: give it back its mode, which an update keeps. The install reads it, being root's. apt writes its lists for every user to read, so such a file was closed by hand.
  - The build does not tell every refusal that is not about the package. Each of these stops the simulation and not the build, so it is still read as an install that adds nothing:
    - A preferences file, or apt's `extended_states`, that does not parse. The install then fails by apt's words.
    - A sources file or a lists directory the worker's user may not read. The install goes through under `sudo`, and the entry holds no package beside it.
    - Memory apt was refused for the simulation alone. apt 2.8.4 built its cache at limits from 84.2 to 84.7 MB that refused the simulation.
- **A simulation that gave no answer fails the probe.** That is one a signal ended, as the kernel ends a process where the machine runs out of memory, and one that exited with any code but `apt-get`'s 0 and 100. It is never read as an install that adds nothing. The message names the command and how it ended. An apply ends there as failed, and a preview marks the atom as failed and goes on: see [A probe that fails](./cli.md#a-probe-that-fails).

The probe of a removal waits its turn among these. A removal's simulation that apt refuses fails its probe: a removal has no answer without one.

With `state: "absent"` each package is removed where it is installed, and nothing is done where it is not:

- **It is a remove and no purge**: the package's configuration files stay. The command is `apt-get remove -y --no-auto-remove --no-purge <package>`, so the machine's own apt configuration cannot make it take more.
- **apt removes every package that needs it too.** lusid reads which from a simulation as it probes, so a preview and the ask show each. Where one of them is a package the description still wants installed, or one another [managed set](./lusid-toml.md#set) of the machine holds, the run is refused by a message that names it.
- **The packages that came with it stay**, as apt holds them: `apt autoremove` is yours to run. Dropping the item of a package lusid installed, while the package is installed, is what takes those too: see [A type's undo](#a-types-undo). An item first given the word and dropped later finds the package gone, and takes nothing more.
- **The item removes its own package whichever set of the machine holds it**, as every `state: "absent"` does. Only what apt takes with it is held against the other sets.
- **The removal is read once more just before it runs.** Where apt would by then remove a package the ask did not show, or add one, the operation fails and nothing is removed: the machine changed since the probe, or packages that go in one command do more together than each alone. Preview again.
- **Two items of one package that differ in `state` are a key conflict.**

### On a locked machine

A machine whose entry names a [lock](./lock.md) holds its packages to the lock's versions. The probe reads what dpkg holds as installed and compares it with the lock. The comparison reads none of apt's lists, and the probe fetches nothing. For a package that is not installed, the probe also simulates the install, which reads the lists apt already has, one probe at a time as on any machine.

- **An item's package is installed at the lock's version**, shown as `Apt::Install(curl:amd64=8.14.1-2)`, and with no `:<arch>` for a package whose architecture is `all`. Its [managed set](./lusid-toml.md#set) entry records what the install added, as any install's does.
- **Installed behind the lock, it is a change** to the lock's version, shown as `Apt::Upgrade(curl:amd64=8.14.1-2)`.
- **Either change downloads first, compares, and then installs.** It runs as three operations: `Apt::Download`, which runs `apt-get update` and then `apt-get download` for each file; `Apt::Compare`, which holds each file's SHA-256 to the lock; and `Apt::InstallCompared`, which installs those files by their paths. A file that differs fails the comparison by the package's name, and the install never starts. See [What a locked install is held to](./lock.md#what-a-locked-install-is-held-to).
- **Installed ahead of the lock, it refuses the run**, before anything is probed: see [What a lock holds a machine to](./lock.md#what-a-lock-holds-a-machine-to).
- **A package the item wants that the lock does not hold refuses the run** too, by the package's name.
- **`state: "absent"` is held to no version.** The package is removed as on any machine.

The packages of the lock that no item names are held by one atom of the lock's own:

- **Its key is `apt.lock:packages`.** No item declares it, so it has no path. The worker makes it from the lock.
- **It changes each such package that is installed behind the lock**, all in one change, and installs none that the machine lacks.
- **It is in the first epoch, and requires nothing.** A run of a part of the plan covers it only where the selection names its key.
- **Its entry in the managed set** has the key, no path, and `found` or `changed` as what lusid did first. It never reads as made, so nothing is removed when the machine stops being locked: the entry is forgotten.

Another program may hold apt's locks as the item applies, as PackageKit does on a desktop a few minutes old. Before each command it runs, the item waits for the locks that command takes to be let go: `apt-get update` takes `/var/lib/apt/lists/lock`, as a locked machine's download does, and `apt-get install` and `apt-get remove` each take `/var/lib/dpkg/lock-frontend`, `/var/lib/dpkg/lock` and `/var/cache/apt/archives/lock`. While it waits, the operation's output names the lock and the process that holds it. A command that fails, where a look after it finds one of its locks held, is run again once that lock is let go: another program took it as the command began. Each command waits 10 minutes in all (`BOUND` in `operation/src/operations/apt/lock.rs`), and then fails with a message that names the lock and who holds it. A plan cannot change the bound.

---

## `@resource/apt-refresh`

Read apt's lists again from its sources, as one item of the description: an `apt-get update` that fails where a source could not be read.

```yaml
- module: "@resource/apt-refresh"
  id: "refresh"
# with the upgrade of every package after it
- module: "@resource/apt-upgrade"
  id: "upgrade"
  requires: ["refresh"]
```

The item takes no param, so it may leave `params` out.

- **It is one atom**, under the key `apt-refresh:lists`. Two items are that one atom.
- **It is a change on every run.** Nothing says what a refresh would bring but the refresh, and apt does not tell when its lists were last refreshed. So the probe reads nothing off the machine, and the item names no age: a param is refused by its name.
  - A preview shows the change, and refreshes nothing:

    ```
    [would change] apt-refresh:lists AptRefresh: modified: AptRefresh::Refresh
    ```

  - An apply of a plan that holds the item never ends as `no changes`. So keep it in the plan file that holds the machine's [`apt-upgrade`](#resourceapt-upgrade) item, under [an entry of its own](../guides/updating-a-machine.md), and out of a description you apply to find nothing to do.
- **The command is `apt-get update --error-on=any`**, under `sudo`. It installs and upgrades no package.
- **It fails where a fetch from a source failed**, as for a source that cannot be reached. apt's plain update only warns there, keeps the lists it has and exits 0. The item's does not: the run ends as failed, with apt's own errors in the operation's output, and nothing behind the item starts. So an upgrade behind a refresh never runs from lists an outage left as they were. Mend the source, or take it off the machine, and apply again.
- **You order the upgrade after it**, with `requires`, as the example does. lusid adds no order between the two items.
  - An upgrade item that requires the refresh is probed, in an apply, once the refresh has run. [Behind a refresh](#behind-a-refresh) says what each approval then does.
  - One that requires nothing is probed beside the refresh, from the lists as they were. Such an apply refreshes, and its upgrade is held to the versions the old lists named: where the refresh brought a newer one, [the upgrade fails and nothing is upgraded](#resourceapt-upgrade), and where the old lists held nothing waiting, nothing is upgraded until the next apply.
- **Beside an [`apt`](#resourceapt) item that installs a package**, in one epoch, the refresh and the install's own update are one command, the refresh's. So a source that cannot be reached fails that run before the install starts, where the install alone would go on.
- **After an [`apt-repo`](#resourceapt-repo) item**, have the refresh require it. A refresh that requires nothing may run before the repository's sources file is written, and then reads no list of it.
- **Its `on_change` fires on every apply**, since the item is a change on every run.
- **The run's record holds dpkg's version list from before the refresh and the one from after**, since the update is an operation of apt's: see [The versions before and after](./cli.md#the-versions-before-and-after). A run that only refreshes holds two lists that are equal.
- **On a locked machine the item is refused**, by its name, before anything is probed: no [lock](./lock.md) holds what a refresh brings, and [a locked install](#on-a-locked-machine) reads apt's lists again itself, in its download. Keep the item in a plan file that only the floating machines' entries name.
- **It is the machine's side**, where a machine's description is applied as [two sides](./lusid-toml.md#side): apt runs under `sudo`.
- **Its entry in the managed set** has the key, the item's path, and `changed` as what lusid did first. Nothing undoes a refresh, and the atom never reads as made: where the description stops naming the item, the entry is forgotten.
- **It waits for the lock on apt's lists**, `/var/lib/apt/lists/lock`, as an [`apt`](#resourceapt) item's own update does.

---

## `@resource/apt-repo`

Manage a third-party APT repository.

```yaml
- module: "@resource/apt-repo"
  id: "nodesource"
  params:
    name: "nodesource"
    uris: ["https://deb.nodesource.com/node_20.x"]
    suites: ["nodistro"]
    components: ["main"]
    key_url: "https://deb.nodesource.com/gpgkey/nodesource-repo.gpg.key"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | yes | Filesystem-safe basename for `/etc/apt/sources.list.d/<name>.sources` and `/etc/apt/keyrings/<name>.asc`. |
| `uris` | list of string | yes | Repository URIs. |
| `suites` | list of string | yes | Distribution suites (e.g. `["bookworm"]`), or exact paths ending in `/` for a flat repository. |
| `components` | list of string | unless flat | Components (e.g. `["main", "contrib"]`). A flat repository takes none. |
| `key_url` | string | yes | URL of the signing key, ASCII-armored: it is installed as `<name>.asc`, which apt reads as armor. |
| `key_fingerprints` | list of string | optional | The fingerprints the key is held to. Without it, the key is trusted as `key_url` serves it. |
| `types` | list of string | optional | Defaults to `["deb"]`. |
| `architectures` | list of string | optional | e.g. `["amd64"]`. |
| `enabled` | boolean | optional | Defaults to `true`. |

To have a repository gone, name it with `state: "absent"` and nothing else:

```yaml
- module: "@resource/apt-repo"
  id: "no-nodesource"
  params:
    name: "nodesource"
    state: "absent"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | yes | The repository whose two files are deleted. |
| `state` | string | yes | `"absent"`: the sources file and the key file are deleted, whatever each holds, and a link at either path is deleted, never what it leads to. Nothing is done where neither is there. |

An item without the word wants its repository there: no item says `state: "present"`. Two items of one name, one with the word, are a key conflict. Dropping the item of a repository lusid made, while its sources file is as lusid wrote it, deletes both files too: see [A type's undo](#a-types-undo).

### Holding the key to its fingerprints

apt trusts every key in the key file for every package the repository serves. `key_fingerprints` names the keys that file may hold:

```yaml
- module: "@resource/apt-repo"
  id: "docker"
  params:
    name: "docker"
    uris: ["https://download.docker.com/linux/debian"]
    suites: ["bookworm"]
    components: ["stable"]
    key_url: "https://download.docker.com/linux/debian/gpg"
    key_fingerprints: ["9DC8 5822 9FC7 DD38 854A  E2D8 8D81 803C 0EBF CD88"]
```

- A fingerprint is the 40 hex digits `gpg --show-keys <file>` prints for a primary key, or 64 for a version 6 key. Case and spaces do not matter. A short key ID is refused.
- The download must hold every primary key the list names and no other. Any other download is refused before a key is installed, and the error names the fingerprints it found.
- A key file on the target that holds other keys is a change: the key is downloaded again, under the same check.
- When the publisher adds, replaces or removes a key, the list in the plan changes with it.
- The key must be ASCII-armored. A key served as bare packets, as a `.gpg` file is, is refused.

lusid checks which keys the file holds, and apt verifies the signatures.

On a machine with a [lock](./lock.md), an item with no `key_fingerprints` refuses the run: see [What an atom fetches](#what-an-atom-fetches). The repository itself has to be a `[[source]]` of the lock, once it is on the machine: see [What a locked machine refuses](./lock.md#what-a-locked-machine-refuses).

### Flat repositories

A flat repository's suite is an exact path under the URI, ending in `/`, and it has no components.

```yaml
- module: "@resource/apt-repo"
  id: "example"
  params:
    name: "example"
    uris: ["https://example.com/debian13/x86_64/"]
    suites: ["/"]
    key_url: "https://example.com/debian13/x86_64/key.asc"
```

`components` on a flat repository is refused, and so is an exact path beside a named suite.

---

## `@resource/apt-upgrade`

Upgrade every package apt holds, as one item of the description.

```yaml
- module: "@resource/apt-upgrade"
  id: "upgrade"
# or, with the checks to run after an update
- module: "@resource/apt-upgrade"
  id: "upgrade"
  on_change:
    - module: "@operation/command"
      params: { command: "/usr/local/sbin/after-an-update" }
```

The item takes no param, so it may leave `params` out.

- **It names no package.** One item acts on every package apt holds. There is no upgrade of one package: a param is refused by its name.
- **It is one atom**, under the key `apt-upgrade:packages`. Two items are that one atom.
- **A preview names each package that waits**, with the version that is installed and the version the upgrade installs:

  ```
  [would change] apt-upgrade:packages AptUpgrade: modified: AptUpgrade::Upgrade(curl:amd64 8.14.1-1 -> 8.14.1-2, libnew:amd64 added at 1.0)
  ```

  - A package is named as dpkg names it, with its architecture, as in a run's [version lists](./cli.md#the-versions-before-and-after).
  - A package the upgrade adds, since a new version depends on it, reads `added at`.
  - The change holds every package, and an apply is held to exactly those versions. The plain log's line names them all and is never cut, and the preview's stream under `--json` holds the whole change.
  - **Read them there before a yes.** No ask names them all:
    - The terminal UI's ask after a preview holds the counts, and names no change. The atom's detail shows the change, wrapped, and scrolls to its last package.
    - The ask of an apply under `--step`, and of [a change the preview could not know](./cli.md#a-change-the-preview-could-not-know), names the changes that fit its pane and counts the rest.
    - The MCP server's ask names the atom's key and the kind of its change. [A result of its tools](./cli.md#a-bounded-result) cuts a text over 4 KiB and says that it did.
  - Nothing waiting is no change.
- **A preview and an apply name each package the upgrade leaves**, with the version it stays at and the version that waits. The upgrade removes no package, so a package whose new version would have another removed stays where it is: apt keeps it back. Moving it is yours, by hand, and the road is by apt's reason, which `apt-get -s install <package>` shows with nothing changed: `apt-get dist-upgrade` or `apt-get install <package>` where another package has to go, and `apt-mark unhold <package>` for a hold.

  ```
  [would change] apt-upgrade:packages AptUpgrade: modified: AptUpgrade::Upgrade(curl:amd64 8.14.1-1 -> 8.14.1-2)
  [would leave] apt-upgrade:packages AptUpgrade: not upgraded: lib-shared:all stays at 1.0, where 2.0 waits
  ```

  - The packages left stand beside the change and are no part of it: nothing is run for them.
  - **An item that changes nothing and leaves a package is not up to date, and never reads so.** Its line in an apply's log is `[left]` in place of `[ok]`, the terminal UI gives it the badge of an atom with something left, and a preview's change set holds the packages under `left_offline`, beside `NoChange`. The run still ends as `no changes`, and the item's `on_change` does not fire.
  - **An apply held to a preview is held to them too**: where it would leave another package than the preview named, it stops, as it does at a newer version.
  - **A package apt keeps back is named whatever apt's reason**, wherever a newer version of it waits: one whose newer version would have another removed, one held with `apt-mark hold`, and one whose newer version cannot be installed. lusid does not say which: apt gives no reason as data. So a machine with a package on hold reads as left on every run for as long as a newer version of that package waits.
  - One package apt keeps back is not named: one whose archive holds another build under the very version number that is installed. No version waits for it that lusid could name. Whether a package apt defers while its archive phases an update is named was not read on a machine that phases.
  - They are read from each installed package's candidate, the version apt would install, which `apt-cache show --no-all-versions` gives: a package is left where its candidate is newer than the version dpkg holds and the upgrade's simulation does not install it. apt names a package it keeps back only in its prose, which lusid does not read.
- **The probe refreshes nothing.** It reads dpkg's list of installed packages, then a simulated `apt-get upgrade`, which takes no lock and writes nothing, then each installed package's candidate, from `apt-cache show`, which keeps no cache. It runs no `apt-get update` and fetches nothing. A refresh is a change of its own, the [`apt-refresh`](#resourceapt-refresh) item's: see [Behind a refresh](#behind-a-refresh).
  - So its answer is as old as the lists apt has. apt does not tell when those were last refreshed, and the probed state says that it cannot tell.
  - A newer version that apt's lists do not hold yet is no change.
  - The installed version is the one dpkg's list holds, never one read from what apt printed.
  - **A package left part configured does not wait.** Where an upgrade failed as dpkg configured a package, the package is at its new version, and the next preview names it no more. `dpkg --configure -a` is yours to run.
  - **The probe fails, and offers no change, where apt's answer is no upgrade**: where the simulation would remove a package, or would take one back to an older version, as a pin above 1000 asks of apt. It fails too where apt names a package under `all` that dpkg holds under two architectures, since lusid cannot tell which version it replaces. Each message names the package.
- **The command is `apt-get upgrade --with-new-pkgs`**, never `dist-upgrade`, under `sudo`:

  ```
  DEBIAN_FRONTEND=noninteractive apt-get -y --no-auto-remove --no-purge -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold upgrade --with-new-pkgs
  ```

  - **It removes no package.** A package whose new version would need another removed stays at its version. The change does not name it, and the run names it beside the change, as left. A larger upgrade is yours to run by hand.
  - **It answers no prompt.** A configuration file someone changed stays as it is, and dpkg puts the package's new one beside it, as `<file>.dpkg-dist`.
  - **It may add a package** that a new version depends on. apt marks such a package as automatically installed. No entry of the [managed set](./lusid-toml.md#set) holds it, so lusid never removes it: `apt autoremove` is yours to run.
- **It installs the versions the change named, or nothing.** The operation simulates the upgrade once more just before it runs. Where apt would by then install another version of a package, add a package the change did not name or remove one, the operation fails and nothing is upgraded: preview again. Where fewer packages wait than the change named, it goes on, since each version it installs was approved.
- **An apply held to a preview stops at a newer version, and names the package.** Where apt's lists hold another upgrade by the apply than the preview's change set named, or the upgrade would leave another package, the run stops before the upgrade, and nothing is upgraded: [Approving an apply](./cli.md#approving-an-apply) says what each approval holds an upgrade to, and [`--change-set <file>`](./cli.md#--change-set-file) has the line that names each package with the versions approved and the versions found.
- **Beside an apt item that installs a package**, or an [`apt-refresh`](#resourceapt-refresh) item it does not require, the upgrade runs after that item's `apt-get update`. Where the update brings apt's lists a newer version than the change named, the upgrade fails as above, and an install after it does not start.
- **An `apt` item whose package is installed leaves it at its version**, whatever apt's lists hold. So a plan of installed packages with no upgrade item upgrades nothing. An install of a package that is not there is apt's own: it may bring a newer version of a package the new one depends on.
- **Its `on_change` fires where a package was upgraded**, and not where nothing waited.
- **The run's record holds dpkg's version list from before the upgrade and the one from after**: see [The versions before and after](./cli.md#the-versions-before-and-after).
- **On a locked machine the item is refused**, by its name, before anything is probed: an update there is [a new lock](./lock.md#updating-a-locked-machine).
- **It is the machine's side**, where a machine's description is applied as [two sides](./lusid-toml.md#side): apt runs under `sudo`.
- **Its entry in the managed set** has the key, the item's path, and `found` or `changed` as what lusid did first. Nothing undoes an upgrade, and the atom never reads as made: where the description stops naming the item, the entry is forgotten and every package stays at its version.
- **It waits for apt's locks**, as an [`apt`](#resourceapt) item's install does: `/var/lib/dpkg/lock-frontend`, `/var/lib/dpkg/lock` and `/var/cache/apt/archives/lock`.

### Behind a refresh

An upgrade reads the lists apt has. So a machine is updated by two items: an [`apt-refresh`](#resourceapt-refresh) item, and the upgrade item, which requires it, as that section's example has them.

- **A preview answers from the lists as they are.** The refresh has not run, and a preview runs none. The upgrade's line names the versions the old lists hold, and is marked `follows a change`, as a prediction:

  ```
  [would change] apt-refresh:lists AptRefresh: modified: AptRefresh::Refresh
  [would change] apt-upgrade:packages AptUpgrade: modified, follows a change: AptUpgrade::Upgrade(curl:amd64 8.14.1-1 -> 8.14.1-2)
  ```

  - Where the old lists hold nothing newer, the upgrade has no line.
  - The upgrade is not `unknown` for the refresh: its probe can be made, so it answers. It is unknown, as with no refresh, only where `dpkg-query`, `apt-get` or `apt-cache` is not on the machine yet.
- **An apply held to that preview refreshes, then probes the upgrade again.** That is `lusid apply` on a terminal, `--change-set <file>` and the MCP tool `change_set_apply`.
  - Where it finds the upgrade the preview named, package for package and version for version, the upgrade is as approved, and runs.
  - Where it finds any other, the run stops there as [not as approved](./cli.md#--change-set-file), with exit code `3`: the refresh brought a newer version, or a package that did not wait before, or one the preview named waits no longer, or one the upgrade would leave that the preview did not name as left. It names each such package with the versions approved and the versions found, and upgrades nothing. apt's lists are refreshed by then.
  - Where it finds nothing waiting for an upgrade, and the packages left are those the preview named, or none is left, the run goes on, with nothing upgraded: the change the preview predicted was not needed.
  - **Preview again.** That preview names the versions the refreshed lists hold. Its apply refreshes once more, which most often brings nothing, and upgrades. On a terminal the screen offers that preview [after the stop](./cli.md#after-a-stop).
- **So an update of a machine whose lists are stale takes two previews.** To see the real versions in the first, apply the refresh alone before it, by its key:

  ```sh
  lusid apply <machine> --select apt-refresh:lists
  lusid apply <machine>
  ```

- **With nobody watching**, an apply held to a change set does the same: it ends with exit code `3` where the refresh brought something new, and a second preview and its apply go through. The refresh never makes it end as one that needs approval.
- **Under `--yes`** the apply refreshes and then upgrades to whatever the refreshed lists hold. Nobody is shown a version.
- **Under `--step`** the refresh's epoch is asked about first, and the upgrade's ask is then of the versions the refreshed lists hold. It names the changes that fit its pane.

---

## `@resource/aur`

Install Arch User Repository packages (requires an AUR helper on the target), or remove them.

```yaml
- module: "@resource/aur"
  id: "aur-helpers"
  params:
    packages: ["yay", "paru"]
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `package` | string | one-of | A single AUR package name. |
| `packages` | list of string | one-of | Multiple packages. |
| `state` | string | no | `"present"`, which it is where the field is left out, installs each package. `"absent"` removes each. |

With `state: "absent"` each package is removed where it is installed, by pacman's own remove under `sudo` and with no helper, as a [`pacman`](#resourcepacman) item with the word does.

A package is installed where pacman holds it by its own name, as for a `pacman` item: see [A package is named by its own name](#a-package-is-named-by-its-own-name). Where another installed package only provides the name, an `aur` item's install is offered and the helper is started for it. What the helper then does is the helper's, and lusid reads none of it first.

An `aur` item's probe starts `pacman` too, so it waits its turn among the `pacman` items': see [`pacman`](#resourcepacman).

An `aur` item whose package is installed leaves it at its version, and no item upgrades it: see [AUR packages](#aur-packages).

lusid runs `paru` as the run's user, never as root: `makepkg` refuses to build as root. `paru` starts `sudo` itself to install what it built, so the user needs a `sudo` that grants what `paru` asks of it, `pacman` among it. Where that `sudo` asks for a password, the run asks you once, as it starts, and `paru`'s `sudo` is given the password the run holds: lusid starts `paru` with `--sudoflags -A` and its own askpass helper named, and with `--sudoloop=true`, so `paru`'s `sudo` before the build and through it runs the command the run authenticates with, and a `sudo` that grants nothing ends the install before the build. Where `sudo` asks nothing, nobody is asked. See [A step that needs root](./cli.md#a-step-that-needs-root).

---

## `@resource/brew`

Install Homebrew formulae or casks on a Mac, or uninstall them. Homebrew itself is the person's to install: lusid does not install it, and a machine without `brew` fails the item's probe.

```yaml
- module: "@resource/brew"
  id: "tools"
  params:
    packages: ["wget", "jq"]
# or casks
- module: "@resource/brew"
  id: "apps"
  params:
    packages: ["firefox", "iterm2"]
    cask: true
# or, to have a package gone
- module: "@resource/brew"
  id: "no-docker-desktop"
  params:
    package: "docker"
    cask: true
    state: "absent"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `package` | string | one-of | A single formula or cask, by the name `brew info` gives it. |
| `packages` | list of string | one-of | Multiple packages, all formulae or all casks. |
| `cask` | boolean | no | `true` where the names are casks. `false`, which it is where the field is left out, where they are formulae. |
| `state` | string | no | `"present"`, which it is where the field is left out, installs each package. `"absent"` uninstalls each. |

- **A formula and a cask of one name are two things.** `docker` is a formula, the command line client, and a cask, the desktop application. An item says which it means with `cask`, and the two have two [keys](#keys).
- **A package is installed or it is not.** No version is read or held: an installed package that Homebrew calls outdated is as wanted. So an install takes the version Homebrew serves that day, and a [locked machine](#what-an-atom-fetches) refuses the item.
- **A package is found by any name Homebrew gives it**: a formula's name, its full name with its tap, an alias or an old name, and a cask's token or an old token. So `python` finds `python@3.13` where that is what the alias names. Name one package one way throughout a description: two items that name it by two names have two keys, so they are no [key conflict](#two-items-one-key) where one wants it gone, and an item renamed from one name to the other has lusid uninstall the package it made and install it again. Name a package of a tap the machine does not hold by its full name, as `hashicorp/tap/terraform`: `brew install` then adds the tap. A tap is no resource of its own.
- **`brew` never runs as root, and never under `sudo`**: Homebrew refuses root. The item is of the user's [side](./lusid-toml.md#side). A run whose worker is root is refused each `brew` item it covers, by name, before any probe.
- **Same-epoch atoms merge** into one `brew install --formula -- ...` and one `brew install --cask -- ...`, and those that uninstall into one `brew uninstall` of each kind, which run first, the casks' before the formulae's. The upgrade of a [`brew-upgrade`](#resourcebrew-upgrade) item of the same epoch runs ahead of them all.
- **Every `brew` asks nothing.** lusid starts each with `HOMEBREW_NO_ASK`, `HOMEBREW_NO_AUTO_UPDATE`, `HOMEBREW_NO_ANALYTICS`, `HOMEBREW_NO_ENV_HINTS`, `HOMEBREW_NO_INSTALL_CLEANUP` and `HOMEBREW_NO_AUTOREMOVE` set, so it asks for no yes, does not update Homebrew first, sends no analytics, and uninstalls the packages named and cleans up no other after an install or an upgrade. A [`brew-refresh`](#resourcebrew-refresh) item's `brew update` is the one `brew` that those variables do not hold to that: Homebrew may migrate a package as it refreshes, and [that section](#resourcebrew-refresh) lists what was read of it. It takes `HOMEBREW_FORCE_API_AUTO_UPDATE` out of each one's environment, which would have Homebrew fetch its package data again all the same. A line of a `brew.env` file is Homebrew's own to read, over each of these. An install may still change a package nobody named: Homebrew upgrades an installed formula that depends on what it installs where that one is outdated, and reinstalls one whose linkage broke. Homebrew's formulae are then as fresh as the machine's last `brew update`.
- **A cask whose installer needs root asks `sudo` itself, and lusid hands it no password.** Some casks run a `.pkg` installer, which Homebrew starts under `sudo`. The run has no terminal, and lusid takes `SUDO_ASKPASS` out of `brew`'s environment and names its own helper to no `brew`, so that `sudo` fails where it wants a password, and the install with it. Such a cask needs a `sudo` that asks the user nothing, as a hosted runner's does, or an install by hand before the run, which lusid then finds. Its uninstall runs under `sudo` too, so `state: "absent"` and the removal of one lusid installed need the same. Not verified on a Mac: what `sudo` does there with no terminal where Touch ID is set up for it.
- **An apply that installs or uninstalls a package leaves Homebrew's version list in its record**, once from before its first `brew` operation and once from after its last: every formula and every cask Homebrew holds, each with its version. See [The versions before and after](./cli.md#the-versions-before-and-after). The list is read with `brew list --versions --json`, which lists Homebrew's own directories, and downloads and sends nothing. It needs two things of the Mac: a Homebrew from 5.1.13 on, the first whose `brew list` takes `--json`, and a `jq`, which Homebrew looks for on the `PATH` and then among its own formulae. macOS 26.6.2 has one at `/usr/bin/jq`. On a Mac that lacks either, such an apply fails by `brew`'s own words before it installs or uninstalls anything. A preview reads no list, but for the probe of a [`brew-upgrade`](#resourcebrew-upgrade) item.
- **An uninstall takes the package alone.** With `state: "absent"` a formula goes with `brew uninstall --formula`, and a cask with `brew uninstall --cask`, never with `--zap`, `--force` or `--ignore-dependencies`. Where an installed formula or cask depends on it, `brew` refuses, uninstalls none of the packages the command names, and the run fails there. A package pinned with `brew pin` is not uninstalled, and `brew` exits as if it were: the run reads the uninstall as done. An item with `state: "absent"` finds the package still there at its next probe. The removal of a package lusid installed drops its entry all the same, so the package stays and lusid tracks it no longer. Unpin it first. Not verified on a Mac.

---

## `@resource/brew-refresh`

Refresh Homebrew on a Mac, as one item of the description: a `brew update`, which brings Homebrew itself to its newest version with each tap and the package data an upgrade reads.

```yaml
- module: "@resource/brew-refresh"
  id: "refresh"
# with the upgrade of every package after it
- module: "@resource/brew-upgrade"
  id: "upgrade"
  requires: ["refresh"]
```

The item takes no param, so it may leave `params` out.

- **It is one atom**, under the key `brew-refresh:homebrew`. Two items are that one atom. The key names Homebrew and no list: Homebrew holds none, and what a refresh moves is Homebrew whole.
- **It is a change on every run.** Nothing says what a refresh would bring but the refresh, and Homebrew gives no reading of when it was last refreshed as data. So the probe starts no `brew` and reads nothing off the Mac, and the item names no age: a param is refused by its name.
  - A preview shows the change, and refreshes nothing:

    ```
    [would change] brew-refresh:homebrew BrewRefresh: modified: BrewRefresh::Refresh(Homebrew itself to its newest version, with each tap and its package data; Homebrew may migrate a package it renamed or moved)
    ```

  - **A preview names no version of Homebrew.** Nothing says which version Homebrew comes to before the refresh has fetched it, and the probe reads none. A yes to the change is a yes to the newest Homebrew, whatever it is.
  - An apply of a plan that holds the item never ends as `no changes`. So keep it in the plan file that holds the Mac's [`brew-upgrade`](#resourcebrew-upgrade) item, under [an entry of its own](../guides/updating-a-machine.md), and out of a description you apply to find nothing to do.
- **The command is `brew update`**, as the run's user, with the variables [every `brew` of lusid's](#resourcebrew) is given. The one of them that keeps a `brew` from updating itself, `HOMEBREW_NO_AUTO_UPDATE`, stops no update asked for by name. It is given no `--force`.
- **The run's record holds Homebrew's own version from before the refresh and from after**, in the operation's output: lusid runs `brew --version` ahead of the update and behind it, each under a line that says which.

  ```
  Homebrew's version before the refresh:
  Homebrew 7.0.11
  Homebrew's version after the refresh:
  Homebrew 7.0.22
  ```

  - What `brew update` prints does not say it, where Homebrew goes to a tag. Run over Homebrew 7.0.11 on Linux, it took Homebrew to 7.0.22 and printed `Already up-to-date.`
  - The version is read after a refresh that failed too, which may have moved Homebrew all the same. It is text of the operation's output, and no event of its own holds it.
  - A `brew --version` that fails fails the item: the first before anything is refreshed.
- **It fails where a fetch failed**, on Homebrew's usual road: a `git fetch` of Homebrew's own repository or of a tap that fails, and a download of the package data that fails, each end `brew update` with exit code 1. The run then ends as failed, with Homebrew's own errors in the operation's output, and nothing behind the item starts. So an upgrade behind a refresh does not run from package data an outage left as it was, on that road. A tap that cannot be reached fails the refresh too: mend it or `brew untap` it, and apply again.
  - A failed refresh may be part done: Homebrew merges what it fetched before it says what failed.
  - Four things are no failure to Homebrew, read in its source: the fetch from a mirror that `HOMEBREW_BREW_GIT_REMOTE` or `HOMEBREW_CORE_GIT_REMOTE` names, a repository with no `origin`, a rebase of a tap that failed, and a migration that failed. So a refresh may end well with a formula unlinked and its cask not installed: Homebrew's own lines in the operation's output say so.
- **Homebrew does more than fetch as it refreshes**, and asks nobody. A yes to the change covers each. They are read in Homebrew 7.0.11's source, and the list may not be whole:
  - **It migrates a package it renamed or moved.** A formula or a cask Homebrew renamed is renamed in place. Where a cask became a formula, Homebrew installs the formula. Where a formula became a cask, Homebrew unlinks the formula, runs `brew cleanup`, which removes the old versions of every formula, and installs the cask. Where a cask was renamed to one that is installed already, the old one is uninstalled.
  - **It reinstalls the formula `pkgconf`** where that was built on another major version of macOS than the Mac now runs.
  - **It stashes what is not committed** in Homebrew's own repository and in each tap. In developer mode it puts that back. Otherwise it does not: it prints the `git stash pop` that does.
  - **It may untap** an old clone of `homebrew/core` or `homebrew/cask` that Homebrew no longer needs.
  - **It may download a Ruby of Homebrew's own**, and on a Mac with no `git` it installs Homebrew's.
- **The run's record holds Homebrew's version list from before the refresh and the one from after**, since the update is an operation of Homebrew's: see [The versions before and after](./cli.md#the-versions-before-and-after). A package Homebrew renamed, installed or cleaned up as it refreshed differs between the two. A reinstall at the version a package had does not, and a run that only fetched holds two lists that are equal.
  - So an apply of the item needs what [the version list](#resourcebrew) needs: a `jq`, and a Homebrew from 5.1.13 on. An older Homebrew is not refreshed by the item: run `brew update` there once by hand.
- **On a Homebrew in developer mode** the refresh moves the default branch of Homebrew's origin to its head, where any other Homebrew goes to its newest tag. A Homebrew that was on another branch is put back on that branch, as it was. That is Homebrew's own rule, and lusid sets nothing for it and takes nothing out: `HOMEBREW_DEVELOPER` and `HOMEBREW_UPDATE_TO_TAG` are the Mac's owner's. The version lines of the record say what Homebrew came to.
- **You order the upgrade after it**, with `requires`, as the example does. lusid adds no order between the two items.
  - An upgrade item that requires the refresh is probed, in an apply, once the refresh has run. [Behind a refresh](#behind-a-refresh) says what each approval then does, for apt's pair, and Homebrew's is held the same way.
  - One that requires nothing is probed beside the refresh, from the package data as it was. Such an apply refreshes first all the same, and its upgrade is held to the versions the old data named: where the refresh brought a newer one, [the upgrade fails and nothing is upgraded](#resourcebrew-upgrade), and where the old data held nothing waiting, nothing is upgraded until the next apply.
- **Beside a [`brew`](#resourcebrew) item**, in one epoch, the refresh runs first, then the upgrade, then the uninstalls and the installs.
- **Its `on_change` fires on every apply**, since the item is a change on every run.
- **On a locked machine the item is refused**, by its name, before anything is probed: a lock holds no package of Homebrew's.
- **It is the user's side**, where a machine's description is applied as [two sides](./lusid-toml.md#side): `brew` never runs as root, and never under `sudo`. A run whose worker is root is refused the item, by name, before any probe. On a Mac with two accounts it is applied by the run of the account that owns Homebrew.
- **Its entry in the managed set** has the key, the item's path, and `changed` as what lusid did first. Nothing undoes a refresh, and the atom never reads as made: where the description stops naming the item, the entry is forgotten.
- **The item has been applied on one Mac**, a macOS 26.6.2 on arm64, on 2026-12-27, three times, over a Homebrew made for the proof: a clone of Homebrew at 7.0.11 in a directory of its own, outside Homebrew's standard place, with one tap of two formulae.
  - The first apply took Homebrew to 7.0.22 and the tap to its newest commit, and two formulae of the tap then waited. `brew update` printed `Updated 1 tap` and no word of Homebrew's own move. The run's two version lists were equal.
  - The two applies after it found Homebrew at its newest: `brew update` printed `Already up-to-date.`, and the version was 7.0.22 before and after.
  - No apply has refreshed a Homebrew in its standard place, one that holds a cask, or one with a package to migrate.
  - The operation was also run over Homebrew 7.0.11 on Linux, in a Homebrew made for that run: it took Homebrew to 7.0.22, and with every fetch refused it failed, with Homebrew moved all the same to the newest tag it had fetched before.
  - Of what Homebrew does beside fetching, only the download of its own Ruby was seen, on Linux and on the Mac: the rest is read in its source.

---

## `@resource/brew-upgrade`

Upgrade every package Homebrew holds on a Mac, its formulae and its casks, as one item of the description.

```yaml
- module: "@resource/brew-upgrade"
  id: "upgrade"
```

The item takes no param, so it may leave `params` out.

- **It names no package.** One item acts on every package Homebrew holds. There is no upgrade of one package: a param is refused by its name.
- **It is one atom**, under the key `brew-upgrade:packages`. Two items are that one atom.
- **A preview names each package that waits**, with the version that is installed and the version the upgrade installs:

  ```
  [would change] brew-upgrade:packages BrewUpgrade: modified: BrewUpgrade::Upgrade(cask/rustdesk 1.4.9 -> 1.5.4, formula/xz 5.8.3 5.8.4 -> 5.8.5)
  ```

  - A package is named with its kind and by Homebrew's own name, with no tap, as in a run's [version lists](./cli.md#the-versions-before-and-after): `formula/xz`, `cask/rustdesk`.
  - The installed version is every version Homebrew holds of the package, as the version list has it: `5.8.3 5.8.4` for a formula that is there at two.
  - The version to come is Homebrew's word. Homebrew orders two versions by a scheme of its own, so the one that waits may read as the older: `formula/openssl@3 3.6.4 -> 3.5.10`. lusid compares no two versions of Homebrew's.
  - The change holds every package, and an apply is held to exactly those versions. The plain log's line names them all and is never cut. No ask names them all: read them [as an `apt-upgrade` item's](#resourceapt-upgrade), before a yes.
  - Nothing waiting is no change.
- **What waits is what `brew outdated --json=v2` names**, asked with no `--greedy`:
  - A formula waits where Homebrew counts none of its installed versions as current: none is the version its package data holds or a newer one, or that one is installed and not linked. Such a formula reads with one version on both sides, as `5.8.5 -> 5.8.5`.
  - **A cask whose version is `latest` never waits.** Homebrew can tell one that is behind only by downloading it.
  - **A cask that updates itself waits only where Homebrew finds its application older than the version its package data holds.** Where the application has updated itself, nothing waits, though Homebrew's record of the cask still holds the version it installed. A Homebrew told `HOMEBREW_NO_UPGRADE_AUTO_UPDATES_CASKS` names no such cask.
  - **Some packages wait by this reading that `brew upgrade` does not then take to the version named.** A cask Homebrew has disabled is skipped with a warning, so its item is a change on every run and its `on_change` fires each time. A formula Homebrew has disabled, a cask whose installer is manual and a cask whose new version asks for another macOS or architecture than the Mac's each fail the upgrade, by Homebrew's own words: Homebrew goes on with the other packages of that command, so the run is part done, and where it was the formulae's command the casks' is not started. A formula installed by an alias that has come to name another formula may be upgraded to that other one. Each is read in Homebrew's source, and on no Mac, and the list may not be whole. Such a package is yours to uninstall, to pin or to upgrade by hand. Homebrew's manual says of a pin that other packages which depend on newer versions of a pinned formula might not install or run correctly.
  - lusid takes `HOMEBREW_UPGRADE_GREEDY` and `HOMEBREW_UPGRADE_GREEDY_CASKS` out of the environment of the `brew` that reads and of each that upgrades, so a probe downloads no cask, whatever shell started the run, and the upgrade is of what the probe named. A line of a `brew.env` file is Homebrew's own to read, and still counts.
- **A pinned package is left, and named**, with the version it stays at and the version that waits. Each package the item names as left is one someone pinned with `brew pin`. `brew unpin <package>` has the next apply upgrade it.

  ```
  [would leave] brew-upgrade:packages BrewUpgrade: not upgraded: formula/terraform stays at 1.10.2, where 1.10.3 waits
  ```

  - The packages left stand beside the change and are no part of it, as [an `apt-upgrade` item's](#resourceapt-upgrade) are: an item that changes nothing and leaves a package reads `[left]` and never `[ok]`, its `on_change` does not fire, and an apply held to a preview stops where it would leave another package than the preview named.
- **The probe refreshes nothing.** It runs `brew list --versions --json`, for the versions installed, then `brew outdated --json=v2`, each as the run's user. It runs no `brew update`, and lusid's `brew` updates nothing by itself: lusid takes `HOMEBREW_FORCE_API_AUTO_UPDATE` out of its environment too. A refresh is a change of its own, the [`brew-refresh`](#resourcebrew-refresh) item's: see [A refresh on a Mac](#a-refresh-on-a-mac).
  - So its answer is as old as the package data Homebrew has. Homebrew gives no reading of when that was last refreshed as data, and the probed state says that it cannot tell.
  - Where Homebrew's cache holds no package data at all, Homebrew downloads it before it answers.
  - The probe needs what [the version list](#resourcebrew) needs: a Homebrew from 5.1.13 on, and a `jq`. On a Mac that lacks either, the item's probe fails by `brew`'s own words.
  - A package that waits and that the version list does not hold fails the probe by its name: lusid shows no installed version it has to guess.
- **The commands are `brew upgrade --formula -- <formulae>`, then `brew upgrade --cask -- <casks>`**, as the run's user, each naming the packages that wait, with the variables [every `brew` of lusid's](#resourcebrew) is given. A package is named by its own name, with no tap: Homebrew finds an installed formula by it, and a full name would have Homebrew add the formula to the trust store of the user, which is theirs to write. Neither is given `--greedy` or `--force`, and a kind with nothing to upgrade starts no command.
  - **It removes no package.** Homebrew cleans up nothing after it and removes no dependency nothing needs. So the version a formula had stays beside its new one, and the version list after reads `5.8.3 5.8.4 5.8.5`. `brew cleanup` is yours to run.
  - **It answers no prompt.**
  - **It may install a package no change names**: a formula or a cask that a new version depends on and Homebrew does not hold yet. Homebrew gives no reading of those as data, so a preview cannot name them. The run's version list from after holds each.
  - **It may reinstall a formula at its own version**: Homebrew's manual says it reinstalls an installed formula that depends on an upgraded one where the upgrade broke its linkage. A package that depends on an upgraded one and is itself behind is upgraded too, and is one the change names, since it waits.
  - **It may quit a running application.** Homebrew quits the application of a cask it upgrades where the cask says to, and opens it again after. It does so where the run's user is signed in at the Mac's desktop, a run over SSH among them. A preview names the cask, and nothing says whether its application runs.
  - **A cask whose installer needs root fails where `sudo` asks**, as [a `brew` item's install](#resourcebrew) does: lusid hands no `brew` a password.
- **It installs the versions the change named, or nothing.** The operation reads what waits once more just before its first `brew upgrade`. Where Homebrew would by then install another version of a package, or a package waits that the change did not name, the operation fails and nothing is upgraded: preview again. Where fewer packages wait than the change named, or someone has pinned one, it upgrades those that still wait, since each version it installs was approved.
- **An apply held to a preview stops at a newer version, and names the package**, as [an `apt-upgrade` item's](#resourceapt-upgrade) does: [Approving an apply](./cli.md#approving-an-apply) says what each approval holds an upgrade to.
- **Its `on_change` fires where the upgrade ran and ended well**, and not where nothing waited.
- **The run's record holds Homebrew's version list from before the upgrade and the one from after**: see [The versions before and after](./cli.md#the-versions-before-and-after).
- **On a locked machine the item is refused**, by its name, before anything is probed: a lock holds no package of Homebrew's.
- **It is the user's side**, where a machine's description is applied as [two sides](./lusid-toml.md#side): `brew` never runs as root, and never under `sudo`. A run whose worker is root is refused the item, by name, before any probe. On a Mac with two accounts it is applied by the run of the account that owns Homebrew.
- **Its entry in the managed set** has the key, the item's path, and `found` or `changed` as what lusid did first. Nothing undoes an upgrade, and the atom never reads as made: where the description stops naming the item, the entry is forgotten and every package stays at its version.
- **The item has been applied on one Mac**, a macOS 26.6.2 on arm64, on 2026-12-27, over a Homebrew made for the proof: Homebrew 7.0.22 in a directory of its own, outside Homebrew's standard place, with one tap of two formulae, each of which installs one script and depends on nothing.
  - The first apply upgraded one formula from 1.0 to 1.1. The run's two version lists differed in that formula alone, as `1.0 -> 1.0 1.1`.
  - It left the other formula, which was pinned, at 1.0, and named it as left with 1.1 waiting.
  - A second apply upgraded nothing, and named the pinned formula as left again.
  - No apply has upgraded a cask, a formula that comes as a bottle or one with dependencies, and none has run over a Homebrew in its standard place. What Homebrew does with those is read in its manual and source.

### A refresh on a Mac

Homebrew's refresh is `brew update`. It fetches Homebrew's package data, and with it the newest version of Homebrew itself and of each tap, and then makes whatever migration that version needs.

- **The [`brew-refresh`](#resourcebrew-refresh) item runs it**, as a change a preview shows and an apply makes. Put it in the plan file that holds the upgrade item, and have the upgrade require it:

  ```yaml
  - module: "@resource/brew-refresh"
    id: "refresh"
  - module: "@resource/brew-upgrade"
    id: "upgrade"
    requires: ["refresh"]
  ```

- **Without the item, a Mac's upgrade item names what the Mac's last `brew update` brought**, and no version newer than that.
- **lusid's other `brew` commands never refresh.** A `brew` a person runs does: Homebrew updates itself before an install or an upgrade of theirs, once a day by default.
- **The upgrade item answers a preview from the package data Homebrew has**, marked `follows a change` behind the refresh, as [an `apt-upgrade` item answers from apt's lists](#behind-a-refresh). An apply held to that preview refreshes, probes the upgrade again, and stops as not as approved where the refresh brought another upgrade than the preview named.
- **To see the real versions in the first preview**, apply the refresh alone before it, by its key:

  ```sh
  lusid apply <machine> --select brew-refresh:homebrew
  lusid apply <machine>
  ```

---

## `@resource/command`

Run a shell command idempotently - gated by an `is_installed` probe.

```yaml
- module: "@resource/command"
  id: "my-tool"
  params:
    status: "install"
    install: "curl -sSL https://example.com/install.sh | sh"
    is_installed: "which my-tool"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `status` | `"install"` or `"uninstall"` | yes | Discriminator. |
| `install` | string | when `status = "install"` | Shell command to run when not installed. |
| `is_installed` | string | yes | Command, run with no shell; exit 0 means installed, and any other exit not installed. Never blank. |
| `uninstall` | string | when `status = "uninstall"` | Shell command to run when installed. |
| `sudo` | boolean | optional | Default `false`. `true` runs `is_installed`, `install` and `uninstall` under `sudo -A`, each through `sh`. For `is_installed` see [Probes a preview cannot make yet](#probes-a-preview-cannot-make-yet): a name the shell has built in, such as `test`, is then the shell's. |

An item with no `is_installed`, or a blank one, is refused as a plan error at the item, before anything is probed: lusid knows whether the thing is installed only by that command, and runs neither `install` nor `uninstall` on a guess. For an `install` that runs on every apply, say so with `is_installed: "false"`, and for an `uninstall` that does, with `is_installed: "true"`. Such an item changes on every apply, so a preview of its plan never answers that nothing would change.

`is_installed` is the item's probe, so lusid runs it whenever it probes the item: in an apply, and in a preview, which changes nothing else. Write one that only reads.

A command has no undo. Where the description stops naming one that lusid ran, lusid runs nothing, not its `uninstall` either: what the command did is left behind, the run says so, and an apply drops it from the set. See [A type's undo](#a-types-undo). To take it back, keep the item with `status: "uninstall"` for one more apply.

---

## `@resource/defaults`

Keep one setting of macOS: one key of one domain of the defaults system, at one value, as the `defaults` tool writes it.

```yaml
- module: "@resource/defaults"
  params:
    domain: "com.apple.dock"
    key: "autohide"
    type: "bool"
    value: true
# a setting of the machine's
- module: "@resource/defaults"
  params:
    domain: "com.apple.loginwindow"
    key: "DisableFDEAutoLogin"
    type: "bool"
    value: true
    sudo: true
# or, to have a key not set
- module: "@resource/defaults"
  params:
    domain: "com.apple.dock"
    key: "autohide"
    state: "absent"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `domain` | string | yes | The domain's name, as `com.apple.dock`, or `NSGlobalDomain`. A name, and never a path. |
| `key` | string | yes | The key within the domain. |
| `type` | `"bool"`, `"int"`, `"float"` or `"string"` | with a `value` | The value's type. It picks the flag `defaults write` is given: `-bool`, `-int`, `-float` or `-string`. |
| `value` | boolean, number or string, as `type` says | with a `type` | The value the key is to hold. |
| `state` | `"present"` or `"absent"` | optional | Default `"present"`: the key holds the value. With `"absent"` the key is not set, and the item holds no `type` and no `value`. |
| `sudo` | boolean | optional | Default `false`: the setting is the run's user's own. `true` is a setting of the machine's, read and written under `sudo -A`. |

- **The type is written, never guessed.** `value: 1` is an integer under `type: "int"` and a float under `type: "float"`, and `"true"` under `type: "string"` is a string. A value that is not of its type is refused as the plan is read: a string for a `bool`, a number with a fraction for an `int`.
- **Four types are held**: a boolean, an integer, a float and a string. Another `type`, as `"array"`, `"dict"`, `"date"` or `"data"`, is refused by name as the plan is read. A key that holds a value of such a type on the machine is written over by an item that wants one of the four, and deleted by `state: "absent"`.
- **A value is compared as its type.** `defaults` prints a boolean as `1` or `0`, a float with other digits than were written, as `48` for `48.0`, and a string in ASCII alone, as `t\u0113n\u0101 koe` for `tēnā koe`. None is a change: a second apply finds the key as wanted. The same digits as another type are another value: a key that holds the integer `1` is not the boolean `true`, and is written again.
- **A float is kept in single precision.** `defaults write -float` keeps about seven significant digits, and `defaults read` prints those: `123456789.125` reads back as `1.234568e+08`. Lusid compares a float in those seven digits, so a value written with more is as wanted where they agree, and two values that differ only past them are one.
- **Whose setting it is.** With no `sudo` the item is of the user's [side](./lusid-toml.md#side): `defaults` runs as the run's user, on that user's own defaults, and starts no `sudo`. With `sudo: true` it is of the machine's side: `defaults` runs under `sudo` and is told the domain as its file under `/Library/Preferences`, as Apple's own pages write a setting of the machine (`sudo defaults write /Library/Preferences/com.apple.loginwindow ...`). The two are two keys, so one description may hold both.
- **A domain is a name.** A path is refused, and so is a word that starts with `-`, which `defaults` would read as an option. `NSGlobalDomain` with `sudo: true` is refused too: this version does not hold the machine's global domain. A setting of one host (`-currentHost`), of a container or of a file elsewhere is not held either.
- **Nothing is restarted.** A program that is running may not see a new value until it starts again, and may write its own value back. Where a plan wants the program restarted, it says so in the item's `on_change`, as `killall Dock` in an [`@operation/command`](./operations.md).
- **Only what `defaults` can write.** A setting that a profile or MDM holds, or that only another tool writes, is not this type's. Whether the "Install macOS updates" switch can be set this way, with no MDM, is not verified: nothing here promises it.
- **A deleted key leaves its domain.** Where the key was the domain's last, macOS keeps the domain's file, empty, under the user's `~/Library/Preferences`: `defaults read <domain>` then says the domain does not exist, and `defaults delete <domain>` that it was not found. Lusid removes no domain, so the file stays until someone deletes it. Read on macOS 26.6.2 for a setting of the user's, and not verified for one of the machine's.
- **Its undo deletes a key lusid made.** Where the description stops naming a key that was not set before lusid wrote it, the key is deleted. A key that held a value before is left as it is: see [A type's undo](#a-types-undo).

---

## `@resource/directory`

Create / source / link / remove a directory.

```yaml
# Just ensure it exists
- module: "@resource/directory"
  id: "myapp-dir"
  params:
    state: "present"
    path: "/etc/myapp"
    mode: 0o755
    user: "root"
    group: "root"

# Recursive copy from a source
- module: "@resource/directory"
  id: "myapp-configs"
  params:
    state: "sourced"
    source: "./configs/myapp"
    path: "/etc/myapp"

# Symlink to a source
- module: "@resource/directory"
  id: "helix"
  params:
    state: "linked"
    source: "./dotfiles/helix"
    path: system.user.home + "/.config/helix"

# Remove it
- module: "@resource/directory"
  id: "old-app"
  params:
    state: "absent"
    path: "/etc/old-app"

# Hold it to the entries a list names
- module: "@resource/directory"
  id: "conf-d"
  params:
    state: "present"
    path: "/etc/myapp/conf.d"
    keep_only: ["base.conf", "tls.conf"]
```

| State | Extra fields |
| --- | --- |
| `"present"` | `path` (target-path, required), `mode`/`user`/`group` (optional), `keep_only` (optional list of strings), `sudo` (optional bool, default `false`). |
| `"sourced"` | `source` (host-path, required), `path` (target-path, required), `mode`/`user`/`group` (optional), `sudo` (optional bool, default `false`). |
| `"linked"` | `source` (host-path, required), `path` (target-path, required), `sudo` (optional bool, default `false`). No `mode`/`user`/`group`. Refused by a run that is [staged a copy of the project](./cli.md#what-a-run-in-a-dev-vm-or-over-ssh-is-staged). |
| `"absent"` | `path` (target-path, required), `sudo` (optional bool, default `false`). |

`sudo: true` runs the create/copy/symlink/remove and any follow-up chmod/chown
under `sudo -A` so an apply on this machine (which runs as the calling user)
can land target paths under `/etc/`, `/var/`, etc. Where `sudo` wants a
password, the run asks for it once, as it starts: see
[A step that needs root](./cli.md#a-step-that-needs-root).
The state probes run under `sudo -A` too, so a path under a parent you cannot
read (e.g. `/root/`) is still observed.

Under `sudo: true` each step is one of the system's own tools, run as root: `install`, `cp`, `rm`, `rmdir`, `chmod` and `chown` for a change, with `sh`, `ln` and `mv` or `perl` for a link, and `sh`, `cat`, `head`, `stat`, `readlink` and `find` for a probe. Where GNU's tool and the one macOS ships take different flags, lusid hands each its own:

- **A `sourced` directory is copied whole, and a link in it stays a link**: `cp --recursive` on Linux, `cp -R -P` on macOS. With no `sudo` the copy is the same `cp`. A Mac's `cp` copies each file's extended attributes too, which GNU's leaves.
- **A `linked` path is the old thing or the new link at every instant.** The link is made beside `path` and renamed over it: by `mv -Tf` on Linux, and by `perl`'s `rename` on macOS, whose `mv` has no flag that keeps a move out of a directory at the target. A Mac with no `perl` fails the item. With no `sudo` the worker renames the link itself.
- **A mode and an owner are read by `stat`**: `stat -L -c` on Linux, `stat -L -f` on macOS.

A `sourced` directory whose item names no `user` and no `group` is owned by the user the worker runs as, with all it holds, whoever owns the source: see [The user is read, not acted as](./system.md#the-user-is-read-not-acted-as). Under `sudo: true` it is root's.

With no `mode`, a file of the copy has the permission bits of its source as your machine holds it, less those the worker's umask takes away. On this machine a directory of the copy, `path` among them, has its source directory's bits the same way. In a run that is staged a copy of the project, over SSH and in the dev VM of an entry with a `remote`, and inside a root it does not: a directory's mode is not staged, so each directory of the copy has the mode the umask on that machine gives. A `mode` is the mode of `path` itself, and of nothing inside it.

`state: "absent"` removes the directory and all it holds. A directory lusid made that the description stops naming is removed only where it is empty: see [A type's undo](#a-types-undo).

A directory for a Windows entry takes less, and is made with no tool of the machine's: see [On Windows](#on-windows).

`keep_only` holds a `present` directory to the entries it names. Every other
entry is removed: a file, a symlink (never what it points at) or a whole
directory tree, a name starting with `.` included.

- An empty list empties the directory. With the field left out, no entry is
  touched.
- It makes no entry. A name the directory lacks is another resource's to
  write, before or after: a named entry is never removed.
- Each name is one path component. An empty name, `.`, `..` and a name with a
  `/` or a NUL byte in it are refused when the plan loads, before anything is
  applied. For a Windows entry each name is one Windows takes as it is written,
  as a part of a [target path](#target-paths) is.
- On Windows an entry whose name differs from a named one by case alone is the
  named entry, and stays: Windows reads a name in any case. An entry there
  whose name the rule above does not take, as a file named `CON`, fails the
  apply and is named in the error: remove or rename it by hand. A junction
  that is not named is removed itself, and never what it leads to.
- A `path` that is not a directory fails the apply.
- The removals of one directory are one change, which names each entry it
  removes. A second apply changes nothing.
- An entry whose name is not UTF-8 fails the apply and is named in the error:
  remove or rename it by hand.

A list of strings from the plan's params fits as it is, e.g.
`keep_only: params.people` for a directory with one file per person.

See the [files-and-directories guide](../guides/files-and-directories.md) for `sourced` vs `linked`.

---

## `@resource/file`

Create / source / link / remove a file. Same state vocabulary as `@resource/directory`.

```yaml
- module: "@resource/file"
  id: "nginx-conf"
  params:
    state: "sourced"
    source: "./config/nginx.conf"
    path: "/etc/nginx/nginx.conf"
    mode: 0o644
    user: "root"
    group: "root"
    sudo: true
```

| State | Extra fields |
| --- | --- |
| `"present"` | `path` (target-path, required), `mode`/`user`/`group` (optional), `sudo` (optional bool, default `false`). |
| `"sourced"` | `source` (host-path, required, must be a regular file), `path`, `mode`/`user`/`group` (optional), `sudo` (optional bool, default `false`). |
| `"linked"` | `source` (host-path, required, must be a regular file), `path`, `sudo` (optional bool, default `false`). No `mode`/`user`/`group`. Refused by a run that is [staged a copy of the project](./cli.md#what-a-run-in-a-dev-vm-or-over-ssh-is-staged). |
| `"absent"` | `path` (target-path, required), `sudo` (optional bool, default `false`). |

`sudo: true` semantics match `@resource/directory`: writes via stage-and-`sudo install`, at the item's `mode` and with none at `0644`, symlinks via a link staged beside `path` and renamed over it, removes via `sudo rm -f`. Probes run under `sudo -A` too.

`state: "absent"` reads the path itself and follows no link: a file or a link at the path is removed, a link whose target is missing among them, and never what a link leads to. A directory at the path fails the remove. A file lusid made that the description stops naming is removed the same way: see [A type's undo](#a-types-undo).

What a `sourced` file is where its item leaves a field out:

- **No `user` and no `group`.** The file's owner and group are those of any file the worker makes there, whoever owns the source: the user the worker runs as, and that user's group unless the directory gives its own. That is root over SSH, though the SSH user staged the project. See [The user is read, not acted as](./system.md#the-user-is-read-not-acted-as). Under `sudo: true` it is root's.
- **No `mode`.** The file has the permission bits of `source` as your machine holds it, by every way in: a source that is `0640` there is `0640` on the machine. The set-user-ID, set-group-ID and sticky bits are never copied. Under `sudo: true` the mode is `0644`, whatever the source's. Name a `mode` where the file's mode matters: a checkout's modes follow the umask it was made under.
- A write replaces the file, so one that was there before keeps neither its owner nor its mode.

A file for a Windows entry takes less, and is written with no tool of the machine's: see [On Windows](#on-windows).

What a `mode`, a `user` and a `group` are to a write:

- **The file is written at its `mode`.** A write of a `sourced` or a `present` file, new or edited, puts the file at `path` at the item's `mode`: not at its source's mode, not at `0644` under `sudo: true`, and not at one the umask gives. With no `sudo` the file is never at another mode. Under `sudo: true` it is `install` that writes: the one of GNU coreutils 9.7 was watched to keep the file its owner's alone, `0600`, while its bytes go in, and to set the `mode` after. So a file declared `0o600` is at no moment readable by anyone else, and a run that stops after the write leaves it at `0o600`.
- **The file is written as its `user` and `group`'s.** A write gives the file the `user` and the `group` its item names. With no `sudo` the worker gives its sibling temp file them, then the `mode`, and renames it, so where it may give them the file at `path` is never another's. Under `sudo: true` `install` is handed `-o` and `-g`: the one of GNU coreutils 9.7 was watched to make the file root's at `0600` while its bytes go in, and to give it the owner and the `mode` after. So an edit to a file whose item names an owner leaves it that owner's once written, and no one else may read it before. A worker that is not root may give a file a group it is in and no other user, so it gives what it may, and a write under `sudo: true` hands `install` only a name that names someone on the machine, since `install` refuses any other and writes nothing. What a write does not give, it leaves as "No `user` and no `group`" says: the atoms of the `user` and the `group` run one layer later and fail there, saying why, as they would with no write.
- **Each is still an atom of its own**, `file.mode:<path>`, `file.user:<path>` and `file.group:<path>`. After a write each finds nothing to do. Each changes its aspect where the bytes are as wanted and that aspect is not.
- **Whichever item names it.** Where two items declare one file and one of them names a `mode`, a `user` or a `group`, the file's one write is so.

### On Windows

A `file` and a `directory` of a plan for a Windows entry, each at a path [written the Windows way](#target-paths):

```yaml
- module: "@resource/directory"
  id: "notes"
  params:
    state: "present"
    path: target_path(system.user.home) + "notes"

- module: "@resource/file"
  id: "motd"
  requires: ["notes"]
  params:
    state: "sourced"
    source: "./motd.txt"
    path: system.user.home + "\\notes\\motd.txt"
```

What such an item may not write is a mistake at the param, which names it, as the plan is read and before any probe:

```
[mistake] desk (plan): plans/desk.lusid:10:13: Failed to convert plan item to resource: `@resource/file` takes no `mode` for windows: a file there has none, and takes the access its folder gives
```

- **No `mode`, no `user` and no `group`.** Windows holds who may reach a file in an access list, which lusid does not write. A file or a directory lusid makes takes the list its folder gives, as anything made there does. So no atom of a mode or an owner is made, and no write is told one.
- **No `state: "linked"`.** lusid makes no link on Windows. `state: "sourced"` copies the source.
- **No link in a `sourced` directory's source.** A source that holds a link is a mistake at the item's `source`, which names the link, as the plan is read: lusid copies no link on Windows, and does not follow one into what it leads to. So is a source that is itself a link. The same source is taken for Linux and for macOS, where the link stays a link.
- **No source from the secrets directory.** A `sourced` file whose source lies in the project's `secrets/` is a mistake at the item's `source`, as the plan is read: lusid keeps what it wrote of a secret's file beside the machine's set, in a file only its owner may read, and writes no such file on Windows yet. The [`secret`](#resourcesecret) type is not for Windows either.
- **No `on_change`.** No [operation](./operations.md) is for Windows yet.

How it is written:

- **With no tool of the machine's.** The worker itself makes, reads, copies and removes: no `cp`, no `stat` and no shell is started.
- **A file is whole or not at all.** Its bytes go into a new file beside `path`, which is renamed over it, so `path` names the file that was there or the new one with all its bytes. Where the write or the rename fails, the file beside `path` is removed and the item fails.
- **A file another program holds open** is renamed over where that program shares the file for deleting, and refused where it does not: the item fails with Windows's error, and the file stays as it was. Read on Windows 11 26H2. Close the program and apply again.
- **A write replaces the file**, so one that was there keeps nothing: the new file has its folder's access list, not the old file's.
- **A `sourced` file has its source's bytes and times**, and a `sourced` directory has its source's names and bytes: each directory and each file is made new. A copy of a tree that fails takes back what it made, so `path` holds the whole tree or is not there.
- **An item marked `sudo: true` is the administrator's.** A standard user's run [leaves it and says so](./lusid-toml.md#side). An administrator's run writes it, and leaves each item with no mark. Lusid starts no `sudo` on Windows: the worker has an administrator's rights from its start, and reads and writes a marked item itself, as it does any other. So what a mark gives a plan there is a write to a path that only an administrator may write. It protects nothing: the file takes its folder's access list, as an unmarked one does.

What stays as on every system: the states `present`, `sourced` and `absent`, `keep_only`, the [keys](#keys), and [the undo](#a-types-undo). A file lusid made that the description stops naming is removed where it is still what lusid wrote, and a directory where it is empty. A junction is a link: a directory's undo leaves one at its path, with what it leads to, and a `keep_only` removes one it does not name, and never what it leads to. A probe of a `present` or a `sourced` item follows a link at its `path`, as on every system.

---

## `@resource/flatpak` (experimental)

Install a Flatpak app.

```yaml
- module: "@resource/flatpak"
  id: "signal"
  params:
    state: "present"
    name: "org.signal.Signal"
    remote: "flathub"   # optional; defaults to "flathub"
    user: false         # optional; --system if false, --user if true
```

| State | Extra fields |
| --- | --- |
| `"present"` | `name` (string, required), `remote` (string, optional, default `"flathub"`), `user` (bool, optional). |
| `"absent"` | `name` (string, required), `user` (bool, optional), `delete_data` (bool, optional). |

Apps only. Cross-scope dupes (declaring user-scope when system-scope exists, or vice versa) don't trigger a re-install.

---

## `@resource/flatpak-remote` (experimental)

Manage a Flatpak remote.

```yaml
- module: "@resource/flatpak-remote"
  id: "flathub"
  params:
    state: "present"
    name: "flathub"
    url: "https://flathub.org/repo/flathub.flatpakrepo"
```

| State | Extra fields |
| --- | --- |
| `"present"` | `name` (string, required), `url` (string, required), `user` (bool, optional). |
| `"absent"` | `name` (string, required), `user` (bool, optional). |

A package may ship a system remote as a file under `/usr/share/flatpak/remotes.d/` or `/etc/flatpak/remotes.d/`, as Arch's `flatpak` ships `flathub`. flatpak adds it as it sets the system installation up, or opens one that is, unless it added it once before or a remote of the name is there. A listing as a user who may not set the installation up, as over SSH, where polkit refuses one outside an active session, does not, so on a machine where nothing has set it up `flatpak remotes` lists no remote of the name until the first `remote-add` there. The probe of a system remote that flatpak does not list reads the `remotes.d` of `/etc/flatpak` and `/usr/share/flatpak`, or of the directories `FLATPAK_CONFIG_DIR` and `FLATPAK_DATA_DIR` name, and a remote that a file `<name>.flatpakrepo` there names is shipped: lusid's add of it reads as a change, never as made, so dropping its item leaves it. The add is `flatpak remote-add --if-not-exists`, so it goes on where it meets the shipped remote, which keeps the package's URL. The next apply holds that URL to the item's as for any remote: a different URL is changed to the item's, unless the item names a `.flatpakrepo` file. A user's own installation takes no remote from a `remotes.d`.

---

## `@resource/git`

Clone or update a git working tree.

```yaml
- module: "@resource/git"
  id: "dotfiles"
  params:
    repo: "https://github.com/user/dotfiles"
    path: "/home/me/repos/dotfiles"
    version: "main"
    update: true
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `repo` | string | yes | Git URL. |
| `path` | target-path | yes | Where to clone. |
| `version` | string | optional | Branch / tag / SHA to check out. The apply that clones the checkout checks it out at once, so an item that requires this one reads `version` from the first apply. A branch is at its version where the checkout is on it, whether or not a tag shares its name, since `git checkout` takes the branch. A tag or a commit, short or full, is where `HEAD` is the commit it names in the checkout, so a later apply finds nothing to do. A tag or a commit the checkout has not fetched names nothing yet, so it is checked out, after a fetch where `update` is `true`. Any other name, as a remote-tracking branch such as `origin/main`, is checked out again on every apply, after a fetch where `update` is `true`, so the checkout follows it. |
| `update` | boolean | optional | Default `true`. Pulls a checkout that is on a branch on every apply, fast-forward only, and fetches before a later apply's checkout of `version`. |
| `force` | boolean | optional | Default `false`. `true` goes on where the working tree has local changes, and a checkout of `version` then discards them. A pull stays fast-forward only. |

A `version` that is a commit's full id, 40 hex digits or 64, names that commit and never a branch. The checkout is at its version only where `HEAD` is that commit. Where it is not, it is checked out as the commit itself, which leaves `HEAD` on no branch. A branch of the same name is never followed, as one a clone holds where the repository's default branch is named so. On a machine with a [lock](./lock.md), `version` has to be such an id: see [What an atom fetches](#what-an-atom-fetches).

A checkout has no undo. Where the description stops naming one that lusid cloned, the working tree is left behind as it is, the run says so, and an apply drops it from the set. See [A type's undo](#a-types-undo).

---

## `@resource/group`

Manage a Unix group.

```yaml
- module: "@resource/group"
  id: "deploy-group"
  params:
    state: "present"
    name: "deploy"
    gid: 1500
    system: false
    append_users: ["alice", "bob"]
```

| State | Fields |
| --- | --- |
| `"present"` | `name` (required), `gid` (optional), `system` (bool, optional), `append_users` (list of string, optional). |
| `"absent"` | `name` (required). |

A group lusid made that the description stops naming is left in place: the run says so, and an apply drops it from the set. See [A type's undo](#a-types-undo). `state: "absent"` is what removes a group.

---

## `@resource/launchd`

Keep a launchd job of macOS loaded, or not loaded: a job of the run's user, which starts at sign-in, or one of the machine's.

```yaml
# a job of the run's user
- module: "@resource/launchd"
  params:
    name: "com.example.sync"
    plist: "/Users/me/Library/LaunchAgents/com.example.sync.plist"
    user: true
# a job of the machine's
- module: "@resource/launchd"
  params:
    name: "com.example.backup"
    plist: "/Library/LaunchDaemons/com.example.backup.plist"
# or, to have a job not loaded
- module: "@resource/launchd"
  params:
    name: "com.example.sync"
    user: true
    loaded: false
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | yes | The job's label, the `Label` of its property list, as `com.example.sync`. |
| `plist` | target-path | with `loaded: true` | The job's property list, which a `file` item wrote. The job is loaded from it. |
| `loaded` | boolean | optional | Default `true`: the job is loaded. With `false` the job is not loaded, and the item holds no `plist`. |
| `user` | boolean | optional | Default `false`: the job is the machine's, in the system domain. `true` is a job of the run's user, in that user's login domain. |

The states a probe gives: `Loaded`, with whether the job runs where `launchctl` says, `NotLoaded` and `NoDomain`.

- **It manages a job a file wrote.** The type writes no property list. A `file` item writes it, with its mode and its owner, and the `launchd` item names that path and comes after it, as a `systemd` item manages a unit a file wrote. The job's program, its schedule and every other key are the file's content.
- **Whose job it is.** With `user: true` the item is of the user's [side](./lusid-toml.md#side): `launchctl` runs as the run's user and starts no `sudo`. With no `user` the job is the machine's: it is read as the run's user and changed under `sudo -A`. One label in the two domains is two jobs.
- **A user's job is loaded into the user's login domain**, `gui/<uid>`, where a job that starts at sign-in runs. macOS makes that domain when the user signs in at the desktop. For a user with no desktop session, as one reached over SSH alone, the domain is not there: an item that wants its job loaded then fails its probe with an error that names the job and the domain, before any change, in a preview too. An item with `loaded: false` is as wanted there. A property list under `~/Library/LaunchAgents` is loaded by macOS at the user's next sign-in, whatever lusid did.
- **Loaded is all it holds.** A job that is loaded is as wanted, whether it runs now or not: when a job runs is its property list's to say. A second apply changes nothing.
- **A changed property list is not loaded again.** launchd reads the list as the job is loaded. Where a plan changes a loaded job's list, the job keeps the old one until it is loaded again, at the next sign-in or boot.
- **A job that is disabled is not enabled.** `launchctl bootstrap` fails for a job that `launchctl disable` turned off, with launchctl's own words.
- **The verbs are the current ones**, which name a domain: `launchctl print`, `launchctl bootstrap <domain> <plist>` and `launchctl bootout <domain>/<name>`. The legacy `load` and `unload` are never run.
- **The label is one word.** A name that is empty, holds a `/`, a space or a control character, or starts with `-`, is refused as the plan is read.
- **Its undo takes the job out of its domain.** Where the description stops naming a job lusid loaded, the job is taken out with `launchctl bootout`. A job lusid found loaded stays: see [A type's undo](#a-types-undo).

---

## `@resource/pacman`

Install Arch Linux packages, or remove them.

```yaml
- module: "@resource/pacman"
  id: "desktop"
  params:
    packages: ["xorg-server", "xfce4-session"]
# or, to have a package gone
- module: "@resource/pacman"
  id: "no-telnet"
  params:
    package: "inetutils"
    state: "absent"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `package` | string | one-of | A single package name. |
| `packages` | list of string | one-of | Multiple packages. |
| `state` | string | no | `"present"`, which it is where the field is left out, installs each package. `"absent"` removes each. |

Each name is a package's own, and the first item above promises that the packages `xorg-server` and `xfce4-session` are installed. An item that wants a group's name installed, as `xfce4`, a name another package only provides or a name with a repository before it fails its probe, and one that wants such a name gone does nothing: see [A package is named by its own name](#a-package-is-named-by-its-own-name).

Same-epoch atoms merge into a single `pacman -S ...` invocation, and those that remove into a single `pacman -R ...`, which runs first.

**An install upgrades the machine.** Ahead of its `pacman -S`, an install runs `pacman -Syu`, which fetches pacman's databases again and upgrades every package the machine holds. So a run that installs one package may move many, and its record holds each: [the version lists](./cli.md#the-versions-before-and-after) from before and after name every package whose version moved. A run that finds each package installed upgrades nothing.

- **No change names what that upgrade moves, and no yes is held to it.** A preview shows the install alone. It is pacman's own way to install on Arch, where a package is built against the versions the databases hold that day.
- **It is not the [`pacman-upgrade`](#resourcepacman-upgrade) item's upgrade**, which names each package with both versions, installs from the databases it checked and replaces no package. An install's `pacman -Syu` is held to none of that: where a package of the databases replaces an installed one, it takes pacman's own answer, and replaces it.
- **Beside a `pacman-upgrade` item of the same epoch** the item's upgrade runs first, to the versions its change named. The install's `pacman -Syu` then fetches the machine's databases again and upgrades whatever they bring.

The probe of a package that is not installed has pacman print its install (`pacman -S --print <package>`), which changes nothing, for the packages the install would add, which the [managed set](./lusid-toml.md#set) keeps for [its undo](#a-types-undo):

- **One `pacman` or `aur` atom is probed at a time**, its `pacman -Q` and then its print, however many packages the plan names and the machine lacks. A print holds the packages of pacman's databases in its own memory, 57 MB over Arch's `core` and `extra`, so these probes take the memory of one `pacman`. A print took about a fifth of a second there, so a machine that lacks many packages is probed for about that long for each. A cancel, and an apply one of whose probes failed, wait for each probe still in line: a run waits for every probe it has out. The probe of a [`pacman-upgrade`](#resourcepacman-upgrade) item, of which a run has one, starts its own `pacman` beside them.
- **A print pacman refuses is an answer.** pacman knows no package its databases do not hold yet, and exits with 1. The install is offered all the same, and its entry in the set holds no package beside it. pacman exits with 1 for other errors too, as for a package that needs one its databases do not hold, and each is read so, but where it says that it was refused memory (`alloc failure:`).
- **A print that gave no answer fails the probe.** That is one a signal ended, as the kernel ends a process where the machine runs out of memory, one that says it was refused memory, and one that exited with any code but 0 and 1. It is never read as an install that adds nothing. The message names the command and how it ended. An apply ends there as failed, and a preview marks the atom as failed and goes on: see [A probe that fails](./cli.md#a-probe-that-fails).

The probe of a removal waits its turn among these. A removal's print that pacman refuses fails its probe: a removal has no answer without one.

With `state: "absent"` each package is removed where it is installed, and nothing is done where it is not:

- **A changed configuration file is kept as `<file>.pacsave`**, and one that was not changed goes with the package. That is pacman's own way, and lusid never gives `--nosave`.
- **Every package that requires it goes too.** lusid reads which from pacman as it probes, by a print that changes nothing, so a preview and the ask show each. Where one of them is a package the description still wants installed, as a `pacman` or an `aur` item, or one another [managed set](./lusid-toml.md#set) of the machine holds, the run is refused by a message that names it.
- **The command names each package it takes**: `pacman -R --noconfirm --color=never -- <packages>`. pacman removes those and no other, and refuses where a package has come to require one of them since the probe.
- **The packages that came with it stay.** Dropping the item of a package lusid installed, while the package is installed, is what takes those too: see [A type's undo](#a-types-undo).
- **The item removes its own package whichever set of the machine holds it**, as every `state: "absent"` does.
- **Two items of one package that differ in `state` are a key conflict.** A `pacman` and an `aur` item of one package have two keys, so they are none: where one wants the package gone and the other installed, the run is refused as a removal that takes a kept package.

### A package is named by its own name

An item's package is installed where pacman holds a package of that name. A package may provide another name beside its own, as Arch's `jack2` provides `jack`, and pacman counts such a name as met where another package depends on it. An item does not: on a machine that holds `jack2` and no `jack`, an item of `jack` is not as wanted.

- **The probe reads the name of the package pacman answers with.** `pacman -Q jack` answers with `jack2` and its version there, and exits 0. The item's package is installed where the answer names it.
- **What a `pacman` item then does is read from pacman's print of the install**, which reads the databases as pacman last fetched them:
  - **The print names the package: the install is offered**, as for any package that is not installed.
    - **A conflict is not read.** pacman's print of an install does not look for one. Where the package conflicts with the one that provides its name, the preview shows the install as a change, and the apply fails at the install, by pacman's words: `unresolvable package conflicts detected`. The install's `pacman -Syu` has run by then. The package the machine held stays: pacman asks whether to remove it for the other, and under `--noconfirm` takes its own answer, a no.
    - **The way out is yours**: name the package the machine holds, or make the swap by hand, with `pacman -S <package>`, which asks before it removes the other.
    - Where the two do not conflict, pacman installs the package beside the other.
  - **The print names no package of that name: the probe fails, by both names.**

    ```
    pacman holds no package named jack and would install none of that name: jack2 1.0-1, which the machine holds, provides it, and an item names a package by its own name
    ```

    - The databases hold no package of the item's name, and one that provides it. For such a name pacman installs a package that provides it, or nothing where the machine holds that package at the databases' version. So no install makes the item true: a preview offers no change for it, and an apply ends at the probe.
    - **The way out is yours**: name the package itself, as `jack2`.
    - A package of the item's name that came to Arch after the databases were last fetched is not seen until they are fetched again.
  - **pacman refuses the print: the install is offered.** pacman could not say what the install would add. The databases hold neither a package of that name nor one that provides it, as where the package the machine holds was built from the AUR, or the package needs one they do not hold. The install's `pacman -Syu` fetches them again, and the install fails by pacman's words where it still cannot be made, as `target not found`.
- **A group's name fails the probe, by the group's packages.** A group is a name pacman's databases list packages under, as `xfce4` on Arch, and pacman holds no package of that name. `pacman -S xfce4` installs each package of the group, so no install makes the item true:

  ```
  pacman holds no package named xfce4: it is a group, of exo, garcon, thunar, ..., and an item names a package by its own name, so name each of them
  ```

  - **The way out is yours**: name the packages. The words list each, as `pacman -Sgq xfce4` does, and a plan may name fewer.
  - The probe fails the same once the machine holds every package of the group. An item is one package: its key, what its removal takes and what another removal must leave are each of one.
  - A group is read from the databases as pacman last fetched them.
- **A name that only a package provides fails the probe on a machine that holds no such package too**, by what pacman's print of the install names, before anything is installed:

  ```
  pacman holds no package named jack and would install none of that name: its print of the install names jack2, and an item names a package by its own name
  ```

  - **The way out is yours**: name the package itself.
  - A name with a repository before it, as `extra/jack2`, fails the same way: pacman holds the package as `jack2`.
- **Where pacman refuses the print, such a name is not seen**, and the install is offered, as above. The set holds the name alone.
  - On a machine whose databases were never fetched, pacman then installs the group's packages, or a package that provides the name, and the item fails its probe on the next run.
  - Where a package of the group needs one the databases do not hold, the install fails by pacman's words, with nothing installed.
- **An item with `state: "absent"` has nothing to do** where another package only provides its name: the package is not installed. pacman's remove finds no package by such a name. It has nothing to do for a group's name either, and the group's packages stay: name each package to have it gone.
- **Dropping an item of such a name removes no package**: pacman removes none by a name that is only provided. A set holds such an item from a lusid that left the install to pacman.
  - **While the machine holds a package the item's install added, the run fails, by each**, and the set keeps its entry:

    ```
    pacman holds no package named jack to remove, where jack2 1.0-1 provides that name, and still holds what its install added: jack2, so name each in an item to keep it, or remove it by hand
    ```

  - **Where the set's entry holds no package beside the name, the entry is forgotten**, and the package that provides the name stays. That is an entry whose install pacman could not print before it was made, and every `aur` item's.
- **Dropping an item of a group, or of a name with a repository before it, removes no package either**, and its entry is forgotten, whatever packages it holds: lusid asks pacman for no removal by a group's name, which would take every package of the group. Such an entry is of a lusid that installed the name, or of an install pacman could not print.
  - The packages stay. One the plan names is then a package lusid found, which no later run removes.
  - Where that entry is the only thing the set holds as made by lusid, the run is refused until the plan names its key in `forget`, as any description is that stops naming every such thing: see [What the description stopped naming](./cli.md#what-the-description-stopped-naming).

---

## `@resource/pacman-upgrade`

Upgrade every package pacman holds on an Arch Linux machine, as one item of the description.

```yaml
- module: "@resource/pacman-upgrade"
  id: "upgrade"
# or, with the checks to run after an update
- module: "@resource/pacman-upgrade"
  id: "upgrade"
  on_change:
    - module: "@operation/command"
      params: { command: "/usr/local/sbin/after-an-update" }
```

The item takes no param, so it may leave `params` out.

- **It names no package.** One item acts on every package pacman holds. There is no upgrade of one package: a param is refused by its name.
- **It is one atom**, under the key `pacman-upgrade:packages`. Two items are that one atom.
- **A preview names each package the upgrade installs**, with the version that is installed and the version to come:

  ```
  [would change] pacman-upgrade:packages PacmanUpgrade: modified: PacmanUpgrade::Upgrade(app 1.0-1 -> 1.1-1, lib-b added at 1.0-1)
  ```

  - A package is named as pacman names it, as in a run's [version lists](./cli.md#the-versions-before-and-after).
  - A package the upgrade adds, since a new version depends on it, reads `added at`.
  - The change holds every package, and an apply is held to exactly those versions. The plain log's line names them all and is never cut. No ask names them all: read them [as an `apt-upgrade` item's](#resourceapt-upgrade), before a yes.
  - Nothing waiting is no change.
- **It names the versions pacman's servers hold as the preview runs.** The probe fetches pacman's databases itself, into a directory of lusid's own, and leaves the machine's own databases as they were: [below](#what-a-preview-fetches). So the first preview names the real versions, and one yes updates the machine.
- **What it installs is what pacman's own print names**: `pacman -Su --noconfirm --print --print-format '%n %v %R / %H / %P' --dbpath <the directory the probe fetched into>`, which prints each package an upgrade would install, with its version, what it replaces, what it conflicts with and what it provides, and changes nothing. The installed version is the one `pacman -Q` holds.
- **It replaces no package, and names the one it leaves.** Where a package of pacman's databases names an installed one in its `replaces`, as a package that was renamed does, `pacman -Su` asks whether to replace it, and under `--noconfirm` takes pacman's own answer, a yes: the installed package is removed. lusid has pacman ignore that installed package, with `--ignore`, so it stays where it is, neither replaced nor taken to a newer version of its own. A preview and an apply name it, with the version it stays at and the package that waits to replace it:

  ```
  [would change] pacman-upgrade:packages PacmanUpgrade: modified: PacmanUpgrade::Upgrade(app 1.0-1 -> 1.1-1)
  [would leave] pacman-upgrade:packages PacmanUpgrade: not upgraded: other stays at 1.0-1, where newother 2.0-1 waits to replace it
  ```

  - **The replacement is yours to make, by hand**: `sudo pacman -Syu`, which asks before it replaces. A preview leaves the machine's own databases as they were, so a `pacman -Su` there would find nothing of what the preview named.
  - **The rest of the upgrade is made without it, where pacman can make it.** Arch Linux supports no machine that is upgraded in part, so make the replacement soon: a package built against the one that replaces may not run beside the one left. Whether the item should upgrade nothing at all where a replacement waits is not settled.
  - **Where the upgrade installs the replacing package all the same, it is installed beside the one left.** That is a replacing package another package of the upgrade depends on, or a new version of a package the machine holds that another was merged into. Where the two conflict, the probe fails and names both, as for any conflict, below.
  - **lusid leaves a package pacman itself would not replace, too.** pacman's print names what a package replaces, and not whether this upgrade would replace it. pacman does not replace a package that a repository ahead of the replacing one still holds, or one `IgnorePkg` names. Where the replacing package is in the upgrade for another reason, lusid cannot tell those from a replacement, and leaves the package in each: it is named the same, and a newer version of its own is not installed.
  - An entry of `replaces` may hold a version, as `other<2`. Where the installed package's version does not meet it, pacman replaces nothing, and neither is the package left: lusid asks pacman, with `pacman -T`, which such entries the machine does not meet.
- **A package `pacman.conf` holds back is left, and named**, with the version it stays at and the version that waits. That is a package of `IgnorePkg`, of a group of `IgnoreGroup`, or of a repository whose `Usage` leaves out `Upgrade`, each of which pacman leaves out of an upgrade. lusid reads the names pacman counts as out of date, `pacman -Qqu`: one of them that the upgrade does not install is left, and a print of its own install names the version that waits.

  ```
  [would leave] pacman-upgrade:packages PacmanUpgrade: not upgraded: linux stays at 6.12.1-1, where 6.12.4-1 waits, held back by the machine's configuration
  ```

  - The packages left stand beside the change and are no part of it, as [an `apt-upgrade` item's](#resourceapt-upgrade) are: an item that changes nothing and leaves a package reads `[left]` and never `[ok]`, its `on_change` does not fire, and an apply held to a preview stops where it would leave another package than the preview named.
  - Each line says which of the two a package is left for, and the stream holds it as the package's `reason`: `Replaced` or `Ignored`.
  - **A package that is left and that the rest of the upgrade needs fails the probe.** Where a new version of one package depends on a newer version of a package that is left, pacman cannot make the upgrade, and says so: `unable to satisfy dependency 'lib-a>=2' required by app`. The probe fails by those words, and nothing is upgraded until the package is held back no longer. Typed on the machine, `sudo pacman -Syu` asks whether to skip the package that needs it, which lusid's does not answer.
  - **A replacement `pacman.conf` holds back may not be named.** With the replaced package or the replacing one in `IgnorePkg`, and the replacing one in the upgrade for the replacement alone, pacman passes the replacement over and no reading names it, so the item may read as up to date.
- **A conflict fails the probe, and names both packages.** Where a package the upgrade installs conflicts with one the machine holds, pacman asks whether to remove that one, and under `--noconfirm` takes its own answer, a no: the upgrade fails by pacman's words, "unresolvable package conflicts detected", and no package is changed. pacman's print does not look for conflicts, so lusid reads them off the print's `conflicts`, before the machine's own databases are touched. A preview then offers no change for the item, and its answer is a failed probe:

  ```
  this upgrade would fail: newlib 1.0-1 conflicts with other, which the machine holds. pacman removes no package for a conflict unless a person says yes, and lusid has it replace none, so nothing would be changed. `sudo pacman -Syu`, typed on the machine, asks before it removes or replaces a package the machine holds
  ```

  The last sentence is there where each conflict is with a package the machine holds.

  - **Nothing is upgraded until the conflict is gone**, and an apply ends at the probe. Where the words read `which the machine holds`, the upgrade is yours to run by hand: `sudo pacman -Syu` asks whether to remove that package, or to replace it where lusid left it for a replacement.
  - **A package the machine holds conflicts by its name or by a name it provides**, at a version the entry holds it to: `jack<2` beside a `jack2` that provides `jack=1.5`. The words then hold the entry, as ``(`jack<2`)``. lusid asks pacman which entries the machine meets, with `pacman -T`, and which installed package meets each, with `pacman -Qq -- <entry>`.
  - **A package lusid leaves for a replacement, and one `pacman.conf` holds back, conflicts as any other the machine holds.**
  - **Two packages of the same upgrade conflict too**, where one names the other, or a name the other provides, with no version. The words read `which the upgrade installs too`, and name no `pacman -Syu`: pacman asks nothing for those, typed or not, and fails.
  - **A package pacman may drop from the upgrade is in no conflict.** Where two packages of the upgrade conflict and one provides the other's name, pacman may make the upgrade without the one whose name is provided. So lusid reads no conflict for or against such a package. The preview's change still names it, as pacman's print does, and the upgrade then installs one package fewer than the change named.
  - **A package never conflicts with its own older version**, as one that provides a name and conflicts with it.
  - **Four conflicts are not read.** The preview then names the upgrade as a change, and the apply fails by pacman's words with no package changed. The machine's databases are by then the fetched ones, so it stands fetched and not upgraded, as below:
    - a conflict of a package pacman may drop, where the upgrade fails all the same, as on the version of it the machine holds, on a third package of the upgrade, or on a package that needs the dropped one at a version;
    - an entry with a version, as `other>=2`, against a package the same upgrade installs;
    - an entry in the `conflicts` of a package the machine holds, which names a package the upgrade installs, or a name it provides;
    - a second package that meets an entry, where the one pacman names is the entry's own package or one the upgrade installs.
- **The probe reads what waits from databases it fetched itself.** After its fetch, [below](#what-a-preview-fetches), it runs `pacman -Q`, then the print, then `pacman -Qqu`, each as the run's user, and the last two told the fetch's directory with `--dbpath`. Where a `replaces` holds a version it runs a `pacman -T` too, and where a package of the print has a `conflicts`, a `pacman -T` and then a `pacman -Qq` for each entry the machine meets: those read what is installed, and are told no directory. Where no package is out of date `pacman -Qqu` exits 1 and prints nothing, which lusid reads as none, whatever warning pacman wrote beside it.
  - **A database pacman cannot open fails the probe**, by pacman's own words: `error: could not open file`. pacman itself exits as if nothing waited there, so lusid reads the error it writes.
  - A line of a print that is no package at a version fails the probe by the line.
- **An apply brings the machine's own databases up to date, and then runs `pacman -Su`**, in one operation. Its fetch, its copy and its upgrade each run under `sudo`, and its reading as the run's user:
  - It fetches into a directory of its own, as the probe does, and makes pacman's print there once more.
  - **It installs the versions the change named, or nothing.** Where pacman would by then install another version of a package, or a package the change did not name, the operation fails, with the machine's databases and its packages as they were: preview again. Where fewer packages wait than the change named, it goes on, since each version it installs was approved. Where nothing waits by then, it copies nothing and starts no `pacman`.
  - **It puts the databases it read in place as the machine's own.** Each repository's `<repository>.db` is copied beside the machine's own with its time kept, and renamed over it, so no `pacman` reads half a file. Its `<repository>.db.sig` goes with it where the fetch left one, and where it left none, the machine's own is removed: it is the old database's.
  - **It then upgrades from those databases**, with no `-y`, so nothing is fetched after the check:

    ```
    pacman -Su --noconfirm --ignore <each package it leaves for a replacement> --color=never
    ```

  - **It removes no package**, and replaces none.
  - **It answers no prompt.** A configuration file someone changed stays as it is, and pacman puts the package's new one beside it, as `<file>.pacnew`.
  - **It may add a package** that a new version depends on. pacman holds such a package as installed as a dependency. No entry of the [managed set](./lusid-toml.md#set) holds it, so lusid never removes it.
  - **Where pacman's own lock is there**, `db.lck` under the path of its databases, nothing is copied and the operation fails by the file's name: a `pacman` is running, or one was killed. Where none is running, remove the file, and apply again.
  - **An upgrade that fails after the copy leaves the machine fetched and not upgraded.** Its databases are then newer than its packages, which Arch calls a partial upgrade and does not support. A download that fails does that, and so does a conflict the preview did not show. The run's words say so: install nothing there until `sudo pacman -Su`, typed on the machine, has made the upgrade or said why it cannot.
  - **What each ending leaves of the machine's own databases:**

    | How the apply ended | The machine's own databases |
    | --- | --- |
    | It stopped at the check, or nothing waited | As they were. |
    | Its fetch failed | As they were. |
    | pacman's lock was there | As they were. |
    | A copy failed | Some may be the fetched ones, and a copy that was not renamed, `.lusid.<repository>.db`, may lie beside them, which is safe to remove. The run's words say so, and name `sudo pacman -Syu`. |
    | The upgrade failed | The fetched ones, newer than the packages. |
    | The upgrade was made | The fetched ones. |

  - **Nothing of lusid's closes the moment between the check and the upgrade** against what is not lusid's: a `pacman -Sy` someone types there, or an edit of `pacman.conf`, changes what the upgrade reads. Two applies of lusid's never run at once on a machine.
- **An apply held to a preview stops at a newer version, and names the package**, as [an `apt-upgrade` item's](#resourceapt-upgrade) does: [Approving an apply](./cli.md#approving-an-apply) says what each approval holds an upgrade to.
- **Beside a `pacman` item that installs a package**, the item's upgrade runs first, and the install's own `pacman -Syu` after it: see [`pacman`](#resourcepacman).
- **A package no database holds is not upgraded**, as one built from the AUR: see [AUR packages](#aur-packages).
- **Its `on_change` fires where a package was upgraded**, and not where nothing waited.
- **The run's record holds pacman's version list from before the upgrade and the one from after**: see [The versions before and after](./cli.md#the-versions-before-and-after).
- **On a locked machine the item is refused**, by its name, before anything is probed: a lock holds no package of pacman's.
- **It is the machine's side**, where a machine's description is applied as [two sides](./lusid-toml.md#side): its probe's fetch and its upgrade each run under `sudo`.
- **Its entry in the managed set** has the key, the item's path, and `found` or `changed` as what lusid did first. Nothing undoes an upgrade, and the atom never reads as made: where the description stops naming the item, the entry is forgotten and every package stays at its version.

### What a preview fetches

The probe of a `pacman-upgrade` item, in a preview and in an apply, fetches pacman's databases into a directory of lusid's own, and reads what waits from there.

- **Each fetch has a directory of its own**: a new one under `/var/lib/lusid/pacman`, under a name made up at random. It is root's, written by root alone and read by all, so the run's user reads the databases there and cannot change them. Its `local` is a link to the machine's own, under the path `pacman-conf DBPath` gives. lusid makes it under `sudo`, and removes it under `sudo` once the readings it was fetched for have ended, however they ended.
- **The fetch is `pacman -Sy --noconfirm --dbpath <that directory> --logfile /dev/null`**, under `sudo`: pacman grants a fetch to root alone, and under `sudo` it runs as Arch ships it, with its download sandbox on. The machine needs no package beyond the `sudo` an apply there needs already.
- **The machine's own databases are not written**: not a byte of them, and pacman's log gains no line. So `pacman -Qu`, typed on the machine after a preview, still names what the machine's own last fetch brought.
- **The probed state says that its databases were fetched by the reading itself**: its `refreshed` is `ByTheReading`. It holds no time of its own: the run's record times the event that holds the state.
- **A preview with the item starts `sudo`.** On a machine whose `sudo` asks for a password, the run asks for it as it starts: see [A step that needs root](./cli.md#a-step-that-needs-root). A person `sudo` grants nothing cannot preview such a plan.
- **A preview with the item needs the network.** A fetch that reaches no server fails the probe by pacman's own words, `failed to synchronize all databases`, and nothing is read after it. So the item never reads as up to date for want of a server.
- **A server pacman gave up on fails nothing** where a later one answered. pacman then writes an `error:` line and exits 0, and a fetch fails by its exit code alone.
- **A repository pacman does not refresh fails the probe**, by its name. One whose `Usage` in `pacman.conf` holds no `Sync` is in `pacman-conf --repo-list`, and a fetch brings no database for it. Give it `Sync`, or drop the item from the plan. Any other fetch that ends well and brings less than the list fails the same way.
- **A server that lags is read as it is.** A fetch takes what the first server that answers holds. Where that is older than what the machine last fetched, a preview names older versions than `pacman -Qu` on the machine, or none.
- **Each fetch is whole**: about 9 MB for `core` and `extra`, three times for one `lusid apply` on a terminal, which previews, probes again and then upgrades.
- **Nothing keeps two fetches apart, since they share nothing.** A preview beside an apply, and two previews at once, each fetch into a directory of their own.
- **A run that is killed leaves its directory**, with its databases, until someone removes it: `sudo rm -r /var/lib/lusid/pacman/<name>`. A run that fails or is canceled removes its own.

### A refresh on Arch

pacman's refresh is `pacman -Sy`: it fetches a fresh copy of each database from the servers `pacman.conf` names, and changes no package.

- **No item of lusid's refreshes alone.** apt and Homebrew each have a refresh item, and pacman has none. On Arch a refresh does not stand alone: Arch's own page on maintaining a system says to never run `pacman -Sy`, and to always run `pacman -Syu`. After a refresh with no upgrade behind it, the databases name newer versions than the machine holds, and a package installed then, by `pacman -S <package>`, is built against versions the machine does not have.
- **The upgrade item needs none.** Its preview reads [databases it fetched apart](#what-a-preview-fetches), and its apply brings the machine's own up to date in the operation that upgrades. So nothing of lusid's leaves a machine refreshed and not upgraded, but an upgrade that fails after the copy: the item's section says what the run then says.
- **lusid runs `pacman -Sy` only with a `--dbpath` of its own**, and never on the machine's databases.
- **What fetches the machine's own databases:**
  - The apply of the upgrade item, where something waits, just ahead of its `pacman -Su`.
  - An install by a [`pacman`](#resourcepacman) item, whose `pacman -Syu` then upgrades the machine, to versions no change named.
  - A `pacman -Syu` typed on the machine, which upgrades it too.
- **Behind a `pacman` item that installs a package**, which the upgrade item requires, the item answers a preview from the databases its own probe fetched, marked `follows a change`, as [an `apt-upgrade` item behind a refresh](#behind-a-refresh) is. The install's `pacman -Syu` then upgrades the machine, and the item's apply finds nothing left, which is as approved.

### AUR packages

A package built from the Arch User Repository gets no upgrade item, and the `pacman-upgrade` item leaves each where it is.

- **pacman's databases hold no such package**, so `pacman -Su` never moves one, and neither pacman's print nor `pacman -Qqu` names one. lusid cannot name it as left: nothing on the machine says a newer version waits.
- **What waits for one is known only to the AUR**, which a helper asks over the network: a reading that fetches. And its upgrade is a build on the machine, from a build script that may have changed since the package was installed, which a yes to a version would not have shown.
- **Its version is in the run's record all the same**: `pacman -Q` lists a package a helper built, so [the version lists](./cli.md#the-versions-before-and-after) hold it.
- **An upgrade of one is yours**, with the helper, by hand.

---

## `@resource/podman`

Manage a podman container.

```yaml
- module: "@resource/podman"
  id: "redis"
  params:
    state: "present"
    name: "redis"
    image: "docker.io/redis:7"
    ports: ["6379:6379"]
    volumes: ["/data/redis:/data"]
    restart_policy: "always"
    running: true
```

| State | Fields |
| --- | --- |
| `"present"` | `name` (required), `image` (required), `command` (list, optional), `env` (list, optional), `ports` (list, optional), `volumes` (list, optional), `restart_policy` (string, optional), `network` (string, optional), `running` (bool, optional), `sudo` (bool, optional). |
| `"absent"` | `name` (required), `sudo` (bool, optional). |

---

## `@resource/registry`

Keep one value of the Windows registry: one named value of one key, at one type and data. Lusid reads and changes it by the registry's own calls, and starts no program.

```yaml
- module: "@resource/registry"
  params:
    key: "HKCU\\Software\\Example"
    name: "greeting"
    type: "REG_SZ"
    data: "kia ora"
# a value of the machine's
- module: "@resource/registry"
  params:
    key: "HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\WindowsUpdate\\AU"
    name: "AUOptions"
    type: "REG_DWORD"
    data: 2
    sudo: true
# or, to have a value not set
- module: "@resource/registry"
  params:
    key: "HKCU\\Software\\Example"
    name: "greeting"
    state: "absent"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `key` | string | yes | The key, from its hive: `HKCU\...` or `HKLM\...`. In a plan's string a `\` is written `\\`. |
| `name` | string | yes | The value's name within the key, of one or more characters. |
| `type` | `"REG_SZ"`, `"REG_EXPAND_SZ"`, `"REG_DWORD"` or `"REG_QWORD"` | with `data` | The value's type, by Windows's own name for it. |
| `data` | string or number, as `type` says | with a `type` | The data the value is to hold. |
| `state` | `"present"` or `"absent"` | optional | Default `"present"`: the value holds the data. With `"absent"` the value is not set, and the item holds no `type` and no `data`. |
| `sudo` | boolean | under `HKLM` | `true` for a value under `HKLM`. Left out, or `false`, for one under `HKCU`. |

- **Whose value it is.** A value under `HKCU` is the run's user's own, of the user's [side](./lusid-toml.md#side): a standard user's run applies it. A value under `HKLM` is the machine's, and its item says `sudo: true`: a run started as an administrator applies it, and a standard user's run leaves it and says so. Nothing starts `sudo` on Windows: the mark says the side.
- **A hive and a mark that disagree are a mistake**, as the plan is read: a value under `HKLM` with no `sudo: true`, at its `key`, and one under `HKCU` with it, at its `sudo`. An administrator's run applies no item of the user's side, and its `HKCU` is the administrator's own.
- **Two hives, each spelled one way**: `HKCU` and `HKLM`, in capitals, then one or more key names, each after one `\`. The long names, as `HKEY_CURRENT_USER`, PowerShell's `HKCU:\` and any other hive, as `HKCR`, `HKU` or `HKCC`, are each refused at the `key`. A key name holds any character but a `\`, a `/` among them, and a value's name may hold a `\` too.
- **Windows reads a key and a value's name in any case.** Two that differ only there are one value on the machine and two [keys](#keys) to lusid, which compares their text: write a name one way.
- **The type is written, never guessed.** `data: 2` is a number under `type: "REG_DWORD"`, and `"2"` under `type: "REG_SZ"` is a string. Data that is not of its type is refused as the plan is read: a string for a `REG_DWORD`, a number with a fraction, one below zero, or one past what the type holds.
- **Four types are held.** `REG_SZ` is a string. `REG_EXPAND_SZ` is a string in which a program that reads it expands each `%NAME%`: lusid writes and compares it as written, and expands nothing. `REG_DWORD` is a whole number from 0 to 4294967295, and `REG_QWORD` one from 0 to 18446744073709551615. Another `type`, as `"REG_MULTI_SZ"`, `"REG_BINARY"` or `"REG_NONE"`, is refused by name as the plan is read. A value that holds such a type on the machine is written over by an item that wants one of the four, and deleted by `state: "absent"`.
- **Data is compared as its type.** A string another program stored with no zero character at its end is the same string, so a second apply finds the value as wanted. The same text or number as another type is other data: a `REG_SZ` is not the `REG_EXPAND_SZ` of the same text, and is written again.
- **The registry holds no value to its type.** Read on Windows 11: a `REG_DWORD` of three bytes and a `REG_SZ` of three were each kept as given. Lusid reads neither as data, so such a value is never as wanted, and is written over.
- **A key that is not there is made**, with each key above it that is not there. Each takes the access its parent key gives. Windows makes no key directly under `HKLM`: read on Windows 11, an item whose key is `HKLM` and one name that is not there fails with Windows's error 87.
- **No key is ever removed.** `state: "absent"` deletes the value alone, and so does the [undo](#a-types-undo) of a value lusid made. A key lusid made to hold a value stays once the value is gone, empty or not: nothing says to lusid that it made the key, and a key may hold what lusid did not write. `reg delete` removes one by hand.
- **Nothing is restarted.** A program that is running may not read a new value until it starts again. Lusid writes the value, and what Windows or a program then does with it is theirs. The second example is the value Microsoft's pages name for the update policy "Notify of download and installation", and nothing here promises what Windows does under it.
- **No secret is a value's data.** The data is in the plan as written, and a preview's lines, the run's record and its stream each show it, with the data a write replaces. The registry holds it in the clear. So a password, or anything else that must stay secret, is never a registry item's data. Lusid owns no resource that stores a password or that signs a machine in by itself. On other systems a description that wants that uses a [`command`](#resourcecommand), which is not for Windows yet.
- **A long value is shown by its size.** The probe reads a value's bytes where they are 2048 or fewer, or no more than the wanted data's. A longer one is shown as its type and its size, is never as wanted, and is written over by an item that wants other data.
- **A standard user is refused under `HKCU\Software\Policies`**, read on Windows 11, with Windows's error 5. An administrator's run applies no `HKCU` item, so this version holds no value there. A policy of the machine's, under `HKLM`, is an administrator's item as any other.
- **The 64-bit view.** Lusid is a 64-bit program, and reads and writes the registry's 64-bit view. It asks for no other.
- **A run over SSH writes the user's own hive.** Read on Windows 11: `HKCU` in a standard user's session over OpenSSH's server is that user's hive, with the profile loaded. Not read: what `HKCU` is to a run that goes on after its session has ended.
- Not held: a key's unnamed value, its "(Default)"; a key's access list; and a whole key removed with what it holds.

---

## `@resource/scheduled-task`

Keep one task of a Windows machine's Task Scheduler: registered or not. A task starts one program, at the sign-in of the user it is for, or as the machine starts. Lusid reads and registers it by the Task Scheduler's own interface, and starts no program.

```yaml
# a task of the run's user, which starts at that user's sign-in
- module: "@resource/scheduled-task"
  id: "sync-at-sign-in"
  params:
    name: "example-sync"
    program: "C:\\Program Files\\Example\\sync.exe"
    arguments: "--quiet"
# a task of the machine's, which starts as the machine does
- module: "@resource/scheduled-task"
  id: "agent-at-boot"
  params:
    name: "example-agent"
    program: "C:\\Program Files\\Example\\agent.exe"
    account: "LocalService"
    sudo: true
# or, to have a task not registered
- module: "@resource/scheduled-task"
  id: "no-sync"
  params:
    name: "example-sync"
    state: "absent"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | yes | The task's name, in the root folder of the Task Scheduler's tree. |
| `state` | `"present"` or `"absent"` | optional | Default `"present"`. With `"absent"` the task is removed, and the item holds its `name`, and `sudo: true` for a task of the machine's. |
| `program` | string | where the task is to be registered | The program the task starts: its path, or a name Windows finds. It holds no control character, as a line break or a tab. |
| `arguments` | string | optional | What follows the program on its command line, as one string, with no control character. Default: nothing. |
| `sudo` | boolean | optional | `true` for a task of the machine's. Default `false`: a task of the run's user. |
| `account` | `"LocalSystem"`, `"LocalService"` or `"NetworkService"` | with `sudo: true` | The account a task of the machine's runs as. |

- **The item's mark says whose the task is, and so when it starts.** No item writes a trigger.
  - With no `sudo`, the task is the run's user's. It starts at that user's sign-in and runs as that user, in the session the sign-in made, with the least of that user's rights. It is of the user's [side](./lusid-toml.md#side): a standard user's run applies it, and one started as an administrator leaves it and says so.
  - With `sudo: true`, the task is the machine's. It starts as the machine does, before anyone signs in, and runs as the `account` the item names. It is of the machine's side: a run started as an administrator applies it, and a standard user's run leaves it.
- **No password is stored.** A task of the user's runs only in a session that user has signed in to, so Windows asks no password for it. A task of the machine's runs as one of three accounts of Windows's own that have none: `LocalSystem`, which holds every right on the machine, and `LocalService` and `NetworkService`, which hold a user's. Any other account is refused as the plan is read, at the `account`: a task that runs as an account whether or not its user is signed in needs that account's password stored, and no item takes a `password`. An `account` on a task of the user's is refused too. A task of the machine's names its account, and none is the default.
- **The account has to be able to read the program**, as a [service's](#resourcewindows-service) has to: `LocalService` and `NetworkService` read no file in a user's own folder.
- **The task is made from the item's own fields, and from no file.** A [`launchd`](#resourcelaunchd) job is its property list, which a `file` item writes. A task is not its definition's file: Windows rewrites a definition as it registers it, so a file could not be held against what is registered, and what a file asks for, a password among it, could not be refused as the plan is read.
- **Three settings are written with it**, each another than Windows's own default, so that a task that starts at a sign-in stays, on a laptop too: the task is never stopped for the time it has run, where Windows stops one after 72 hours; it starts on batteries; and it is not stopped where the machine goes on batteries.
- **lusid starts nothing.** A task that is registered starts at the next sign-in, or at the next start of the machine. lusid does not put the program's file there either: a [`file`](#resourcefile) item or a [`winget`](#resourcewinget) package can.
- **What is compared.** A task of the name that is registered is as wanted where it reads as lusid would have registered it:
  - it is enabled;
  - it has one action, which starts the item's `program` with its `arguments`, each compared as text, in the case it is written;
  - it has one trigger, enabled: at the sign-in of the run's user, or at the machine's start;
  - it runs as the run's user, in that user's own session and with the least of its rights, or as the item's `account`. An account is compared by its SID, since Windows reads one back by a name;
  - the three settings are lusid's.

  A task of the machine's is held to no rights: Microsoft's page says Windows ignores a task's rights for `LocalSystem` and `LocalService`, and what Windows reads back for a task as `LocalSystem` was not read on a machine. So a task as `NetworkService` with its account's highest rights reads as wanted too.

  A task that differs in any of these is registered over, and a preview shows that as `ScheduledTask::RegisterOver`, with what tells the task apart in the probe's state. A task that reads as one lusid registers is shown with its program and its arguments, which are then another program's where that program registered it. That holds for a task another program registered, where Windows lets the run read it and change it: Microsoft's page says a standard user reads, changes and removes only the tasks that user made, so a standard user's run may be refused another account's task, at its probe or at its change. Not read on a machine. Nothing else of a task is read, so one that differs only in its description, its dates, a delay or another setting is left as it is.
- **A changed definition takes hold at once.** Where an item's `program`, `arguments` or `account` changes, the next apply registers the task over itself, in one call, and the Task Scheduler holds the new definition from then: the task's next start is the new one. lusid starts nothing and stops nothing. What Windows does with a program that still runs as its task is registered over was not read on a machine, and no page of Microsoft's that was read says.
- **One tree of names.** The Task Scheduler keeps one tree of task names for the machine and every user of it, and lusid keeps each task in its root folder. So one name is one task: its [key](#keys) is `scheduled-task:<name>` whoever the task is for, and a description that names a task of the user's and one of the machine's by one name ends as a key conflict. Two users of one machine who apply one description name one task too, so give each user's task a name of its own: programs of Windows's own put the user's SID in the name, as `OneDrive Startup Task-<SID>`. To move a task from one side to the other, give it a new name, or first apply it with `state: "absent"` on the side that has it. An item that only gains or loses its `sudo: true` keeps its key, so no run removes the task of the side it left: the user's run then meets a task of the machine's, which Windows most likely refuses it, and the machine's run registers over a task of the user's, which then has no undo. Not read on a machine.
- **A name** is 1 to 238 characters. It holds no `\`, which would put the task in a folder of the tree, and it starts with no space. Windows keeps a task as a file of its name, so a name is one Windows takes for a file: it holds none of `/ : * ? " < > |` and no control character, ends with no space and no `.`, and is no device's name, as `CON`. Windows reads a name in any case, and the key is the name as the item writes it.
- **`state: "absent"` removes the task**, whoever registered it, where Windows lets the run.
- **The undo.** A task lusid registered where none was is removed once the description stops naming it, on the side its item was. One lusid found registered, or registered over another, is left as it is and forgotten: what it was is not kept. The removal takes the task of the name as it then is: one that another program has registered over lusid's since is removed with it, as a description with `state: "absent"` removes it.
- **lusid stops nothing as it removes a task.** It ends no program, and Microsoft's page of `schtasks /delete` says that a removal does not "interrupt a running program". Whether a program the task started goes on was not read on a machine.
- **The probe asks the Task Scheduler, and starts no program**: the task is opened, never registered, and its definition is read. A name no task has is an answer. Any other refusal fails the probe, as a task the run may not read. So does a lookup of an account's name that Windows fails for another reason than that no account has the name.
- **Read on two machines of Windows 11, over SSH.** In a standard user's session, one apply registered a task of the user's, and a second found nothing to change. An apply of the item with other `arguments` registered the task over itself, and the next found nothing to change. An apply of a description that no longer named the task removed it, and the next found nothing to change. In an administrator's session the same held for a task of the machine's as `LocalService`, but for the other `arguments`, which were not tried there. Windows read each account back by a name, where lusid had handed its SID: the user's bare name for the account a task runs as, the machine's name and the user's for the sign-in a task starts at, and `LOCAL SERVICE`. No task was started, since nobody signed in and no machine was started again. Not read on a machine: a task as it starts, a registration over a task whose program runs, a removal of one, a task another user registered, a standard user's removal of a task of the machine's, a `program` or `arguments` that start or end with a space, a machine where User Account Control is off, where Microsoft's page says Windows ignores a task's rights, and a machine where Administrator protection is on.
- Not held: a schedule of days and hours, a delay, a second trigger or a second action, a working directory, a task in a folder of the tree, a task that runs whether or not its user is signed in, a task with its account's highest rights, an account with a password, and a priority. Windows starts a task's program at a priority below the normal one where its definition names none, and lusid names none.

---

## `@resource/secret`

Materialise an age-encrypted secret as a file on the target.

```yaml
- module: "@resource/secret"
  id: "api-token"
  params:
    name: "api_token"           # → secrets/api_token.age
    path: "/etc/myapp/token"
    mode: 0o600                 # optional; default 0o600
    user: "myapp"               # optional
    group: "myapp"              # optional
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | yes | Secret name; resolves to `secrets/<name>.age`. |
| `path` | target-path | yes | Where the plaintext lands. |
| `mode` | number | optional | Default `0o600`. The secret is written at it, new or edited, as a [`file`](#resourcefile) is at its `mode`. |
| `user` | string | optional | Target file owner. The write of the secret, new or edited, gives the file this user, as a [`file`](#resourcefile)'s write gives its `user`. |
| `group` | string | optional | Target file group. The write gives the file this group, as for `user`. |
| `sudo` | boolean | optional | Default `false`. `true` reads and writes the file under `sudo -A`, as for [`@resource/file`](#resourcefile). |

See the [secrets guide](../guides/secrets.md) for the full flow.

---

## `@resource/systemd`

Enable / start / stop a systemd unit.

```yaml
- module: "@resource/systemd"
  id: "nginx"
  params:
    name: "nginx.service"
    enabled: true
    active: true
    user: false         # optional; --user if true
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | yes | The unit's whole name, as `nginx.service`. See [A unit's whole name](#a-units-whole-name). |
| `enabled` | boolean | optional | Default `true`. `true` enables on boot; `false` disables. |
| `active` | boolean | optional | Default `true`. `true` starts now; `false` stops. |
| `user` | boolean | optional | Default `false`. `true` operates on `systemctl --user`. |

### A unit offline

On a machine that is [offline](#offline), nothing runs and nothing can start. So a unit is applied in part:

- **`enabled` is read from the unit files, and set on them.** The probe is `systemctl is-enabled -- <name>`, with no `--root=`, since the worker is inside the root. `systemctl show`, the probe of a live machine, prints there that it is ignored. Where `enabled` differs, the unit is enabled or disabled with the same `systemctl enable` or `disable` a live machine gets, which act on the unit files.
- **`active` is neither read nor changed.** The probed state reads `active = not read`, and no start and no stop is made, whatever `active` asks.
- **A unit wanted `active` is shown as left, never as it is wanted.** The run says of it `not started: nothing can start on a machine that is not booted`: in the plain log on a `[left]` line where an `[ok]` line would stand, in a preview on a `[would leave]` line, and in the stream as the event `ResourceLeftOffline` and the `left_offline` of a change set's answer. A unit wanted `active: false` has nothing left: nothing runs in a root.
- **A unit with `user: true` is a plan error.** The worker is root in the root, and acts as no other user.

What the probe makes of each answer of `is-enabled`, by the word on the first line of its output:

| `is-enabled` prints | The unit is read as |
| --- | --- |
| `enabled`, `enabled-runtime`, `static`, `alias`, `indirect`, `linked`, `linked-runtime`, `generated`, `transient` | Enabled, as the live probe reads the same `UnitFileState`. |
| `disabled`, `masked`, `masked-runtime` | Not enabled. |
| `not-found` | Not enabled: the unit has no unit file, as before a package of the same plan brings it. The live probe reads a unit that is not there the same way. |
| `bad`, or any other word | A failed probe. |
| Nothing | A failed probe, with how `systemctl` exited and its stderr. |

The word is the answer, and the exit code says no more than the word does: `systemctl` exits 0 for `enabled` and `static`, 1 for `disabled`, and 4 for `not-found`.

### A unit's whole name

`name` ends in one of the eleven unit type suffixes of systemd.unit(5): `.service`, `.socket`, `.device`, `.mount`, `.automount`, `.swap`, `.target`, `.path`, `.timer`, `.slice` or `.scope`. A name that ends in none is an error at the name's place. For a short name such as `nginx`, the error names the service `systemctl` would read it as: `nginx.service`. Lusid appends nothing.

- `systemctl` completes a short name with a suffix that depends on the command, so `nginx` is a second spelling of a unit. Refused, it cannot become a second [key](#keys) for one unit.
- What stands before the suffix is one or more of the ASCII letters, the digits, `:`, `-`, `_`, `.`, `\` and `@`: the characters systemd.unit(5) gives a unit's name, the `@` of a template and its instance among them. A name with nothing before its suffix, as `.service`, or with any other character there, is an error at the name's place. The error names the character, or says that the name names no unit, and gives no name to write in its place: lusid does not guess the unit, and escapes and rewrites nothing.
- `systemctl` reads `ss*.service` as a pattern, so it would probe `ssh.service`, and it rewrites `a b.service` and `/home.mount` to other names. Each would be a second spelling of a unit, so each is refused.
- A name with no suffix and a character no unit's name holds, as `/home`, is told of its character.
- Where an `@` stands and how long a name is are left to `systemctl`, which refuses a name that starts with `@` and one that is too long, and takes `a@b@c.service` as written.
- Lusid hands `systemctl` the name after `--`, so a name that starts with `-`, as the root mount's `-.mount`, is read as a name.
- The same rule holds the `name` of [`@operation/systemd`](./operations.md#operationsystemd).

---

## `@resource/user`

Manage a user account, on Linux, on macOS and on Windows. [On macOS](#a-user-on-macos) and [on Windows](#a-user-on-windows) it is a local account.

```yaml
- module: "@resource/user"
  id: "deploy-user"
  params:
    state: "present"
    name: "deploy"
    group: "deploy"
    append_groups: ["wheel", "docker"]
    home: "/home/deploy"
    shell: "/bin/bash"
    comment: "Deploy user"
```

| State | Fields |
| --- | --- |
| `"present"` | `name` (required), `uid` (optional), `group` (string, optional), `append_groups` (list of string, optional), `comment` (string, optional), `home` (target-path, optional), `shell` (string, optional), `system` (bool, optional), `create_home` (bool, optional). |
| `"absent"` | `name` (required), `remove_home` (bool, optional). |

`append_groups` is append-only: missing groups are added, existing memberships are left alone, and groups not listed here are **not** removed. The account's primary group is one it is in, so listing it adds nothing.

A user lusid made that the description stops naming is left in place, with its home: the run says so, and an apply drops it from the set. See [A type's undo](#a-types-undo). `state: "absent"` is what removes a user.

On Linux `state: "absent"` removes the account with `userdel`, and its home too under `remove_home: true`. An account that still runs a process is not left for that: its processes are ended first. [On macOS](#a-user-on-macos) and [on Windows](#a-user-on-windows) the removal is another.

- **The change says so.** Where the account runs a process, the change reads `runs processes that are ended first`, in a preview and at an apply's ask. A yes to the removal is a yes to ending them.
- **What is ended.** On a machine booted with systemd that has `loginctl`, the account's linger is turned off and its sessions and its user manager are ended. Then each process still left is sent `SIGTERM`, and ten seconds later `SIGKILL`. A process is the account's where its real, effective or saved user id is.
- **A process that outlives that fails the run.** One still there ten seconds after its kill ends the run as failed, with the account's name and the process's id and command, and the account is left.
- **Two accounts are refused.** The run ends no process of root or of the account it runs as, the login whose `sudo` started it among them: either would end the run itself.
- **Where `/proc` is mounted with `hidepid`** and the run is not root, the probe sees no process of another account. The change then says nothing of them, and `userdel` refuses an account that runs one.
- **An account that starts its first process after the probe** has none ended. `userdel` then refuses the account in its own words, and the next apply ends it.
- **An apply held to a preview's change set** stops as not as approved where the account ran no process at the preview and runs one now, or the other way around: take a fresh preview.
- **On a machine that is not booted** no process is read and none is ended.

The plan does not set passwords, on any system. On Linux, combine with `@resource/command` shelling out to `chpasswd` for that - see the [arch-desktop example](../../examples/arch-desktop/).

### A user on macOS

On a Mac the item manages a local account: a record of the machine's own directory, which `dscl .` reads and writes. The params are the ones above, and each change runs under `sudo`, as on Linux.

```yaml
- module: "@resource/user"
  id: "ada"
  params:
    state: "present"
    name: "ada"
    uid: 502
    comment: "Ada Lovelace"
    append_groups: ["admin"]
```

What differs from Linux:

- **`uid` is required** for `state: "present"`. Nothing on a Mac picks an id for a record `dscl` makes.
- **`system` is refused**, at any value: a Mac has no range of system accounts that a tool picks an id from. For an account no person signs in to, give its `uid`, `shell: "/usr/bin/false"` and `create_home: false`, as macOS's own role accounts have them.
- **`name`** is a letter or `_`, then letters, digits, `_`, `-` and `.`. The rule is lusid's own, and narrower than macOS's: the name is a part of the record's path.
- Each of those three is a mistake a [`lusid check`](./cli.md#check) says for an entry whose `os` is macOS, before any machine is reached.
- **What an item leaves out, lusid writes**, since `dscl` picks nothing: `group` is `staff`, `home` is `/Users/<name>` and `shell` is `/bin/zsh`. `group` names a group that is there: lusid makes no group on a Mac.
- **`comment`** is the account's full name, the record's `RealName`.
- **`create_home`** makes and fills the home with Apple's `createhomedir`. It is true where it is left out.
- **An administrator is an account in the group `admin`**: `append_groups: ["admin"]`. The `sudoers` file Apple ships grants that group all of `sudo`: `%admin ALL = (ALL) ALL`. Not verified: that the group is all System Settings writes for an administrator. As on Linux, where it is `sudo` or `wheel`, the list is appended to. An item that stops naming `admin` leaves the account an administrator, and lusid takes no account out of a group.
- **A new `uid` for an account that is there is refused** as the change is applied. The record alone would take it, and every file of the account would keep the old one.
- **A new `home`** is written into the record, and nothing is moved, as on Linux.

An account lusid makes has no password. Lusid writes `*` as its record's `Password`, the mark a passwd entry has in the place of a password where the account has none, and writes no other credential.

- **What it can do**: own files, and run what root starts as it, such as a launchd job with a `UserName` or `sudo -u ada`.
- **What it cannot do** until it has a password: sign in at the login window, unlock the screen, or answer `sudo`.
- **What a person does after**: gives it a password, as an administrator, with `sudo dscl . -passwd /Users/ada` or in System Settings, under Users & Groups. Lusid never does, and holds none.
- dscl(1) says of that command that "if FileVault is enabled then the user's old password must be specified", and the account has none. Not verified on a Mac: whether it then takes a new password, that nothing signs in to an account made so, and whether an account whose password was first set so can unlock a disk that FileVault encrypts.

What a person does before:

- **macOS may ask before a program changes its accounts.** nix-darwin, which changes and removes accounts with `dscl`, says of it: on a terminal a dialog asks whether the terminal may administer the computer, and over SSH there is no dialog, so the change is refused until Remote Login allows full disk access for remote users, in System Settings under General, Sharing, the `i` beside Remote Login. Lusid has not met it on a Mac, and shows the tool's own words where a change is refused. A change refused in the middle of making an account leaves a record with a part of its properties: delete it with `sudo dscl . -delete /Users/<name>` once macOS allows the change, then apply again.

`state: "absent"` removes the record with `dscl . -delete`, and under `remove_home: true` the home first, with `rm -rf`. An account that runs a process has its processes ended first, as above: the change says so, a process that outlives its kill fails the run, root and the run's own account are refused, and an apply held to a preview's change set stops where the account's processes differ. What differs on a Mac:

- **Nothing refuses an account that runs a process.** `userdel` does on Linux, and nothing shows that `dscl` does. So an account that starts its first process after the probe is removed with that process still running, under an id no account has. End it by hand.
- **The processes are read from `ps`**, and `hidepid` is no matter of a Mac's.
- **What is ended.** The account's two launchd domains, `gui/<uid>` and `user/<uid>`, are taken down with `launchctl bootout`, so that launchd starts none of its jobs again. Then each process left is sent `SIGTERM`, and ten seconds later `SIGKILL`.
- **The home that is removed** is the one the record names, and only where its last part is the account's name, as `/Users/ada` is. Any other home is refused, and the account is left: a home such as `/var/empty` is one many accounts share. Remove such an account with `remove_home: false`.
- **The account's name stays in each group's list of members.** `dscl` removes the record alone. An account made later under the same name is in those groups: take the name out by hand with `dseditgroup -o edit -d <name> -t user <group>`.

The probe was run on a Mac, macOS 26.6.2, over the Mac's own account and over a name no account has. An account was made there with its home, and removed with it, by a person who applied the machine's side of the [macos example](../../examples/macos/): the next probe read the account `dscl` made, and macOS refused neither change. No run there has added an account to a group, or changed an account that was already there.

### A user on Windows

On Windows the item manages a local account: an entry of the machine's own account database. Lusid reads and changes it by the system's own calls, and starts no program.

```yaml
- module: "@resource/user"
  id: "kiosk"
  params:
    state: "present"
    name: "kiosk"
    comment: "Kiosk"
    append_groups: ["Users"]
```

- **The item is the administrator's, with no mark on it.** A `user` is of the machine's [side](./lusid-toml.md#side) on every system. A standard user's run leaves it and says so, and a run started as an administrator makes the account itself.
- **It takes `name`, `append_groups` and `comment`**, and `state: "absent"` takes `name` alone. Each other param is a mistake at the param, at any value, which a [`lusid check`](./cli.md#check) says for an entry whose `os` is Windows:

```
[mistake] desk (plan): plans/desk.lusid:10:12: Failed to convert plan item to resource: `@resource/user` takes no `uid` for windows: Windows gives each account its id
```

| Param | Why Windows takes none |
| --- | --- |
| `uid` | Windows gives each account its id. |
| `group` | An account there has no primary group to pick. Name its groups in `append_groups`. |
| `home`, `create_home` | Windows makes an account's profile, the directory under `C:\Users`, when the account first signs in. Lusid makes none and picks no path for it. |
| `shell` | An account there has no login shell. |
| `system` | Windows has no system accounts of that kind. |
| `remove_home` | Lusid removes the account and leaves its profile. |

- **`name`** is 1 to 20 characters and not all spaces, with no period at its end, no control character and none of `" / \ [ ] : | < > + = ; , ? *`, which is Windows's own rule. Windows reads a name in any case, so `Kiosk` and `kiosk` are one account there. They are two [keys](#keys), which lusid compares by their text: write a name one way.
- **`comment`** is the account's full name. Where it is left out, Windows gives a new account its name as its full name. A `comment` or a group that holds a zero character is a mistake at the param: Windows ends a text at one.
- **`append_groups`** names local groups that are there, each in any case: lusid makes no group on Windows. The list is appended to, as on every system, and lusid takes no account out of a group. A group is named as the machine names it. Not read on a machine: a Windows in another language than English, where `Users` and `Administrators` may have other names.
- **A new account is in no group but those the list names.** Windows puts it in none. `Users` is the group of an ordinary account, and **an administrator is an account in `Administrators`**.
- **A step that fails leaves the steps before it.** An account is made, then named, then added to each group, each by one call. A group that is not there fails the item with the account made, and the next apply finds the account and takes the rest.

An account lusid makes has a password that nobody holds. Windows has no mark for an account with no password: an account whose password is empty is one a person at the screen signs in to. So lusid draws 32 bytes from the system's generator, gives the account their text as its password, and keeps it nowhere: not in the set, the record, the stream or a log. The account is enabled.

- **No password signs in to it** until a person gives it one. Read on Windows 11: a sign-in to an account lusid made was refused with no password and with a guess, each as "the user name or password is incorrect", at the screen's kind of sign-in and at the network's. Once `net user` had given the account a password, the same sign-in passed with it.
- **A key may sign in to it with no password**, where the machine runs OpenSSH's server. For an account in the administrators' group that server reads one file for every administrator: Microsoft's page on its configuration says `%programdata%/ssh/administrators_authorized_keys` "is used instead" of the account's own file. So whoever holds a key in that file, who can already sign in as an administrator, can likely sign in as a new account in `Administrators` at once. Not run on a machine. An account in no such group has no file of keys until someone writes one into its profile: read on Windows 11, a key that opens the machine's administrators was refused for an account lusid made in `Users` alone.
- **What a person does after**: gives it a password, as an administrator, with `net user <name> *`. Lusid never does, holds none, and leaves the one a person gave: the next apply finds nothing to change.
- **The machine's policy on a password's age holds for the account.** Lusid sets no flag that keeps a password from expiring, so one a person gives it expires as the machine's policy says: the machine read gave a new account 42 days.
- **A machine whose policy asks for a complex password** should take the one lusid draws, by Microsoft's page of that policy: 44 characters with an upper case letter, a lower case letter and a digit, and without the account's name or a part of it. Where a policy refuses it all the same, the item fails with Windows's error 2245, by the page of the call. Not read on a machine: the machines read had no such policy on.

`state: "absent"` removes the account, and nothing more:

- **Lusid removes no profile.** Where the account ever signed in, the directory under `C:\Users` is data lusid did not write. Not read on a machine: whether Windows keeps that directory once the account is gone. The page of the call says nothing of it.
- **No process is read, and none is ended.** The change says nothing of what the account runs: sign it out first. Microsoft's page of the call says "An account cannot be deleted while a user or application is accessing a server resource". Not read on a machine: what Windows does with the removal of an account that is signed in or runs a process.
- **The account the run is as is refused**, by name, as the change is applied.
- Not read on a machine: the removal of an account Windows ships, such as `Administrator`.

A user lusid made that the description stops naming is left, as on every system.

Read on two machines of Windows 11, over SSH: both reads answer in a standard user's session and in an administrator's. In the administrator's, one apply made an account with a full name and in `Users`, a second found nothing to change, and a last removed it. Another apply made an account alone, and the next, of a plan that named it and added it to a group, changed it so. No directory was made under `C:\Users`.

---

## `@resource/windows-service`

Keep one service of a Windows machine: there or not, how it starts and whether it runs. An item keeps a service that something else installs, or makes one from a program.

```yaml
# keep a service that is there enabled and running
- module: "@resource/windows-service"
  id: "ssh-server"
  params:
    name: "sshd"
# make a service from a program, where none of the name is there
- module: "@resource/windows-service"
  id: "agent"
  params:
    name: "example-agent"
    program: "C:\\Program Files\\Example\\agent.exe"
    account: "LocalService"
# keep a service off
- module: "@resource/windows-service"
  id: "no-remote-registry"
  params:
    name: "RemoteRegistry"
    start: "disabled"
# or, to have a service stopped and removed
- module: "@resource/windows-service"
  id: "no-agent"
  params:
    name: "example-agent"
    state: "absent"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | yes | The service's name, as `sc.exe query` gives it under `SERVICE_NAME`. Never its display name. |
| `state` | `"present"` or `"absent"` | optional | Default `"present"`. With `"absent"` the service is stopped and removed, and the item holds its `name` alone. |
| `start` | `"auto"`, `"demand"` or `"disabled"` | optional | How the service starts. Default `"auto"`: with the machine. `"demand"`: when something asks for it. `"disabled"`: never. |
| `running` | boolean | optional | Whether the service runs now. Default `true`, and `false` for a service that is `"disabled"`. |
| `program` | target-path | with `account` | The program lusid makes the service from, where no service of the name is there. |
| `account` | `"LocalSystem"`, `"LocalService"` or `"NetworkService"` | with `program` | The account a service lusid makes runs as. |

- **Every service is the machine's.** Only an administrator makes, changes, starts, stops or removes one, so the item is of the machine's [side](./lusid-toml.md#side) with no mark on it: a run started as an administrator applies it, and a standard user's run leaves it and says so. An item takes no `sudo`.
- **An item with no `program` keeps a service that something else puts there**, as a [`systemd`](#resourcesystemd) item keeps a unit: a part of Windows, or what an installer made. Where no service has the name, the item's probe fails and says so. In a preview, where an item it `requires` is still to be applied, it is [unknown](#probes-a-preview-cannot-make-yet) instead.
- **An item with a `program` and an `account` makes the service where none of the name is there.** The service is the one program, in a process of its own, started with no argument, with its name as its display name. The program has to be one that speaks to the service manager: lusid does not put the file there, and does not read it. A [`file`](#resourcefile) item or a [`winget`](#resourcewinget) package that the service `requires` can.
- **No password is stored.** A service lusid makes runs as one of three accounts of Windows's own that have none: `LocalSystem`, which holds every right on the machine, and `LocalService` and `NetworkService`, which hold a user's. Any other account is refused as the plan is read, at the `account`: most sign in with a password, and no item takes a `password`. A virtual account, `NT SERVICE\<name>`, has no password either, and is not held yet.
- **The account has to be able to read the program.** Read on Windows 11: a service made as `LocalService` from a program in a user's own folder did not start, with Windows's error 5, "access is denied", since that account reads no file there. It started once the account was allowed to read and run the file. lusid sets no access on a program.
- **A service that is there is held to how it starts and whether it runs, and to nothing else.** lusid changes no service's program and no service's account. Where an item names a `program` and the service that is there has another command line than that program's path in quotes, or runs as another account, the probe fails and says so: take `program` and `account` off the item to keep the service as it is, or have it gone first. Letters are compared in any case.
- **`start` is what Windows calls the start type.** A delayed start and a start by a trigger are not read and not changed: a service set to either stays so. A driver is not a service of this type, and its name is refused by the probe.
- **A start is waited on.** lusid starts the service and reads its state until it runs, as often as the service's own wait hint says. A service that stops again fails the item. So does one whose progress stands still for 30 seconds, or for the longer time the service asked for. A stop is waited on the same way, and a service that is gone by then has stopped.
- **A program that is no service does not start as one.** Windows starts the program, waits for it to speak to the service manager, and gives up with its error 1053. The item fails there, with the service there and not running. Nothing is taken back: the next apply finds the service there, stopped, and tries the start again, and fails again until the program is one that answers. Dropping the item removes a service lusid made, as any other. Read on Windows 11: with a program that keeps running and never speaks, the start failed after 30 seconds, and Windows had ended the program by then. With one that exits at once it failed at once. Each time the service was left stopped.
- **A service that is disabled cannot run.** An item that says `start: "disabled"` and `running: true` is refused as the plan is read. Where a service is to be enabled and started, it is configured first.
- **A service on its way.** One that is starting, stopping or paused neither runs nor is stopped.
  - An item that wants a starting service to run waits for it.
  - lusid continues no paused service: an item that wants one to run fails, and says that it is paused, at each apply until somebody continues it.
  - lusid starts no service that is stopping: an item that wants one to run fails, with Windows's own refusal of the start or, where Windows takes the start as one of a service that runs, once the service has stopped, or after 30 seconds of a stop that makes no progress. The next apply that finds it stopped starts it.
  - An item that wants it stopped stops it, which Windows may refuse while the service starts or stops.
  - None of these was read on a machine.
- **`state: "absent"` stops the service and removes it**, whoever made it. Windows takes a service out once every program that holds it open lets go: where one does, as an open Services window may, the service stays until then, marked to go, and lusid's next apply finds it there still.
- **The undo.** A service lusid made is stopped and removed once the description stops naming it. One lusid found there is never removed: lusid takes back what it made of it, so the service is disabled again where lusid found it disabled, and stopped again where lusid found it stopped and started it. What lusid changed stays, as a service set from `demand` to `auto`: what it was is not kept.
- **A name is read in any case by Windows**, and its [key](#keys) is the name as the item writes it. A name is one to 256 characters, with no `/` and no `\`.
- **The probe asks the service manager, and starts no program**: the service is opened, never made, and its stored configuration and its status are read. The configuration is the one the service starts with next.
- **Read on two machines of Windows 11, over SSH.** In an administrator's session, one apply made a service from a small service program, and started it once its account could read the program. A second found nothing to change. An apply set it to start on demand and stopped it, one disabled it, and one enabled and started it again. An apply of a description that no longer named it stopped and removed it, and the next found nothing to change. In a standard user's session the item was left, and that session's read was refused for 9 of the 16 services it asked for, with Windows's error 5: the administrator's session was asked for 7 of the 9 and read each. Not read on a machine: the undo of a service lusid found, a machine where Administrator protection is on, a service with dependents, one that is paused, and one that another program holds open as it is removed.
- Not held: a service's arguments, its display name and description, its dependencies, its recovery actions, a delayed start, a trigger, an account with a password, and a driver.

---

## `@resource/winget`

Install one package of the Windows Package Manager's with `winget`, for the run's user or for the machine, or uninstall it. winget comes with Windows 11: lusid does not install it, and a machine without `winget` fails the item's probe.

```yaml
- module: "@resource/winget"
  id: "yq"
  params:
    id: "MikeFarah.yq"
# a package of the machine's
- module: "@resource/winget"
  id: "yq-for-everyone"
  params:
    id: "MikeFarah.yq"
    sudo: true
# or, to have a package gone
- module: "@resource/winget"
  id: "no-yq"
  params:
    id: "MikeFarah.yq"
    state: "absent"
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `id` | string | yes | The package's full id, as `winget show` gives it, in the case winget writes it. |
| `state` | `"present"` or `"absent"` | optional | Default `"present"`: the package is installed. With `"absent"` it is uninstalled. |
| `sudo` | boolean | optional | `true` for a package of the machine's. Left out, or `false`, for one of the run's user's own. |

- **Whose package it is.** winget installs a package in one of two scopes, and the item's mark says which. With no `sudo`, the package is the run's user's own, of the user's [side](./lusid-toml.md#side): a standard user's run applies it, with `--scope user`. With `sudo: true` it is the machine's, installed for every user: a run started as an administrator applies it, with `--scope machine`, and a standard user's run leaves it and says so. Nothing starts `sudo` on Windows: the mark says the side.
- **No item writes a scope.** The mark says it, so no scope and mark can disagree. An item with a `scope` is refused as the plan is read, as any param the type does not take.
- **One id in the two scopes is two packages**, with two [keys](#keys): `winget@user:<id>` and `winget:<id>`. Each `winget` lusid starts for an item names one scope, and reads and changes that scope's packages alone. Read on Windows 11: while the user's scope held a package, the machine's listing held none, and the reverse. Not read on a machine: one id installed in both scopes at once, but for a packaged app (MSIX) provisioned for every user, which an administrator's session reads as installed in both: see [`@resource/winget-upgrade`](#resourcewinget-upgrade).
- **A package is named by its full id**, and never by a name or a search word: every `winget` of an item is started with `--id <id> --exact --source winget`. An id is two to eight parts joined by `.`, each of 1 to 32 characters, with no space and none of `\ / : * ? " < > |`, and 128 characters at most, which is what winget's own manifests hold one to. Anything else is refused as the plan is read, and so is an id that starts with `-`, which winget would read as an option.
- **An id winget does not know reads as a package that is not installed.** Lusid reads no source to check an id: one that is well formed and names no package of the source, or names one in another case, is not installed. Such an item fails at its install, since winget finds nothing to install, and with `state: "absent"` it finds nothing to do and says no change. winget matches an id in one case alone: read on Windows 11, `winget show --id mikefarah.yq --exact` finds no package, and `MikeFarah.yq` finds it. Two items that differ only there have two [keys](#keys).
- **One source.** A package is one of winget's community source, which is named `winget` and comes with it. A package of the Microsoft Store's source, or of a source of one's own, is not held. Every `winget` names the source, so none stops at another source's agreement: read on Windows 11, a `winget list` that names no source ended with 0x8A150046 where the user had not accepted the Microsoft Store's, and lusid's own, which names `--source winget`, was asked nothing and accepted nothing of the Store's.
- **A package no source knows is none of this type's.** winget lists a program that was installed some other way under an id of its own making, as `ARP\Machine\X64\<key>` or `MSIX\<name>`: such an id is refused as the plan is read. A program installed some other way that winget matches to a package of its source reads as that package, installed: lusid installs nothing, and `state: "absent"` has winget uninstall it.
- **A package is installed or it is not.** An item reads and holds no version. An install takes the version the source serves that day: no lock holds a winget package, and a Windows entry takes no [lock](./lusid-toml.md#lock). An install asks for no upgrade: it is started with `--no-upgrade`, so where winget finds the package there already it leaves it and the install fails, with winget's code 0x8A150061. An upgrade is a [`winget-upgrade`](#resourcewinget-upgrade) item's, of every package of a scope.
- **The probe reads how `winget list` exits, and nothing it prints.** No verb of winget v1.30.320 gives the installed packages as data with each one's scope: `winget list` prints a table in the machine's language, `winget export` writes no scope, and `winget dscv3 package` holds none. So the probe runs `winget list --id <id> --exact --source winget --scope <scope>` and reads its exit code: 0 for a package installed in that scope, and 0x8A150014, winget's "No packages found", for one that is not. Any other exit of a listing fails the probe, by its code: a source winget could not open, an agreement it was not given. Two endings are started again first, each said below. The listing installs and removes nothing. winget writes a log of each run under its own directory, and may fetch its source's index first.
- **A `winget` that starts in the same millisecond as another is started again.** winget v1.30.320 opens a log of its own before it reads its command, in one directory for each user, named by the time to the millisecond. Of the `winget` of one user that start in one millisecond, one takes the name, and each other exits with 0x8A150001, prints nothing and has read nothing. Read on Windows 11, of `winget` started at one instant. One run's own `winget` can meet so, since a run probes the items of an epoch together. So can two runs of one user at once, and a run and a `winget` a person starts. Each `winget` that only reads is started again where it ends so, five starts at most: the listing, the version list's and the one that says whether an upgrade waits. The worker's log says each such start, at `debug`. One that ends so at each of the five fails the probe or the list, and the failure names the ways winget ends so each time: no `SystemRoot` in its environment, no log it can write, and a crash. A `winget` that changes a package, an install, an uninstall or an upgrade, is started again the same way, five starts at most, and logged the same way. Each of the three prints the package it found before it runs an installer or an uninstaller, so one that printed nothing installed and removed nothing. One that ends so at each of the five fails its operation, and the failure says that it installed and removed nothing and is safe to run again. That it prints first is read in winget's source at v1.30.320.
- **A `winget` that reads while winget's source is brought up to date is started again.** Each `winget` opens the installed packages, and for every scope but the machine's it asks Windows for the user's packaged apps (MSIX) to do so. A `winget` of v1.30.320 that asked while Windows put one of those in place has ended with Windows's code 0x80071130, "Fast Cache data not found.": a listing then says that it failed to open the predefined source. winget's own source is such an app: a `winget` that finds it due, with its package and the last look for a newer one both older than 15 minutes unless a setting says another, downloads its newer package and has Windows put it in place.
  - **Read on Windows 11**, in winget's logs of three previews of thirty `winget` items, each beside other `winget` of the same user: one of the others brought the source up to date, and 8, 4 and 9 of the thirty listings ended so, each within half a second of the end of that. Others that read then ran, and so did every `winget` after it. No deployment of another app was read, and no listing of the machine's scope ended so. So a run beside another of its user, or beside a `winget` a person starts, can meet it. One run alone was not seen to, and may: its listings find the source due together, and one of them brings it up to date beside the others.
  - **Each `winget` that only reads is started again where it exits with that code**, whatever it printed, since its words are in the machine's language: the listing, the version list's and the one that says whether an upgrade waits. The starts are the five above, whichever way each ended, and the worker's log says each, at `debug`. A reading whose `winget` ends in one of the two ways at each of the five fails the probe or the list. Where any ended with the code, the failure says how many did, and what winget printed at the last of them.
  - **A `winget` that changes a package is started once where it exits with that code**: its install, uninstall or upgrade fails, by the code. It opens the installed packages as a listing does, before it finds its package. It has printed by then, though, and nothing read says that the code comes from that step alone. So nothing says that it changed nothing.
- **An apply that installs or uninstalls a package leaves winget's version list in its record**, once from before its first `winget` operation and once from after its last: each installed package with its version. See [The versions before and after](./cli.md#the-versions-before-and-after). A preview reads no list, but for the probe of a [`winget-upgrade`](#resourcewinget-upgrade) item.
  - **The reading** is `winget dscv3 package --export`, the export of the package resource winget ships for Microsoft's DSC, which lusid tells on its stdin to read winget's own source alone and to give each version. It prints one JSON object for each package, on a line of its own, and lusid reads those lines and nothing else. It installs and removes nothing. As the listing does, it writes winget's log, and may fetch its source's index first. For each package it lists it also reads two files of the source's, the package's versions and one manifest, from winget's cache under the user's temporary directory, `WinGet\cache`, and downloads what the cache lacks. So on a machine whose cache is cold the reading reaches the source's server for each package. Read on Windows 11: a reading took 0.7 seconds, and one took 13.
  - **Which packages.** Each installed program winget matches to a package of its own source, named by that package's id. A program the source does not know is not in the list, and neither is one winget cannot match: one whose package the source dropped or renamed, or that winget matched by its name alone to more than one package or to another.
  - **Whose packages.** The export takes no scope. So a list holds the machine's packages and those of the user the run is started as, together, and does not say whose a package is: a standard user's run lists the machine's and that user's own, and an administrator's the machine's and the administrator's own. A package in the list under an item's id may be the other scope's. Neither lists a package of another user's. Of packaged apps (MSIX), winget reads those registered for the run's user alone: one installed for the machine that is not registered for that user is in no list.
  - **The version** is the installed one, as winget names it. For most packages that is the text of the program's own entry on the machine. Where the source's own files say which of its versions such a text stands for, winget gives the source's version. Where they say so for the package and the text fits none, winget gives a guess from the nearest where it can make one, and the text where it cannot: read on Windows 11, `< 3.15.2`. So a version may hold a space, and it rests on winget's copy of its source's index: where that copy changes between an apply's two lists, a package's version may differ between them though nothing on the machine changed.
  - **One id, several times.** Where winget finds one id installed more than once, as in both scopes, it lists the highest version alone. Where it lists an id on more than one line, the package shows each version with a space between. Both are read in winget's source at v1.30.320, and seen on no machine.
  - **A list that cannot be read** fails the apply before its first `winget` operation: winget ran and ended with a code other than 0, which the failure names, as where it cannot open or search its source or cannot download a listed package's files, or a line holds no version or is of another source. So an apply that would only uninstall a package fails, on a machine with no network whose cache is cold. A search of the source that fails is no warning here, as it is in the listing.
- **An installed package winget cannot match reads as not installed.** winget finds an installed program by an id only where it matches that program to a package of its source. Where it makes no match, the listing exits as for no package found, though the program is there. Among the ways that comes about: the source has dropped or renamed the package, winget matched the program by its name alone to more than one package or to another and passed it over, or the source failed in the search, which winget takes as a warning alone. An item with `state: "absent"` then finds nothing to do, and the removal of a package lusid made forgets it and leaves it installed. An item that wants it installed starts an install, which fails where the source no longer holds the package or fails again, and goes ahead where the source holds it and winget's install matches the program no better. The worker's log holds what each listing printed, at `debug`. Read in winget's source at v1.30.320, and seen on no machine.
- **winget needs its session's environment.** Read on Windows 11: started with no `SystemRoot` it ends with 0x8A150001 and prints nothing, and with no directory for temporary files, `TEMP`, `TMP` or `USERPROFILE`, with 0x80070005. A run started in a person's session has each. With no `SystemRoot` the probe fails after five starts, each of which left nothing to read, and with no directory for temporary files by its code.
- **Every `winget` asks nothing.** Each one of an item is started with `--accept-source-agreements` and `--disable-interactivity`, and an install with `--silent` and `--accept-package-agreements` too. The one that reads the version list is told the same in its own form, `acceptAgreements`, and asks nothing by itself. So a package's license is accepted by the plan that names it. `--silent` asks the package's own installer to show nothing, and what an installer does with it is the installer's: one that waits for an answer holds the run until it is [canceled](./cli.md#canceling-a-run).
- **What an install brings stays.** winget installs a package's dependencies first, and says which in text alone. The [managed set](./lusid-toml.md#set) holds the package and nothing it brought, and an uninstall takes the package alone: `winget uninstall` with `--silent`, never with `--force` or `--purge`.
- **An installer may not take the scope.** Where a package has no installer for the item's scope, winget refuses the install, with its code 0x8A150010, and the run fails there. Microsoft's own page says of a package whose installer is an `exe` that its "behavior around scope is not necessarily deterministic": such an installer may put its program elsewhere than winget asked, and the item's next probe then finds no package in its scope.
- **An administrator's run applies no package of the user's.** Its user's scope is the administrator's own, and winget run as an administrator refuses to uninstall some kinds of package of a user's scope. A package for each person who uses a machine is an item of that person's own run.
- **Never as the system account.** winget's maintainers do not support a `winget` run as the system account. An administrator's run is one an administrator started, in a session of their own.
- **What winget leaves behind is winget's.** Read on Windows 11, with a portable package: its install adds the directory of winget's links to the `PATH` of its scope, the user's or the machine's, which a program that is already running does not read. After the uninstall that `PATH` no longer held the directory and kept a `;` at its end, and winget's two directories for portable packages stayed, empty: `Links` and `Packages` under `%LOCALAPPDATA%\Microsoft\WinGet` for the user, and under `C:\Program Files\WinGet` for the machine. winget's own list of installed packages read the same as before the install.
- **Read on two machines of Windows 11, over SSH,** with winget v1.30.320 and one portable package with no dependencies. In a standard user's session, one apply installed it for the user, a second found nothing to change, a third with `state: "absent"` uninstalled it and a fourth found nothing to change. In an administrator's session, one apply installed it for the machine and a second found nothing to change. Once the description stopped naming it, an apply uninstalled it as a package lusid made, and the next found nothing to change. Not read: a package whose installer is an `exe`, an `msi` or an MSIX, one with dependencies, and a machine where Administrator protection is on.
- Not held: a version, an upgrade of one package, a pin, another source, an installer's own switches, its architecture and where it installs.

---

## `@resource/winget-upgrade`

Upgrade every package winget holds in one scope of a Windows machine, the run's user's own or the machine's, as one item of the description.

```yaml
# the packages of the run's user's own
- module: "@resource/winget-upgrade"
  id: "upgrade"
# the machine's packages, which an administrator's run upgrades
- module: "@resource/winget-upgrade"
  id: "upgrade-for-everyone"
  params:
    sudo: true
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `sudo` | boolean | optional | `true` to upgrade the machine's packages, installed for every user. Left out, or `false`, to upgrade those of the run's user's own. |

The item requires no param, so it may leave `params` out.

- **It names no package.** One item acts on every package of winget's own source that winget holds in the item's scope. There is no upgrade of one package: an `id` or a `package` is refused as the plan is read, as any param the type does not take.
- **Its mark says the scope**, as [a `winget` item's](#resourcewinget) does. With no `sudo`, the item upgrades the packages of the run's user's own, on the user's [side](./lusid-toml.md#side): a standard user's run applies it, with `--scope user`. With `sudo: true` it upgrades the machine's packages: a run started as an administrator applies it, with `--scope machine`, and a standard user's run leaves it and says so. Nothing starts `sudo` on Windows. An item with a `scope` is refused as the plan is read.
- **It is one atom for each scope**, under the key `winget-upgrade@user:packages` for the user's packages and `winget-upgrade:packages` for the machine's. Two items of one scope are that one atom. So on a machine with two accounts the upgrade runs once for the machine, in the administrator's run, and once for each user, in that user's own.
- **A preview names each package that waits**, with the version that is installed and the version the upgrade installs:

  ```
  [would change] winget-upgrade@user:packages WingetUpgrade(scope = user): modified: WingetUpgrade::Upgrade(scope = user, Microsoft.Teams 26304.1215.5447.8183 -> 26334.1708.5530.6563, Microsoft.WindowsTerminal 1.25.3131.0 -> 1.25.3551.0)
  ```

  - A package is named by its id in winget's own source, as in a run's [version lists](./cli.md#the-versions-before-and-after).
  - The installed version is the one winget's version list holds, as winget names it: [`@resource/winget`](#resourcewinget) says what that is.
  - The version to come is the newest one winget's source holds of the package: see below.
  - The change holds every package, and an apply is held to exactly those versions. The plain log's line names them all and is never cut. No ask names them all: read them [as an `apt-upgrade` item's](#resourceapt-upgrade), before a yes.
  - Nothing waiting is no change.
- **What waits is read as data, by four readings, and never off a printed table.** No verb of winget v1.30.320 prints the version an upgrade would install as data: `winget upgrade` prints a table. Pull request 6346 of `microsoft/winget-cli`, "Add JSON format for list outputs", was an open draft on 2026-12-25. So the probe makes these, in their order:
  1. **winget's version list**, `winget dscv3 package --export`, the reading [an apply of a `winget` item records](#resourcewinget): each installed package of winget's own source, with its installed version.
  2. **winget's own copy of its source's index**, for the newest version the source holds of each of those packages. The index is a SQLite file, `Public\index.db` in the directory of the package of Windows's that is winget's source, `Microsoft.Winget.Source_8wekyb3d8bbwe` (`src/AppInstallerRepositoryCore/Microsoft/PreIndexedPackageSourceFactory.cpp` of `microsoft/winget-cli` v1.30.320), which a standard user can read. lusid asks Windows PowerShell where that package lies, with `Get-AppxPackage`, and reads the file read-only, with a SQLite it carries. A package's newest version is its `latest_version` in the index's `packages` table (`src/AppInstallerRepositoryCore/Microsoft/Schema/2_0/PackagesTable.h`).
  3. **winget's own answer on whether an upgrade waits**, for each installed package whose newest version is another text than its installed one: `winget dscv3 package --get`. Its answer's `useLatest` is `false` where winget itself finds an upgrade, with the machine's pins and the installers that fit the machine counted (`src/AppInstallerCLICore/Commands/DscPackageResource.cpp`). lusid compares no two versions of winget's: the order is winget's own. An answer that says a package of the list is not there fails the probe by the package's name: winget answers so where it matches no installed program to the id, and where it matches more than one.
  4. **Whose the package is**, for each package that waits: how `winget list --id <id> --exact --source winget --scope <scope>` exits, as [a `winget` item's probe](#resourcewinget) reads it. 0 is a package installed in the item's scope.

  - **Read on two Windows 11 machines** with winget v1.30.320, on 2026-12-25: in each scope, the packages these readings named were exactly the packages `winget upgrade --source winget --scope <scope>` listed, each at the version its table gave as available.
  - **The index's layout is winget's own**, and no page of Microsoft's gives it as an interface. lusid reads the layout of major version 2 alone. An index of another major version fails the probe by name, and is never guessed at.
  - **A listing of PowerShell's that fails ends the probe**, by PowerShell's error. It never reads as a user with no source package, which fails the probe by a name of its own.
  - **The probe needs Windows PowerShell**, which is Windows's own.
- **The version a change names is the newest one winget's source holds**, which is what winget's own table shows where no pin holds the package (`src/AppInstallerCLICore/Workflows/WorkflowBase.cpp`). It is not always the version winget would take. Where a pin of the machine's, or the lack of an installer that fits the machine, holds the newest back and an older version is still an upgrade, winget would take the older. lusid's upgrade names the version the change showed, so such an upgrade fails by winget's own words, with nothing installed.
- **A package whose installed version winget cannot tell is left, and named**, with the version that waits. winget writes such a version as `Unknown` (`src/AppInstallerSharedLib/Versions.cpp`), and `winget upgrade --all` leaves the package unless told `--include-unknown`. Read in winget's source: no machine gave one. The line's form, with an id that names no package:

  ```
  [would leave] winget-upgrade:packages WingetUpgrade(scope = machine): not upgraded: Example.Tool stays at Unknown, where 2.0 waits
  ```

  - The packages left stand beside the change and are no part of it, as [an `apt-upgrade` item's](#resourceapt-upgrade) are: an item that changes nothing and leaves a package reads `[left]` and never `[ok]`, and an apply held to a preview stops where it would leave another package than the preview named.
- **Two kinds of package are left and not named.** No reading gives either as data, so an item may read as up to date with such a package behind:
  - **A package someone pinned.** winget's answer counts every pin of the machine's, a plain `winget pin add` among them (`src/AppInstallerRepositoryCore/PinningData.cpp`), so a package whose every newer version a pin holds back reads as one nothing waits for. `winget pin list` prints a table, which lusid does not read. Read in winget's source, and on one Windows 11 machine with winget v1.30.320, on 2026-12-27: two packaged apps that waited there, `Microsoft.Teams` and `Microsoft.WindowsTerminal`, were named by a preview until a test gave each a plain pin, and by none while the pins stood: a preview then read the item as one with no change.
  - **A package winget's source does not know, or that winget cannot match to its package.** It is in no list: [`@resource/winget`](#resourcewinget) says which programs those are.
- **A pin that holds a package to a range of versions fails that package's upgrade**, where a version inside the range is an upgrade. winget then says the package waits, the change names the newest version the source holds, which is outside the range, and winget refuses that version on every run, with nothing installed. Every other package is still upgraded, and the run ends as failed, by that package. Take the item out of such a machine's description, or the pin off the package. Read in winget's source, and on no machine.
- **A package whose installer names no scope fails its upgrade**, unless it is a packaged app, a portable program or a font. winget's answer takes such an installer for one that fits, and a `winget upgrade` that is told a scope refuses it (`src/AppInstallerCommonCore/Manifest/ManifestComparator.cpp`), as a `winget` install of such a package is refused. So the change names the package, and its command fails on every run, with nothing installed and every other package still upgraded. Each package that waited on the two machines named its scope. Read in winget's source, and on no machine.
- **A package whose manifest refuses an upgrade fails its upgrade** (`UpgradeBehavior: deny`): winget's answer says it waits, and winget then refuses the upgrade on every run, with nothing installed (`src/AppInstallerCLICore/Workflows/InstallFlow.cpp`). A machine gave one as waiting, `MSYS2.MSYS2`, whose manifest says so. Such a package is upgraded by its own means.
- **It upgrades one kind of package that `winget upgrade --all` would not**: a package whose manifest asks to be named for an upgrade (`RequireExplicitUpgrade`) and does not refuse one, which winget lists apart, as one of those that "require explicit targeting". lusid names each package to winget, and winget then takes it. Read in winget's source, and on no machine.
- **An upgrade may bring a package no change names.** winget installs what a package's new version depends on first, where the machine lacks it or holds an older version than the new one asks for (`src/AppInstallerCLICore/Workflows/InstallFlow.cpp`). winget gives no reading of that as data, so no preview shows it. The run's two version lists hold it.
- **A packaged app may be named by the machine's item and by a user's.** A packaged app (MSIX) is the user's own, and one that is provisioned for every user is the machine's too, where winget can list the provisioned packages (`src/AppInstallerRepositoryCore/Microsoft/PredefinedInstalledSourceFactory.cpp`): an administrator's session listed `Microsoft.Teams` in both scopes, and a standard user's in the user's alone. So the machine's item names it in an administrator's run, and a user's item in that user's.
  - **A packaged app that is in use may end as a success and not be upgraded yet**: winget stages the new version and registers it once the app is closed (`InstallFlow.cpp`). Until then the lists hold the old version.
  - **An upgrade of a packaged app for the machine may fail on a Windows before build 26100**, as a system winget does not support for it (`InstallFlow.cpp`). Where one id is installed in both scopes, winget's version list gives the higher version alone.
- **The probe refreshes nothing by lusid's own doing, and winget may.** The index's reading starts no `winget` and fetches nothing. Every `winget` that uses the source looks for a newer index first, where its copy and its last look for one are both older than `source.autoUpdateIntervalInMinutes`, 15 by default (`doc/Settings.md` of `microsoft/winget-cli` v1.30.320). So the answer is most often no older than that.
  - winget does not tell when it last fetched its index, and the probed state says that it cannot tell.
  - **winget has no refresh item**: winget refreshes its own copy.
  - **The probe installs and removes nothing.** What its `winget`s write is winget's own, and nothing a plan manages: its log, its copy of the index, and in its cache under the user's temporary directory the files it fetches of each package it lists or is asked about.
  - **It takes about half a second for each installed package whose newest version is another text than its installed one.** One machine had 11 such packages, and another 23.
- **The commands are one `winget upgrade` for each package**, in the change's order, each naming its package, its scope and its version:

  ```
  winget upgrade --id <id> --exact --source winget --scope <scope> --accept-source-agreements --disable-interactivity --version <version> --silent --accept-package-agreements
  ```

  - **Never `winget upgrade --all`**, and never a `winget upgrade` that names no package.
  - **winget takes the named version and no other** (`SelectSinglePackageVersionForInstallOrUpgrade` in `src/AppInstallerCLICore/Workflows/UpdateFlow.cpp` of `microsoft/winget-cli` v1.30.320, lines 347 to 366). So lusid reads nothing again before it, as [Homebrew's](#resourcebrew-upgrade) and [pacman's](#resourcepacman-upgrade) upgrades do: the hold is winget's own.
  - **Every package's command is started**, whether or not one before it failed: one package winget refuses does not keep the rest from their upgrades. Where any failed the run ends as failed, part done, and its message names each command that failed, which holds the package and the version.
  - **It names no package to remove**, and is given no `--uninstall-previous`. winget itself uninstalls the old version before it installs the new one where a package's manifest says so (`UpgradeBehavior: uninstallPrevious`, `InstallFlow.cpp`), and an install that then fails leaves that package gone. No reading gives which packages those are.
  - **It answers no prompt.** The words that keep winget and the installer from asking are on every command. What an installer does with `--silent` is the installer's, as for [a `winget` install](#resourcewinget).
  - **It accepts each package's license** for whoever runs it, as a `winget` install does.
  - **It restarts nothing.** An installer that has finished and wants a restart ends as a success in winget's exit code, so the run shows a success, and lusid does not read that a restart is needed. One that wants a restart before it can install ends as a failure of that package's command (`src/AppInstallerCLICore/Workflows/InstallFlow.cpp`).
- **Each package comes to the version the change named, or stays where it is**, but for the two above: a packaged app in use, and a package whose old version winget uninstalls first. Where the installed package has been upgraded since the change was read, to that version or past it, its command fails by winget's own words, with nothing installed: preview again. Where winget's source has gained a newer version since, the upgrade still installs the version the change named.
- **An apply held to a preview stops at a newer version, and names the package**, as [an `apt-upgrade` item's](#resourceapt-upgrade) does: [Approving an apply](./cli.md#approving-an-apply) says what each approval holds an upgrade to.
- **It takes no `on_change` yet.** No operation is for Windows, so a hook on the item is [a mistake at the hook](#systems). The checks a machine's owner would run after an update wait on an operation for Windows.
- **The run's record holds winget's version list from before the upgrade and the one from after**: see [The versions before and after](./cli.md#the-versions-before-and-after).
- **No lock holds a package of winget's**, so a locked machine would refuse the item by its name, as it would a `winget` install. A Windows entry names no [lock](./lusid-toml.md#lock), so no run meets that refusal.
- **Offline the item is a plan error**, as a `winget` item is.
- **Its entry in the managed set** has the key, the item's path, and `found` or `changed` as what lusid did first. Nothing undoes an upgrade, and the atom never reads as made: where the description stops naming the item, the entry is forgotten and every package stays at its version.
- **One apply of the item has run on a Windows machine**, a Windows 11 with winget v1.30.320, on 2026-12-27, in a standard user's session. It upgraded one portable package of the user's own, `MikeFarah.yq` from 4.54.3 to 4.55.1, the run's two version lists differed in that package alone, and a second apply changed nothing. No apply has upgraded a packaged app or a package with an installer, and none has run for the machine: what winget does with those is read in winget's source.
