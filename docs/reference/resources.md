# Resources reference

Every built-in `@resource/<id>` module and its parameters.

Param types use the [plan-syntax vocabulary](./plan-syntax.md#param-schema): `string`, `number`, `boolean`, `list`, `host-path`, `target-path`.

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
| `is_installed` | string | optional | Shell command; non-zero exit means "not installed, run `install`". |
| `uninstall` | string | when `status = "uninstall"` | Shell command to run when installed. |

Without `is_installed`, the `install` command runs on every apply - use it only for genuinely idempotent operations.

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
under `sudo -n` so a `local apply` (which runs as the calling user) can land
target paths under `/etc/`, `/var/`, etc. Requires passwordless sudo. The state
probes run under `sudo -n` too, so a path under a parent you cannot read
(e.g. `/root/`) is still observed.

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

`sudo: true` semantics match `@resource/directory`: writes via stage-and-`sudo
install` (mode pinned to `0644` by the install; any explicit `mode:` then
applies through a follow-up `chmod`), symlinks via stage-temp-then-atomic-`mv`,
removes via `sudo rm -f`. Probes run under `sudo -n` too.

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
| `update` | boolean | optional | Pull on re-apply when the working tree exists. |
| `force` | boolean | optional | Allow destructive updates (overwrites local changes). |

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

**Drift detection**: lusid creates a small marker network named `lusid-compose-marker-<project>` alongside the project, carrying a `lusid.compose_config_hash=<sha256>` label computed from the project name, the byte contents of every compose file (in declared order), the byte contents of the env file (if any), the `sudo` flag, and a `v1` wire-version prefix. Editing any of those inputs changes the hash and triggers a `down`-then-`up` cycle on the next apply. The hash is bytes-exact: whitespace-only edits to a compose file also count as drift. The marker network name `lusid-compose-marker-<project>` is reserved; do not declare a compose network under that name.

**Volume preservation**: `state: "absent"` removes containers and networks bearing the project label, but **named volumes are preserved** (matches `podman-compose down` default; avoids data loss on a typo). Wipe them manually with `podman volume rm <name>` if intended.

**Sudo / rootless vs rootful**: `sudo: true` selects the rootful podman runtime - entirely separate from the rootless one. Switching the flag on an already-up project busts the hash (the flag is part of the hash inputs) so the next apply re-creates the project under the new runtime.

**Recovery from a half-up failure**: if `compose up` fails partway through, the marker is not installed (lusid creates it only after a successful up). The next apply sees no marker and re-runs up; `podman-compose up -d` is mostly idempotent on a healthy project. If you need to force a clean rebuild, briefly flip to `state: "absent"`, re-apply, then flip back.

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
| `mode` | number | optional | Default `0o600`. |
| `user` | string | optional | Target file owner. |
| `group` | string | optional | Target file group. |

See the [secrets guide](../guides/secrets.md) for the full flow.

---

## `@resource/systemd`

Enable / start / stop a systemd unit.

```yaml
- module: "@resource/systemd"
  id: "nginx"
  params:
    name: "nginx"
    enabled: true
    active: true
    user: false         # optional; --user if true
```

| Field | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | yes | Unit name (`.service` may be omitted). |
| `enabled` | boolean | optional | Default `true`. `true` enables on boot; `false` disables. |
| `active` | boolean | optional | Default `true`. `true` starts now; `false` stops. |
| `user` | boolean | optional | Default `false`. `true` operates on `systemctl --user`. |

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
