# Plans

A **plan** is a `.lusid` file. It's the unit of configuration lusid loads and applies.

## Shape

A plan has these top-level fields:

```yaml
name: "my-plan"
version: "0.1.0"

params:           # optional - declares what params the plan accepts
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

- **`name`** and **`version`** - identifying metadata, like a Cargo or npm manifest.
- **`params`** - schema for the parameters the plan accepts. Optional; omit if the plan takes none.
- **`setup`** - a function that takes `(params, system)` and returns a list of plan items.
- **`forget`** - optional, and not in the example: a list of [keys to forget](../reference/plan-syntax.md#keys-to-forget), things the machine keeps and lusid stops tracking.

Any other top-level field is a plan error that names it.

## The `setup` function

`setup` is the only logic in a plan. It returns a list of items, each being either:

- A **resource** - `module: "@resource/<id>"` (apt, file, systemd, …).
- A **nested plan** - `module: "./other.lusid"` (a sibling file path; recursively planned).

Rimu's expression language lets `setup` build the list dynamically - conditional items, lists derived from params, computed strings. See the [plan syntax reference](../reference/plan-syntax.md).

## Params

When declared, params are typed and validated before `setup` runs. A bad param value points at the offending line in `lusid.toml` (or in `--params` JSON).

```yaml
params:
  greeting:
    type: "string"
  install_extra:
    type: "boolean"
    optional: true
  packages:
    type: "list"
    item:
      type: "string"
```

See the [plan syntax reference](../reference/plan-syntax.md#param-schema) for the full type vocabulary.

## The `system` object

`system` is the second argument to `setup`. It is what the machine's entry in `lusid.toml` declares:

```text
system.hostname        # "my-laptop"
system.arch            # "x86-64" or "aarch64"
system.os.type         # "linux", "macos" or "windows"
system.os.linux        # "debian" / "ubuntu" / "arch" - only when type = "linux"
system.os.debian       # 13 (number) - only when linux = "debian"
system.os.ubuntu       # "22.04" (string) - only when linux = "ubuntu"
system.os.macos        # 15 (number) - only when type = "macos"
system.os.windows      # 11 (number) - only when type = "windows"
system.user.name       # the name of the entry's `user`
system.user.home       # that user's home
```

The version field is named after the distro and only exists on that distro (Arch is rolling, so no version field).

A [`lusid check`](../reference/cli.md#check), a preview and an apply all read it from the entry, and nothing is detected on a machine. `system.user` is there only where the entry declares a `user`: see [Where it comes from](../reference/system.md#where-it-comes-from).

Use `system` to make a plan portable - write a dotfile to `system.user.home + "/.zshrc"` instead of hard-coding a path. Full schema: [the system object](../reference/system.md).

## Nested plans

A `module:` that isn't a `@resource/*` or `@operation/*` is resolved as a file path relative to the current plan. The named file is planned recursively, its `setup` invoked with whatever `params:` you pass. A plan file lies in the project and is named by its place there, as the [plan syntax](../reference/plan-syntax.md#module-forms) page says.

```yaml
setup: (params, system) =>
  - module: "./web-stack.lusid"
    id: "web"
    params:
      domain: "example.com"

  - module: "./database.lusid"
    id: "database"
```

This is the composition mechanism - split a large machine config into per-role plans, share plans across machines.

## Plan item fields

Every item in the `setup` list declares a `module` and an `id`, and can carry the other fields:

```yaml
- module: "@resource/apt"
  id: "install-nginx"           # required; others can `requires: ["install-nginx"]`
  params:
    package: "nginx"
  requires:                     # depend on other items by id, or on an atom by its key
    - "configure-firewall"
  required_by:                  # invert: declare what depends on this
    - "start-nginx"
  on_change:                    # operations to run when this resource changes
    - module: "@operation/systemd"
      params: { name: "nginx.service", action: "reload" }
```

An item with no `id` is a plan error that names the plan file and the item's place. `requires` / `required_by` shape the [dependency graph](./dependencies.md). An entry of `requires` may also name an atom of another plan file, [by its key](./dependencies.md#requiring-a-key). `on_change` declares [hooks](./dependencies.md#on_change-hooks).

## Two items, one thing

Two items may manage one thing: the same file, the same package, the same unit. They can stand in one plan file or in two, as when two nested plans each need one directory.

- Where they agree on the thing, it is one atom, which the tree lists once with the path of each item that declares it. It is probed once and changed once.
- Where they want different things for it, the run ends as a key conflict that names both items, before any resource is probed or changed. One thing cannot be held to two wants.

```yaml
- module: "@resource/file"
  id: "motd"
  params: { state: "sourced", source: "./motd", path: "/etc/motd" }

- module: "@resource/file"
  id: "banner"
  params: { state: "sourced", source: "./banner", path: "/etc/motd" }   # key conflict
```

lusid tells that two items manage one thing by their atoms' [keys](../reference/resources.md#keys). What agreeing means for each resource type is on the [resources reference](../reference/resources.md#two-items-one-key).

The one atom belongs to each item that declares it:

- It stands in the tree under the first of them. The other items keep their place in the tree, each with what only it asks for, as a `mode` the first does not set.
- It takes part in each item's [order](./dependencies.md#one-thing-declared-twice): it waits on what any of them requires, and what requires any of them waits on it.
- A change to it fires the [`on_change` hooks](../guides/hooks.md#what-fires-a-hook) of each of them.

## Idempotence

Re-applying is always safe. See [Resources](./resources.md#resources-are-idempotent) for how.
