# Resources reference

Every built-in `@resource/<id>` module and its parameters.

Param types use the [plan-syntax vocabulary](./plan-syntax.md#param-schema): `string`, `number`, `boolean`, `list`, `host-path`, `target-path`.

The catalog leads, and this page follows it. Each type declares its params as data beside its parser, a test holds the two together, and the MCP tool [`resource_types`](./cli.md#tools) returns that catalog. This page says the same in prose, with examples and with what each type does. Where the two differ, the catalog is right and this page is the bug. A test holds that each type's section here names every param and every `state` the catalog holds for it.

---

## Target paths

A `target-path` a resource takes is absolute and spelled one way: with no `.` or `..` part, no empty part, so no `//`, and no `/` at its end, but for `/` itself. `/etc/nginx/nginx.conf` passes. `/etc/nginx/../nginx/nginx.conf`, `/etc//nginx/nginx.conf` and `/etc/nginx/` are each an error at the path's place.

- One location then has one spelling in every plan, so the thing there has one [key](#keys).
- Another spelling is refused, never rewritten. Taking a `..` out by the text would name another file where the part before it is a symlink, and a `/` at the end asks that the path be a directory.
- The rule goes by the text alone. No symlink is followed, so two paths that pass may still reach one file.
- A `target-path` param a plan [declares](./plan-syntax.md#param-schema) is held to the same rule, typed or a string, so another spelling is an error at the value its caller wrote, even where no resource reads it as a path.

---

## Keys

Every atom has a key, which says what it is on the machine: its resource type, what names the thing there, and the aspect of the thing where one item makes several atoms. The key is the atom's identity. It is the same in two runs and on two machines, and in two plans wherever the item that declares the atom stands. A `command` atom is the one exception: nothing on the machine names it, so its key holds its item's path and moves with the item. Where an atom is declared is its [path](./plan-syntax.md#paths).

Written as one string, a key is its head, a `:`, then its name:

```
apt:curl
file:/etc/nftables.conf
file.mode:/etc/nftables.conf
systemd@user:syncthing.service
command:web/migrate
```

- The head starts with the resource type, as a plan names it after `@resource/`.
- `@user` follows the type for a thing that is the user's own, the user the run is as: a unit of that user's systemd instance, an app or a remote of that user's flatpak installation, a rootless container or compose project. With no `@user`, the thing is the machine's own.
- `.` and an aspect follow for an atom that holds one aspect of a thing, as a file's `mode`. With no aspect, the atom is the thing itself: that it is there, and what it holds.
- The name is everything after the first `:`, as the plan gives it.

The type and the aspect hold only the letters `a` to `z` and `-`, so the head ends at the first `:` and a key reads one way, whatever its name holds. Every key holds a `:`, which no `id` and no path can, so a key reads as neither.

| Resource | The keys of its atoms |
| --- | --- |
| `apt` | `apt:<package>`, one for each package. |
| `apt-repo` | `apt-repo:<name>`. |
| `aur` | `aur:<package>`, one for each package. |
| `command` | `command:<path>`, the item's path. Nothing on the machine names what a command does, so where it is declared names it. |
| `directory` | `directory:<path>`, then `directory.keep-only:<path>`, `directory.mode:<path>`, `directory.user:<path>` and `directory.group:<path>`, one for each of those fields the item sets. |
| `file` | `file:<path>`, then `file.mode:<path>`, `file.user:<path>` and `file.group:<path>`, one for each of those fields the item sets. |
| `flatpak` | `flatpak:<name>`, or `flatpak@user:<name>` with `user: true`. |
| `flatpak-remote` | `flatpak-remote:<name>`, or `flatpak-remote@user:<name>` with `user: true`. |
| `git` | `git:<path>`. |
| `group` | `group:<name>`. |
| `pacman` | `pacman:<package>`, one for each package. |
| `podman` | `podman@user:<name>`, or `podman:<name>` with `sudo: true`, which picks root's containers. |
| `podman-compose` | `podman-compose@user:<project>`, or `podman-compose:<project>` with `sudo: true`. |
| `secret` | A file's keys: `file:<path>` and `file.mode:<path>`, then `file.user:<path>` and `file.group:<path>` where the item sets them. |
| `systemd` | `systemd:<name>`, or `systemd@user:<name>` with `user: true`. The name is the unit's whole name, as `nginx.service`, so one unit has one key. |
| `user` | `user:<name>`. |

What a key leaves out:

- What the item asks of the thing: its `state`, its content, a package's being installed. Two items that ask different things of one file have one key.
- `sudo` on a file, a directory, a secret or a command, which is how the thing is reached. On a podman container or compose project `sudo` picks root's, another container of the same name, so it is in the key.

Two items whose atoms have one key manage one thing, and [must agree on it](#two-items-one-key).

A key goes by the plan's text and its type, so it does not tell that two keys are one thing in these cases:

- Two types that manage one thing: a `file` and a `directory` at one location, a `pacman` and an `aur` item for one package, an `apt-repo` and a `file` at its sources file.
- A name the machine reads two ways: a unit's alias, as `sshd.service` for `ssh.service` on Debian 13, and a package with its architecture, as `curl:amd64` for `curl`.
- A run as root, where the user's own containers are root's.
- Two locations that reach one file through a symlink.

### Two items, one key

Two items may declare one thing, in one plan file or in two. Their atoms of one key must agree, and are then [one atom](../concepts/plans.md#two-items-one-thing). Where they do not, the run ends as a key conflict that names the key and every item that declares it, before any resource is probed or changed:

```text
run failed (key-conflict): items that declare file:/etc/motd want different things for it: motd in plan.lusid, web/motd in plans/web.lusid
```

Two atoms agree when they ask the same of the thing and reach it the same way:

- **Every field the item sets is the same.** A field left out is its default, so `remote: "flathub"` agrees with no `remote`.
- **A list is compared as it is written**, in its order. `keep_only: ["a", "b"]` and `keep_only: ["b", "a"]` do not agree. Nor do two `append_users` or `append_groups` lists that name different accounts: the lists are not joined.
- **A source is compared by its name**, never by what it holds. Two files sourced from two host files do not agree, though the two hold the same bytes today, since they part once one is edited.
- **A source's name is its place in the project: the plan file's directory, then what the plan writes, spelled one way by its text**, each `.` dropped, and each `..` taken out with the part before it. So `./motd` and `./files/../motd` agree, and so does one host file that plan files in two directories each reach by a relative path. No symlink is followed, so two paths that reach one file through a symlink do not agree. A source outside the project is named by its absolute path.
- **`sudo` is compared too.** Two items that reach one file, one with `sudo: true` and one without, do not agree: `sudo` decides who a new file belongs to.
- **Each key is compared apart.** Two `file` items that agree on a file's content and not on its `mode` conflict on `file.mode:<path>` alone.

What the atoms of each type compare:

| Resource | Two atoms of one key agree when they have the same |
| --- | --- |
| `apt`, `aur`, `pacman` | Nothing more than the package, so they always agree. |
| `apt-repo` | `uris`, `suites`, `components`, `types`, `architectures`, `enabled`, `key_url` and `key_fingerprints`. |
| `command` | Every field. Two command atoms have one key only where two items have one path, a [duplicate id](../concepts/dependencies.md#causality-ids-must-be-unique). Where the two differ, the key conflict comes first and names that path twice. |
| `directory` | `directory:<path>`: `state`, and `source` where it has one. `directory.keep-only:<path>`: the list. `directory.mode:<path>`, `directory.user:<path>` and `directory.group:<path>`: the value. Each of them: `sudo`. |
| `file` | `file:<path>`: `state`, and `source` where it has one. `file.mode:<path>`, `file.user:<path>` and `file.group:<path>`: the value. Each of them: `sudo`. |
| `flatpak` | `state`, then `remote` where present and `delete_data` where absent. |
| `flatpak-remote` | `state`, and `url` where present. |
| `git` | `repo`, `version`, `update` and `force`. |
| `group` | `state`, then `gid`, `system` and `append_users` where present. |
| `podman` | `state`, then every field of a present container. |
| `podman-compose` | `state`, then `files`, `working_dir` and `env_file` where present, and what those files hold as the plan is read. |
| `secret` | As a `file`, with the secret's `name` where a file has its `source`. A secret and a `file` item at one path never agree on `file:<path>`. |
| `systemd` | `enabled` and `active`. |
| `user` | `state`, then every field of a present account, or `remove_home` where absent. |

Two items that agree are one atom: it is probed once, and applied once where it differs from the machine.

## Probes a preview cannot make yet

A [preview](./cli.md#preview) probes every atom before anything is applied. A probe may then need something that an earlier item of the plan is still to put on the machine: a `flatpak` item's probe runs `flatpak`, which an `apt` item of the same plan installs.

Such an atom is **unknown** in the preview's change set, where both of these hold:

- Its resource type says so, from what the probe met: a program the probe starts is not on the machine, or for `podman-compose`, is too old. The table below has each type.
- Something the atom [requires](../concepts/dependencies.md) is still to be applied: an atom it requires would change or is unknown itself, or requires one that is, however far back.

So give the item its order: an item whose probe runs a program that another item installs `requires` that item.

- An atom whose probe can answer is never unknown. Its change is predicted from what is on the machine now, and marked `follows_a_change`.
- Where nothing the atom requires is still to be applied, nothing in the plan can put the missing thing there. The probe has failed, and the preview fails as an apply does.
- A probe that fails any other way has failed, whatever its atom requires. A program that started and then failed is never read for why: its message is never read, and its exit is an answer only where the table below says so.
- Under `sudo: true` the program that starts is `sudo`, which exits 1 where it refused and where the program it was to run is not there, and 1 is a program's own exit too. So a probe that reads its answer from an exit asks through `sh`: `sudo -n sh -c <script> <program> <arguments>`. The script looks for the program, runs it, and exits with a code of its own for each ending, none of them 1. The probe then answers only where the program ran:
  - A `sudo` that ran nothing has failed the probe, whatever the reason: it asked for a password, its policy said no, or it may not run `sh`. Its message is in the error and is never read.
  - A program that is not there, as the user `sudo` runs it as finds it, is a program that is not on the machine: the atom is unknown or its probe has failed, as above.
  - So `sudo` must grant the user `sh`, and not the program alone.
- An apply probes an atom once what it requires has been applied, so no atom is unknown in an apply.

What each type's probe does where what it rests on is not there:

| Resource | Its probe | Its atom can be unknown where |
| --- | --- | --- |
| `apt` | Runs `dpkg-query`. A package that is not installed is an answer. | `dpkg-query` is not on the machine. |
| `apt-repo` | Reads the sources file and the key file. A file that is not there is an answer. | Never. |
| `aur`, `pacman` | Runs `pacman`. A package that is not installed is an answer. | `pacman` is not on the machine. |
| `command` | Runs `is_installed`. A non-zero exit is an answer: not installed. Under `sudo: true` it runs under `sudo`, and a `sudo` that ran nothing fails the probe. | The program `is_installed` names is not on the machine, or `sudo` under `sudo: true`. |
| `directory`, `file`, `secret` | Reads the file system. A path that is not there is an answer, for the thing and for its mode and its owners. Under `sudo: true` each read runs under `sudo`. | Under `sudo: true`, `sudo` is not on the machine. Otherwise never. |
| `flatpak` | Runs `flatpak`. An application that is not installed is an answer. | `flatpak` is not on the machine. |
| `flatpak-remote` | Runs `flatpak`. An installation that is not set up is an answer: the remote is absent. | `flatpak` is not on the machine. |
| `git` | Where the checkout's directory is not there, answers absent and runs nothing. Otherwise runs `git`. | The directory is there, and `git` is not on the machine. |
| `group` | Asks the C library for the group, and starts no program. A group that is not there is an answer. A lookup that failed is not, and fails the probe. The C library reports a failure only of the last service `nsswitch.conf` lists for the database: where an earlier one fails and the last says no such group, the answer is still absent. | Never. |
| `podman`, `podman-compose` | For a project, first runs `podman --version`, and fails the probe where podman is older than 4.7.0, as [the marker's commands](#resourcepodman-compose) say. Runs `podman container exists`, or `podman secret exists` for a project's marker, and inspects what is there. For a project with no marker secret it runs `podman network exists` too, for the marker network an earlier lusid made. For a project that is there and wanted up, it then reads the project's compose files and its env file, and a file it cannot read fails the probe, by name. An exit of 1 is an answer: absent. Any other failure of `podman` fails the probe. Under `sudo: true` it runs under `sudo`, and a `sudo` that ran nothing fails the probe. | `podman` is not on the machine, or `sudo` under `sudo: true`. For a project, also where podman is older than 4.7.0, since an earlier item may install a newer one. |
| `systemd` | Runs `systemctl`. A unit that is not there is an answer: disabled and inactive. | `systemctl` is not on the machine. |
| `user` | Asks the C library for the account and its primary group, and runs `id` for an account that is there. An account that is not there is an answer. A lookup that failed is not, as for `group`. | `id` is not on the machine. |

---

## Offline

A machine is **offline** where it is not booted: a root, a directory that holds a root file system. The worker is told so, by `lusid-apply --offline`, and detects nothing. `lusid preview` and `lusid apply` pass the flag where they run inside a root, under [`--root`](./cli.md#--root-dir), and nowhere else.

Each resource type says what an atom of it does offline, from the atom alone:

| Resource | Offline |
| --- | --- |
| `apt`, `apt-repo`, `command`, `directory`, `file`, `git`, `group`, `user` | Applies as on a live machine. |
| `systemd` | Applies in part: `enabled` is read from the unit files and set on them, and `active` is neither read nor changed, since nothing can start. A unit wanted `active` is shown as left not started. A unit with `user: true` is a plan error. See [A unit offline](#a-unit-offline). |
| `aur`, `flatpak`, `flatpak-remote`, `pacman`, `podman`, `podman-compose` | A plan error. |
| `secret` | A plan error, for the file that holds the secret. A secret is decrypted with the machine's own key, which a root has none of, and its plaintext would be in every machine made from the root. The file's mode and owners answer as a `file`'s do. |

- The plan error ends the run before any probe, an apply and a preview alike. Its message names each such item by its path and its plan file, with the key of the atom.
- Only an atom the run covers is asked. An item that a [selection](./cli.md#selecting-a-part-of-a-plan) leaves out raises nothing, so a plan that holds such an item is applied offline as the part that names the rest.
- An `on_change` operation answers too: see the [operations reference](./operations.md#offline).
- Offline, every command the worker starts has `SYSTEMD_OFFLINE=1` and `SYSTEMD_IN_CHROOT=1` in its environment, and none runs under `sudo`: an item's `sudo: true` changes nothing there, since the worker is root in the root.
- A plan is not told whether its machine is booted: `system` holds no such fact, and one plan reads to one tree either way.

---

## `@resource/apt`

Install Debian/Ubuntu packages.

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
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `package` | string | one-of | A single package name. |
| `packages` | list of string | one-of | Multiple packages - expands to one atom per package. |

Same-epoch atoms merge into a single `apt-get install ...` invocation.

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

## `@resource/aur`

Install Arch User Repository packages (requires an AUR helper on the target).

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
| `sudo` | boolean | optional | Default `false`. `true` runs `is_installed`, `install` and `uninstall` under `sudo -n`, each through `sh`. For `is_installed` see [Probes a preview cannot make yet](#probes-a-preview-cannot-make-yet): a name the shell has built in, such as `test`, is then the shell's. |

An item with no `is_installed`, or a blank one, is refused as a plan error at the item, before anything is probed: lusid knows whether the thing is installed only by that command, and runs neither `install` nor `uninstall` on a guess. For an `install` that runs on every apply, say so with `is_installed: "false"`, and for an `uninstall` that does, with `is_installed: "true"`. Such an item changes on every apply, so a preview of its plan never answers that nothing would change.

`is_installed` is the item's probe, so lusid runs it whenever it probes the item: in an apply, and in a preview, which changes nothing else. Write one that only reads.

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
| `"linked"` | `source` (host-path, required), `path` (target-path, required), `sudo` (optional bool, default `false`). No `mode`/`user`/`group`. |
| `"absent"` | `path` (target-path, required), `sudo` (optional bool, default `false`). |

`sudo: true` runs the create/copy/symlink/remove and any follow-up chmod/chown
under `sudo -n` so an apply on this machine (which runs as the calling user)
can land target paths under `/etc/`, `/var/`, etc. Requires passwordless sudo.
The state probes run under `sudo -n` too, so a path under a parent you cannot
read (e.g. `/root/`) is still observed.

A `sourced` directory whose item names no `user` and no `group` is owned by the user the worker runs as, with all it holds, whoever owns the source: see [The user is read, not acted as](./system.md#the-user-is-read-not-acted-as). Under `sudo: true` it is root's.

With no `mode`, a file of the copy has the permission bits of its source as your machine holds it, less those the worker's umask takes away. On this machine a directory of the copy, `path` among them, has its source directory's bits the same way. In a dev VM, over SSH and inside a root it does not: a directory's mode is not staged, so each directory of the copy has the mode the umask on that machine gives. A `mode` is the mode of `path` itself, and of nothing inside it.

`keep_only` holds a `present` directory to the entries it names. Every other
entry is removed: a file, a symlink (never what it points at) or a whole
directory tree, a name starting with `.` included.

- An empty list empties the directory. With the field left out, no entry is
  touched.
- It makes no entry. A name the directory lacks is another resource's to
  write, before or after: a named entry is never removed.
- Each name is one path component. An empty name, `.`, `..` and a name with a
  `/` or a NUL byte in it are refused when the plan loads, before anything is
  applied.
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
| `"linked"` | `source` (host-path, required, must be a regular file), `path`, `sudo` (optional bool, default `false`). No `mode`/`user`/`group`. |
| `"absent"` | `path` (target-path, required), `sudo` (optional bool, default `false`). |

`sudo: true` semantics match `@resource/directory`: writes via stage-and-`sudo install`, at the item's `mode` and with none at `0644`, symlinks via stage-temp-then-atomic-`mv`, removes via `sudo rm -f`. Probes run under `sudo -n` too.

What a `sourced` file is where its item leaves a field out:

- **No `user` and no `group`.** The file's owner and group are those of any file the worker makes there, whoever owns the source: the user the worker runs as, and that user's group unless the directory gives its own. That is root over SSH, though the SSH user staged the project. See [The user is read, not acted as](./system.md#the-user-is-read-not-acted-as). Under `sudo: true` it is root's.
- **No `mode`.** The file has the permission bits of `source` as your machine holds it, by every way in: a source that is `0640` there is `0640` on the machine. The set-user-ID, set-group-ID and sticky bits are never copied. Under `sudo: true` the mode is `0644`, whatever the source's. Name a `mode` where the file's mode matters: a checkout's modes follow the umask it was made under.
- A write replaces the file, so one that was there before keeps neither its owner nor its mode.

What a `mode`, a `user` and a `group` are to a write:

- **The file is written at its `mode`.** A write of a `sourced` or a `present` file, new or edited, puts the file at `path` at the item's `mode`: not at its source's mode, not at `0644` under `sudo: true`, and not at one the umask gives. With no `sudo` the file is never at another mode. Under `sudo: true` it is `install` that writes: the one of GNU coreutils 9.7 was watched to keep the file its owner's alone, `0600`, while its bytes go in, and to set the `mode` after. So a file declared `0o600` is at no moment readable by anyone else, and a run that stops after the write leaves it at `0o600`.
- **The file is written as its `user` and `group`'s.** A write gives the file the `user` and the `group` its item names. With no `sudo` the worker gives its sibling temp file them, then the `mode`, and renames it, so where it may give them the file at `path` is never another's. Under `sudo: true` `install` is handed `-o` and `-g`: the one of GNU coreutils 9.7 was watched to make the file root's at `0600` while its bytes go in, and to give it the owner and the `mode` after. So an edit to a file whose item names an owner leaves it that owner's once written, and no one else may read it before. A worker that is not root may give a file a group it is in and no other user, so it gives what it may, and a write under `sudo: true` hands `install` only a name that names someone on the machine, since `install` refuses any other and writes nothing. What a write does not give, it leaves as "No `user` and no `group`" says: the atoms of the `user` and the `group` run one layer later and fail there, saying why, as they would with no write.
- **Each is still an atom of its own**, `file.mode:<path>`, `file.user:<path>` and `file.group:<path>`. After a write each finds nothing to do. Each changes its aspect where the bytes are as wanted and that aspect is not.
- **Whichever item names it.** Where two items declare one file and one of them names a `mode`, a `user` or a `group`, the file's one write is so.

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
| `version` | string | optional | Branch / tag / SHA to check out. |
| `update` | boolean | optional | Default `true`. Pulls a checkout that is on a branch on every apply, fast-forward only, and fetches before a checkout of `version`. |
| `force` | boolean | optional | Default `false`. `true` goes on where the working tree has local changes, and a checkout of `version` then discards them. A pull stays fast-forward only. |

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

---

## `@resource/pacman`

Install Arch Linux packages.

```yaml
- module: "@resource/pacman"
  id: "desktop"
  params:
    packages: ["xorg-server", "xfce4"]
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `package` | string | one-of | A single package name. |
| `packages` | list of string | one-of | Multiple packages. |

Same-epoch atoms merge into a single `pacman -S ...` invocation.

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

For compose projects, use the separate [`@resource/podman-compose`](#resourcepodman-compose) resource.

---

## `@resource/podman-compose`

Manage a podman-compose project.

```yaml
- module: "@resource/podman-compose"
  id: "my-app"
  params:
    state: "present"
    project: "my_app"
    files:
      - "./compose.yaml"
      - "./compose.override.yaml"
    working_dir: "./services"
    env_file: "./.env"
    sudo: false
```

Lusid invokes `podman-compose -p <project> -f <files...> up -d` to bring the project up, and tears it down with raw `podman` calls filtered on the `com.docker.compose.project=<project>` label so the compose files are not needed at teardown time.

| State | Fields |
| --- | --- |
| `"present"` | `project` (required), `files` (list of host-path, required, ≥1), `working_dir` (host-path, optional; defaults to the parent directory of the first file), `env_file` (host-path, optional), `sudo` (bool, optional). |
| `"absent"` | `project` (required), `sudo` (bool, optional). |

**Project name** must match `^[a-z0-9][a-z0-9_-]{0,62}$`. Uppercase letters, leading hyphens, and other special characters are rejected at parse-time with a span pointing at the offending value.

**Drift detection**: lusid keeps a marker beside the project, a podman secret named `lusid-compose-marker-<project>`. Its data is a SHA-256 computed from the project name, the byte contents of every compose file (in declared order), the byte contents of the env file (if any), the `sudo` flag, and a `v1` wire-version prefix. Editing any of those inputs changes the hash and triggers a `down`-then-`up` cycle on the next apply. The hash is bytes-exact: whitespace-only edits to a compose file also count as drift. The name `lusid-compose-marker-<project>` is reserved, for a secret and for a network: declare neither under it. No container is given the secret.

**An up that made every container**: `podman-compose up -d` exiting 0 does not say the project is up. `podman-compose` 1.3.0 exits 0 where podman could not make a service's container, as for an image that is not there or a port podman refuses. It exits 0 too where podman made the container and could not start it, as for a host port another program holds or a command the image lacks. So once the up has exited 0, lusid asks podman which services have a container that started, running or not, with `podman ps -a --filter label=com.docker.compose.project=<project>` and the label `com.docker.compose.service` that `podman-compose` gives each container. Nothing `podman-compose` printed is read.

- **Which services are looked for**: each one a compose file names under `services`, in any of the `files`. One that any of the files gives `profiles`, `extends`, `scale` or `deploy.replicas` is not looked for, since an up may rightly make it no container: `podman-compose` 1.3.0 was seen to make none for a profile that is not on and for `deploy.replicas: 0`, and to exit 0. A service that only another file brings in, through a top-level `include`, is not looked for either. So a service of those kinds with no container is not found.
- **A service with no container fails the up**, with an error that says so and names the `podman ps` command that lists what the project has. No marker is installed, so the next apply runs the up again. A `podman ps` that itself fails there fails the up too, with an error that names it.
- **What the look reads of a container's state**: whether podman lists the container as `created` or `initialized`, and nothing more. Such a container did not start: podman holds it as made, or as made ready, and not as one that runs or has ended. Most never ran. By podman's source at `v5.4.2` (`cleanupRuntime` and `prepareToStart` in `libpod/container_internal.go`), one that ran and whose later start failed can be `created` again, and it is down either way. A service whose every container is in one of those states fails the up as a service with no container does, with the same error. `podman-compose` 1.3.0 on podman 5.4.2 was seen to leave such a container `created` and exit 0, and a second `up -d` was seen to start it once the port was free. A container in any other state is taken as up: one that is running, and one that started and ended, whatever it exited with. A one-shot service ends too, and the look runs right after the up, so how long a program ran says nothing. A container that ran before the machine started again was seen as `exited`, so a restart of the machine alone makes no service fail the look.
- **The probe looks too**, where the marker is the plan's. A project that lacks a container of a service, or holds none of it but one that did not start, is found as a change, and the apply runs `podman-compose up -d` again. lusid brings nothing down first, and removes no container. `podman-compose` 1.3.0 was seen to start a container of the project that was running again as it does so, the same container. That holds for a container removed by hand, and for one that ran to its end and was pruned: the up then runs that service again.
- **A compose file lusid cannot read this way** fails the probe, whatever marker the project holds, so nothing is brought down for it, and fails a handler's up before it runs: one that is not YAML as lusid reads it, or whose `services` is no mapping of services, or that names a service with a character other than letters, digits, `.`, `_` and `-`. The error names the file and the line, and holds nothing of the file. A service named twice in one file is read with the later one winning, as `podman-compose` 1.3.0 was seen to read it. A file that writes `services` twice, or one of those four keys twice in a service, is refused.
- A project whose files name no service to look for is asked nothing.

**A marker an earlier lusid made** is a network of that name, with the hash as a label. lusid makes no such network, and does not read the label. A project whose only marker is such a network is found as a change: it is brought down and up again, once, which removes the network and leaves the marker as a secret. A project that is wanted gone is brought down, and the network goes with it.

**The marker's commands**: each is one the machine's podman takes, with no flag but those its `--help` lists on podman 5.4.2, the one version they were run on. They need podman 4.7.0 or later: by podman's `RELEASE_NOTES.md` at the tag `v5.4.2`, `podman secret exists` is new in 4.5.0, and `podman secret create --replace`, `podman secret inspect --showsecret` and `podman secret rm --ignore` are each new in 4.7.0. Debian 12 ships podman 4.3.1, so a compose project cannot be managed there, and lusid keeps no marker another way.

- The probe runs `podman secret exists`, then `podman secret inspect --showsecret --format '{{.SecretData}}'` for a marker that is there, and `podman ps -a` as above where that marker is the plan's.
- The install runs once `podman-compose up -d` has succeeded and each service that is looked for has a container that started: `podman network exists` and a `podman network rm --force` of a marker network that is there, then `podman secret create --replace lusid-compose-marker-<project> -`, which reads the hash on its stdin. So the hash is a word of no command, and a marker the install meets, as one another run made since the probe, ends with the new hash.
- The removal, before a `down`, is `podman secret rm --ignore`, then the two network commands: podman's manual gives `podman network rm` no flag that passes over a network that is not there, so lusid asks first. A marker that is not there is no failure.
- Under `sudo: true` each runs as root, through `sudo -n`.

**The version the probe asks for**:

- Before it asks for the marker, the probe of a project, wanted up or gone, runs `podman --version`, as root under `sudo: true`, and reads the version from the line it prints, `podman version 5.4.2`. A podman older than 4.7.0 fails the probe, with an error that names the version found and 4.7.0, so a preview refuses too and the apply changes nothing of the project. What a build adds after the three numbers, as `4.9.4-rhel` or `5.4.2-dev`, is not read, so a pre-release of 4.7.0 is taken as 4.7.0. A line lusid cannot read, or a `podman --version` that fails, fails the probe with what podman printed.
- Where an earlier item that the project requires is still to be applied, a preview finds the project unknown in place of failing, as for a podman that is not there yet: that item may install a newer podman. The apply probes the project once that item is applied, and fails there if podman is still older.
- A handler's `@operation/podman-compose` asks nothing of this version: it runs no marker command. Its `pull` asks for a version of its own, 5.0.0, as [the operation](./operations.md#operationpodman-compose) says under "A pull that fetched every image".

**What a run writes of the files**: the marker stays on the machine. It has no key, so whoever holds it and the compose files can hash each guess at a short secret in the env file and compare.

- A run works the hash out from the files, compares it with the marker on the machine, and writes only whether the two are the same. Its stream, its record, a change set and a result of an MCP tool hold nothing of the marker.
- A change holds a hash of the compose files, without the env file, and the env file's length. So an apply held to a change set stops where a compose file has changed since the preview, or the env file's length has. It does not stop where the env file changed to other bytes of the same length: it brings the project up from the env file as it is then.
- An env file that changed is still found, whatever its length: the next run reads it from the marker.
- What `podman-compose` itself prints during an apply is on no stream and in no record: some versions print the values they read from the env file. The run says of the operation that its output is withheld, and an up or a pull whose `podman-compose` fails names the `podman-compose` command to run by hand on the machine to read why ([the secrets guide](../guides/secrets.md#where-plaintext-lives)).
- On the machine, the marker is read by whoever can read that podman's secrets, which is whoever can read the project's containers: the user for the user's own podman, and root under `sudo: true`. podman keeps a secret of its default `file` driver in a file of mode `0600` under its storage root, which is of mode `0700`: `/var/lib/containers/storage` for root, as read on Debian 13 with podman 5.4.2. A machine whose `containers.conf` names another secret driver, or whose `storage.conf` names another storage root, keeps the marker where that says. The marker reaches podman on a stdin, so no command in the machine's list of processes holds it.
- That is of the marker alone. `podman-compose` hands podman each variable of a service as a word, `-e KEY=VALUE`, so a value of the env file that a service is given is in the machine's list of processes while its `podman` command runs, for every user to read.
- A marker network that an earlier lusid made is another matter: under `sudo: true` its label is in a file under `/etc/containers/networks` that every user of the machine can read. It stays until a run brings its project up or down, so apply once after an upgrade.

**Volume preservation**: `state: "absent"` removes containers and networks bearing the project label, but **named volumes are preserved** (matches `podman-compose down` default; avoids data loss on a typo). Wipe them manually with `podman volume rm <name>` if intended.

**Sudo / rootless vs rootful**: `sudo: true` selects the rootful podman runtime - entirely separate from the rootless one. Switching the flag on an already-up project busts the hash (the flag is part of the hash inputs) so the next apply re-creates the project under the new runtime.

**Recovery from a half-up failure**: if `compose up` fails partway through, or exits 0 and leaves a service with no container or with one that did not start, the marker is not installed (lusid creates it only after an up that started every container it looks for). The next apply sees no marker and re-runs up; `podman-compose up -d` is mostly idempotent on a healthy project. If you need to force a clean rebuild, briefly flip to `state: "absent"`, re-apply, then flip back.

**`podman-compose` is a runtime dependency**: the operator's machine must have it installed. Applies that target this resource fail at exec time if it is missing.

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
| `sudo` | boolean | optional | Default `false`. `true` reads and writes the file under `sudo -n`, as for [`@resource/file`](#resourcefile). |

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

Manage a Unix user.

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

`append_groups` is append-only: missing groups are added, existing memberships are left alone, and groups not listed here are **not** removed.

The plan does not set passwords. Combine with `@resource/command` shelling out to `chpasswd` for that - see the [arch-desktop example](../../examples/arch-desktop/).
