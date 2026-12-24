# Plan syntax

Plans are written in [Rimu](https://rimu.dev), a small expression-oriented language. This page covers the shape lusid expects a plan to have; for the full Rimu language, see [rimu.dev](https://rimu.dev).

## Top-level shape

```yaml
name: "my-plan"
version: "0.1.0"

params:
  greeting:
    type: "string"

setup: (params, system) =>
  - module: "@resource/file"
    id: "hello"
    params:
      state: "sourced"
      source: "./hello.txt"
      path: "/etc/hello.txt"
```

A plan is a single Rimu object. Its top-level keys:

| Key | Type | Required | What |
| --- | --- | --- | --- |
| `name` | string | optional | Identifying name. |
| `version` | string | optional | Version, like a Cargo manifest. |
| `params` | object or list (schema) | optional | Schema for params the plan accepts. See [param schema](#param-schema). |
| `setup` | function `(params, system) => [items]` | yes | Returns the list of plan items. |
| `forget` | list of keys | optional | Things the machine keeps and lusid stops tracking. See [keys to forget](#keys-to-forget). |

Any other key is an error that names it and points at its value, in the root plan and in each plan it calls, so `forgot:` written for `forget:` stops the plan instead of forgetting nothing.

## Plan items

Each item in `setup`'s output list is an object:

```yaml
- module: "@resource/apt"      # or "@operation/..." (inside on_change) or "./nested.lusid"
  id: "install-nginx"          # required; identifier other items can `requires:` against
  params:                      # optional; required if the module expects them
    package: "nginx"
  requires:                    # optional; what this depends on: an item's id, or an atom's key
    - "configure-firewall"
  required_by:                 # optional; inverse of requires
    - "start-nginx"
  on_change:                   # optional; only on @resource/* items
    - module: "@operation/systemd"
      params: { name: "nginx.service", action: "reload" }
```

| Field | Where it's allowed |
| --- | --- |
| `module` | every item |
| `id` | every item except those inside `on_change`, and required on each |
| `params` | every item, if the module accepts them. An item of a resource type that requires no param, as [`@resource/apt-upgrade`](./resources.md#resourceapt-upgrade), [`@resource/apt-refresh`](./resources.md#resourceapt-refresh), [`@resource/brew-refresh`](./resources.md#resourcebrew-refresh), [`@resource/brew-upgrade`](./resources.md#resourcebrew-upgrade), [`@resource/pacman-upgrade`](./resources.md#resourcepacman-upgrade) and [`@resource/winget-upgrade`](./resources.md#resourcewinget-upgrade), may leave it out. |
| `requires` | every item except those inside `on_change` |
| `required_by` | every item except those inside `on_change` |
| `on_change` | only on `@resource/*` items |

An item with no `id` is an error that names the plan file and the item's place, a call of a nested plan included. An item of a nested plan names the nested plan's file. An `id` is unique among the items of one plan file, in one call of it, as the [dependencies](../concepts/dependencies.md#causality-ids-must-be-unique) page says.

Any other field is an error that names it and points at its value, so `require:` written for `requires:` stops the plan instead of ordering nothing. The same holds inside `on_change`, where `id`, `requires` and `required_by` each have an error of their own.

### What an `id` may hold

An `id` is one or more of the letters `a` to `z`, digits and `-`, and it starts with a letter or a digit: `nginx-conf`, `state-dir`, `named-alice`, `2nd-disk`. So no two ids differ by case alone, or by a `_` where the other has a `-`.

Any other `id` is an error at the `id`'s place: an empty one, one that starts with `-`, and one that holds a capital, a `_`, a space, a `.`, a `/`, a `:` or any other character. Where a character is refused, the error names it: `Web` is refused at its `W`, and `state_dir` at its `_`. An entry of `required_by` names an `id`, so it is held to the same rule, at its own place. So is an entry of `requires` that names one.

### What `requires` may name

An entry of `requires` is an `id` or a [key](./resources.md#keys), and its text says which:

| The entry | Is read as | And names |
| --- | --- | --- |
| holds a `:`, as `apt:nginx` or `file.mode:/etc/motd` | a key | the atom of that key, wherever in the tree it is declared |
| holds no `:`, as `install-nginx` | an `id` | the item of that `id` in the same plan file, in the same call of it |

```yaml
# web.lusid, which the root plan calls
- module: "@resource/apt"
  id: "install-nginx"
  params: { package: "nginx" }

# The root plan. No item here installs nginx, so the entry names the package by its key.
- module: "@resource/file"
  id: "site"
  params: { path: "/etc/nginx/conf.d/site.conf", source: "./site.conf", state: "sourced" }
  requires: ["apt:nginx"]
```

- A written key always holds a `:`, and no `id` can, so an entry reads one way and needs no mark.
- An entry with a `:` that is no key, as `Apt:nginx`, is an error at the entry's place that says why. So is an entry with no `:` that is no `id`, as `web/install-nginx`: a [path](#paths) names nothing in `requires`.
- A key names one atom. An item that makes several atoms has a key for each, as a file with a `mode` has `file:/etc/motd` for its content and `file.mode:/etc/motd` for its mode.
- A `command` atom's key holds its item's path, as `command:web/migrate`.
- A key that no atom of the plan has, and an `id` that no item beside this one has, end the run as a [dependency error](../concepts/dependencies.md#an-entry-that-names-nothing) that names the entry and the item that holds it.
- `required_by` takes an `id` alone.

### Paths

Every atom has a path, which says where it is declared: the ids of the plan calls above it, from the root plan down, then the `id` of its item. Written as one string, a path is those ids joined by `/`.

```yaml
# The root plan.
- module: "./web.lusid"
  id: "web"

# web.lusid
- module: "@resource/file"
  id: "conf"
  params: { state: "present", path: "/etc/nginx/nginx.conf", mode: 0o644 }
```

- The file's two atoms, its content and its mode, both have the path `web/conf`: the atoms of one item share its path. What tells them apart is each one's [key](./resources.md#keys), `file:/etc/nginx/nginx.conf` and `file.mode:/etc/nginx/nginx.conf`.
- The call has a path too, `web`.
- An item of the root plan has its `id` alone as its path.
- No `id` holds a `/`, so a written path reads one way.
- A path holds no position. Dropping an item by a condition, or adding one, changes the path of no other atom, and two runs of one plan give every atom the same path.

## Keys to forget

lusid keeps a [managed set](./lusid-toml.md#set) on each machine: what it made there, changed or found. When a plan stops naming a thing lusid made, an apply [removes it, leaves it or keeps it waiting](./cli.md#what-the-description-stopped-naming), by its type. `forget` is how a plan says of one thing: leave it on the machine as it is, and track it no longer.

```yaml
name: "web"
version: "0.1.0"

forget:
  - "file:/etc/nginx/conf.d/old.conf"
  - "user:deploy"

setup: (params, system) =>
  - module: "@resource/apt"
    id: "nginx"
    params:
      package: "nginx"
```

- **An entry is a key**, as a `[set]` line of a run and the refusal below write it: a resource type, a `:` and a name. An entry that is no key is a plan error at the entry, and so is a `forget` that is no list.
- **An apply drops each such key from the set, and does nothing to the thing.** Nothing is read of it on the machine, no operation runs, and nobody is asked. It holds whatever lusid did first to the thing and whatever its type's undo would do: a file lusid made is not removed. A preview lists what an apply would drop, and writes nothing. The run says each in a `[set]` line of its own, and one that another set of the machine still holds in that set's line, with its name.
- **A key the set does not hold is nothing to do, and nothing is said.** So an entry can stay in the plan after the apply that dropped it, and a plan that several machines share can name a key only some of them hold.
- **A key that an item of the plan declares is a plan error**, at the entry: a plan that names a thing keeps it. Drop the item, or the entry. This holds across plan files: a key one file names to forget and another declares is refused too.
- **Any plan file may hold a `forget`**, the root plan and each plan it calls. The keys of every file that is read count, for the whole run. A plan that is no longer called is not read, so its `forget` says nothing: move the entry to a plan that is.
- **It is read with the plan file, before `setup` is called.** So an entry may be built from the stdlib, as a string is anywhere in a plan, and cannot read `params` or `system`. Write the key as the run printed it.
- **A run of a part** (`--select`) drops only the keys the set recorded under its selection, as it reads no other entry of the set. A run of the whole plan drops the rest.
- **A key the set does not hold is not checked against anything**, so a mistyped entry does nothing: the thing it was meant for goes by its type, and a made file is removed. Read the preview before the apply: the thing must stand in the `[set]` line of what the plan names to forget, and in no `[would remove]` line.
- **It is the second road out of [a refused run](./cli.md#what-the-description-stopped-naming).** A run whose plan names none of the things its set records as made by lusid is refused. A made thing whose key the plan names to forget is not counted, as a thing dropped or as a thing kept: a plan that names each of them to forget goes on, and one that names some is held against the rest.
- **The first road is the word in the item**: keep the item and have it say that the thing is to be gone, and lusid removes the thing. The word is `state: "absent"` for a `file`, a `directory`, a `user`, a `group`, an `apt`, a `pacman`, an `aur`, a `brew` and a `winget` package, an `apt-repo`, a `defaults` key, a `registry` value, a `scheduled-task`, a `windows-service`, a `flatpak`, a `flatpak-remote` and a `podman` container, `enabled: false` and `active: false` for a `systemd` unit, `loaded: false` for a `launchd` job, and `status: "uninstall"` for a `command`. It is also how a thing lusid only found is taken off the machine: dropping its item forgets it and leaves it.
- **To have lusid manage the thing again**, drop the entry and add the item. Where the thing is still there, lusid then finds it as wanted, or changes it, and does not read it as made.

## Module forms

| Prefix | Resolution |
| --- | --- |
| `@resource/<id>` | Built-in resource. See [resources reference](./resources.md). |
| `@operation/<id>` | Built-in operation. Only valid inside `on_change`. See [operations](../concepts/operations.md). |
| `./path.lusid` (or any other string) | Treated as a path relative to the current plan file. Loaded and planned recursively as a nested plan. |

A nested plan's path is resolved by its text alone: each `.` is dropped, and each `..` is taken out with the part before it. So `./../shared/tools.lusid`, written in `plans/web.lusid`, is the project's `shared/tools.lusid`, and that is the file's name: what an error and the tree call it, on every machine.

- **A plan file lies in the project**, the directory that holds `lusid.toml`. A `module` that leads outside it is an error at the `module`, and so is one that names the project's own directory. A `module` that leaves the project and comes back, as `../<the project's directory>/tools.lusid`, is refused too, by every way in, as a `host-path` is below: the project's directory has another name in a copy that a run over SSH reads. Write it without the climb, as `./tools.lusid`.
- **A nested plan's path is relative.** An absolute path is an error at the `module`, wherever it leads: the project is another directory on the next machine.
- **A `..` that follows a symlink is an error at the `module`.** By the text it leads to the symlink's own directory, and on disk to the directory above where the symlink points. Name the file by a path that goes through no symlink before a `..`. It is refused by every way in: a `dev` or a `remote` run ends with this error before lusid reaches the machine, as [`check`](./cli.md#check) says.
- A relative `host-path`, as `source: "./files/motd"`, is resolved the same way against the directory of the plan file that writes it, and refuses the same `..`.
- **A `host-path` lies in the project**, as a plan file does. One that leads outside it is an error at the path, by every way in: as a string, as a value of `host_path()`, and as a relative `host-path` among a machine's `params`, which is resolved against the project's directory. A run over SSH, and one in the dev VM of an entry with a `remote`, reads a copy of the project, where such a path would name another file, or none. A path that leaves the project and comes back, as `../<the project's directory>/files/motd`, is refused too: the project's directory has another name in that copy. To read a file the project does not hold, put a symlink to it in the project and name the symlink. That serves a run on this machine and one that is staged a copy. The dev VM of an entry with no `remote` mounts the project alone, so [a run there is refused](./cli.md#--dev) for such a symlink.
- **A `host-path` is relative.** An absolute string is an error at the path, and so is `host_path()` called with an absolute path, wherever it leads.

## Param schema

The `params:` block declares what params a plan accepts. Each field has a `type:` and an optional `optional: true`.

### Type vocabulary

| `type` | Accepts | Notes |
| --- | --- | --- |
| `"boolean"` | `true` / `false` | |
| `"string"` | `"..."` | |
| `"number"` | integers, floats | |
| `"list"` | `[a, b, c]` | Requires `item: { type: ... }` for the element type. |
| `"object"` | `{ k: v }` | Requires `value: { type: ... }` for the value type; keys are always strings. |
| `"host-path"` | path string | Path on the operator's machine. Relative strings are resolved against the plan's source dir. It [lies in the project](#module-forms). |
| `"target-path"` | absolute path string | Path on the managed host. Must be absolute and [spelled one way](./resources.md#target-paths), typed or a string, as a resource's is: a Unix path for a Linux or a macOS entry, and a Windows path, as `C:\Users\ada`, for a Windows entry. The other system's path is an error at the path. |

### Examples

```yaml
params:
  enable:
    type: "boolean"

  greeting:
    type: "string"
    optional: true

  packages:
    type: "list"
    item:
      type: "string"

  ports:
    type: "object"
    value:
      type: "number"

  config_dir:
    type: "host-path"   # e.g. "./configs/" - resolved relative to this plan file, by its text

  install_path:
    type: "target-path" # absolute and spelled one way, e.g. "/etc/myapp"
```

### Union schemas

Instead of a single struct, `params:` can be a list - a union of structs, tried in declaration order:

```yaml
params:
  - mode:
      type: "string"
    packages:
      type: "list"
      item:
        type: "string"
  - mode:
      type: "string"
    package:
      type: "string"
```

The first case that matches wins. Use this when the same plan accepts a few shapes (`{ packages: [...] }` *or* `{ package: "..." }`).

## Rimu features useful in plans

- **String concatenation**: `system.user.home + "/.zshrc"`.
- **A path joined by its system's separator**: `target_path(system.user.home) + ".zshrc"` is `/home/ada/.zshrc` for a Linux entry and `C:\Users\ada\.zshrc` for a Windows one. In a string, a `\` is written `\\`: `system.user.home + "\\.zshrc"`.
- **Conditional items**: standard list-comprehension and conditional value expressions.
- **List building**: comprehensions over `params.packages` to expand to per-package items.

See the [Rimu docs](https://rimu.dev) for the full language.

## See also

- [Plans concept](../concepts/plans.md) - narrative introduction.
- [Resources reference](./resources.md) - params for every `@resource/*`.
