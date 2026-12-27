# Dependencies

lusid runs operations in dependency order, not in source order. Two resources that don't depend on each other can apply concurrently; one that needs the other waits.

## `requires` / `required_by`

Every plan item declares an `id`, and can carry `requires` and `required_by` lists that name the `id` of other items of its plan file. An entry of `requires` may also name an atom by its key, [anywhere in the tree](#requiring-a-key):

```yaml
setup: (params, system) =>
  - module: "@resource/apt"
    id: "install-nginx"
    params:
      package: "nginx"

  - module: "@resource/file"
    id: "write-config"
    params:
      path: "/etc/nginx/nginx.conf"
      source: "./nginx.conf"
      state: "sourced"
    requires:
      - "install-nginx"

  - module: "@resource/systemd"
    id: "start-nginx"
    params:
      name: "nginx.service"
      enabled: true
      active: true
    requires:
      - "write-config"
```

This says: install nginx first, then write the config, then enable + start the service.

`requires: [<id>]` and `required_by: [<id>]` are two ways to express the same edge. Use whichever reads more naturally where you are in the plan.

## Epochs

When lusid schedules a plan, it groups resources into **epochs** - layers of the dependency graph. Within an epoch every resource is independent; across epochs there's a "must happen before" relationship.

```text
Epoch 1: apt install nginx
Epoch 2: write /etc/nginx/nginx.conf
Epoch 3: systemctl enable nginx; systemctl start nginx
```

For each epoch in turn, lusid probes the current state of every resource in that epoch, computes the diff against the desired state, and emits operations to close the diff. Then it runs those operations before moving on. **State probing happens per-epoch**, so a resource's diff reflects what's true on the machine after every prior epoch has been applied - not what was true at the start of the apply.

An apply also writes down what it applies, epoch by epoch, in the machine's [managed set](../reference/lusid-toml.md#set): each resource of an epoch, before the epoch's first operation runs, with [what lusid did first](../reference/resources.md#what-lusid-did-first) to it. So an apply that fails or is stopped leaves a note of what it did. A preview writes nothing.

Before its first probe, a run reads that set against the whole description and [says](../reference/cli.md#output) what the description has stopped naming. A thing lusid only found or changed is forgotten by an apply: it leaves the set, and stays on the machine as lusid last left it. A file lusid made, and that is still what lusid wrote, is [removed](../reference/cli.md#what-the-description-stopped-naming) by an apply, behind an approval that showed the removal: a yes to its ask, or the change set of a preview, which holds each removal. The apply deletes the file before it probes anything of the plan, so a removal comes before every addition. A user, a group, a git checkout and a command that lusid made are left on the machine as they are: an apply drops each from the set, and lusid tracks it no longer. A thing lusid made of any other type stays in the set, and waits for its resource type to gain an [undo](../reference/resources.md#a-types-undo). A thing whose key the plan names in a [`forget`](../reference/plan-syntax.md#keys-to-forget) is left on the machine and leaves the set, whatever its type. A thing that another set of the machine still holds leaves this set whatever lusid did first to it, and is never removed: the other description still wants it. A run of a part reads only what was declared under its selection. A run whose description names none of the things lusid made is [refused](../reference/cli.md#output) before any probe: a description emptied by mistake reads so. A thing named to forget is not counted.

A preview is the one run that probes everything first. `lusid preview <machine>`, with or without `--dev`, starts one, the worker's `lusid-apply --preview`: it probes every resource of every epoch, computes each diff, and runs no operation. A resource in a later epoch is then probed before the earlier epochs' changes are made, and its diff is predicted from what is on the machine now. So a file in a directory the plan has yet to create is previewed as a file to add. The preview marks every answer of an epoch that follows a change, since that change may alter it. One kind of resource it cannot predict: one whose probe needs something that a resource it requires is still to put on the machine, such as a program to run. The preview answers [unknown](../reference/resources.md#probes-a-preview-cannot-make-yet) for it. A preview changes nothing, with one exception it cannot rule out: the probe of a `@resource/command` item runs the plan's own `is_installed`. One probe fetches, and changes nothing a plan manages: a `@resource/pacman-upgrade` item's brings pacman's databases into a directory of lusid's own, and removes it. The MCP tool `plan_preview` starts the same run, and returns its change set: the [CLI reference](../reference/cli.md) has both.

Within one epoch, operations are coalesced where possible. Ten `apt install` ops in one epoch collapse into a single `apt install <pkg1> <pkg2> …` call (same for `pacman`, `aur`, `flatpak`). Side-effecting families (file writes, git pulls) don't merge - order matters. Coalescing only happens *within* an epoch; the same operation appearing in two different epochs runs twice (because the second occurrence might legitimately need to re-do the work after the first epoch's changes).

A plan with no `requires` edges runs as one big epoch (modulo intra-resource ordering).

## Depending on a nested plan

When a `requires:` references the id of a nested plan (a `module: "./other.lusid"` branch), it depends on every resource inside that plan - the whole subtree must complete before the dependent runs.

```yaml
- module: "./web-stack.lusid"
  id: "web"

- module: "@resource/systemd"
  id: "monitor"
  params: { name: "monitor.service", enabled: true, active: true }
  requires: ["web"]    # waits for every resource in web-stack.lusid
```

## Requiring a key

An `id` reaches the items of one plan file. To wait on a thing that another plan file declares, name the thing: an entry of `requires` that holds a `:` is read as an atom's [key](../reference/resources.md#keys), and the item waits on that atom wherever in the tree it is declared.

```yaml
# packages.lusid
- module: "@resource/apt"
  id: "install-nginx"
  params: { package: "nginx" }

# site.lusid, which neither calls packages.lusid nor is called by it
- module: "@resource/file"
  id: "site"
  params: { path: "/etc/nginx/conf.d/site.conf", source: "./site.conf", state: "sourced" }
  requires: ["apt:nginx"]      # waits on the package, whichever plan file installs it
```

- A key names one atom, where an `id` names every atom of its item. A file with a `mode` is two atoms, and its mode comes after its content: `file.mode:/etc/motd` waits on both, and `file:/etc/motd` on the content alone.
- A key waits on that one atom. An item's `on_change` hooks run after the item's last atom, so they may run after an item that requires an earlier atom of it by key.
- Where [two items declare the thing](#one-thing-declared-twice), the key names the one atom they are.
- `required_by` takes an `id` alone.
- The [plan syntax](../reference/plan-syntax.md#what-requires-may-name) page says how an entry is read.

## An entry that names nothing

An entry of `requires` or `required_by` that names an `id` no item beside it has, or a key no atom of the plan has, ends the run as a dependency error, before any resource is probed. The message names the entry as the plan writes it, and the item that holds it, by its path and its plan file:

```text
the entry ghost of the 'requires' of web/site in web.lusid names nothing: no item beside web/site has that id
```

Where no atom of the plan is of the key's resource type, the message lists the types the plan holds:

```text
the entry apt:ngnix of the 'requires' of site in plan.lusid names nothing: no atom has that key, and the plan holds none of the type apt, only of directory, file
```

A key is held against the atoms of the plan as it was evaluated. An item that a condition drops declares no atom, so a key that names its thing names nothing in that run.

## What a selection covers

An apply or a preview may be told to cover a part of the plan, with [`--select`](../reference/cli.md#selecting-a-part-of-a-plan). A selection is a list of names, each an atom's [key](../reference/resources.md#keys) or a [path](../reference/plan-syntax.md#paths). The run covers each atom a name selects, and every atom a covered atom requires, however far back. It covers nothing else.

```yaml
- module: "@resource/apt"
  id: "install-nginx"
  params: { package: "nginx" }

- module: "@resource/file"
  id: "write-config"
  params: { path: "/etc/nginx/nginx.conf", source: "./nginx.conf", state: "sourced" }
  requires: ["install-nginx"]

- module: "@resource/systemd"
  id: "start-nginx"
  params: { name: "nginx.service", enabled: true, active: true }
  requires: ["write-config"]
```

`--select write-config` covers the config file and the package it requires. It leaves the service out, though the service requires the config: a selection goes to what an atom requires, never to what requires it. To cover the service too, select it: `--select start-nginx` covers all three.

What a covered atom requires is every edge the epochs are computed from:

- An item's `requires`, by `id` or [by key](#requiring-a-key), and another item's `required_by` that names it.
- A `requires` on a nested plan, which is every atom under that plan call.
- The order inside an item: a file's `mode` requires its content. So the key `file.mode:/etc/motd` covers the file's content too, and the key `file:/etc/motd` leaves the mode out. The item's path selects both.
- For an atom that [two items declare](#one-thing-declared-twice), what either item requires, whichever path selected the atom.

An atom that is left out is neither probed nor changed. The epochs are those of the whole plan, without the atoms that are left out, so a covered atom is probed and changed in the order a whole run would give it.

An item's `on_change` hooks fire as in a whole run, for the atoms that are covered: when one of them changes. The hooks of an item whose atoms are all left out never fire, and nothing is pulled in for a hook's sake. An atom that two items declare fires the hooks of both when it changes.

A selection is worked out from the plan alone, before anything is probed: the tree of atoms, their edges and the names. So a preview of a selection and an apply of the same selection over the same plan cover the same atoms, and a name that selects nothing is refused before the machine is read.

## `on_change` hooks

A resource can declare operations to run when it changes. The classic case: edit a config file, reload the service.

```yaml
- module: "@resource/file"
  id: "nginx-conf"
  params:
    path: "/etc/nginx/nginx.conf"
    source: "./nginx.conf"
    state: "sourced"
  on_change:
    - module: "@operation/systemd"
      params: { name: "nginx.service", action: "reload" }
```

Hooks fire when the resource has *any* non-empty change - new contents, different mode, different owner. They run in a strictly-later epoch than the resource's own operations.

### Identical hooks coalesce

If ten resources in the same epoch each `on_change: reload nginx`, the hooks land in a single later epoch and merge into **one** reload - not ten.

### Hooks register under the resource's id

A `requires: [resource-id]` waits for both the resource's own operations *and* its hooks. Dependents see the hook's effect, not just the resource's state.

```yaml
- module: "@resource/file"
  id: "nginx-config"
  params: { path: "/etc/nginx/nginx.conf", source: "./nginx.conf", state: "sourced" }
  on_change:
    - module: "@operation/systemd"
      params: { name: "nginx.service", action: "reload" }

- module: "@resource/command"
  id: "check"
  params:
    status: "install"
    install: "curl http://localhost/ > /tmp/check"
    is_installed: "test -f /tmp/check"
  requires: ["nginx-config"]   # waits for the reload too
```

### Current limitations

- **Hooks are inline only** - you can't reference a named handler defined elsewhere.
- **Inline operations can't declare `id`, `requires`, or `required_by`** - they inherit ordering from the resource that owns them.
- **Triggered on any change** - no add/modify/remove distinction.
- **Cross-epoch coalescing isn't handled.** If resource `a` reloads nginx, `b` also reloads nginx, and `b` `requires: ["a"]` (so they're in different epochs), nginx reloads twice. Workaround: pull the reload into a single downstream `@resource/command`, or accept the duplicate (most reloads are idempotent).
- **A hook that fails is owed.** If a hook fails, apply aborts. The resource is now in its target state, and the hook is left owed: the next apply fires it again. See [the hooks guide](../guides/hooks.md#gotchas).

## Causality IDs must be unique

An `id` must be unique among the items of one plan file, in one call of it. Two items of one file with the same `id` are an error before anything is applied: a dependency error, or a [key conflict](./plans.md#two-items-one-thing) that names the `id` twice where the two also want different things for one thing. The same `id` may appear in another plan file, and in two calls of one nested plan, since each call's own `id` tells its items apart. `requires` and `required_by` name an `id` of the same plan file, in the same call. To reach past the file, an entry of `requires` names [a key](#requiring-a-key). What an `id` may hold is on the [plan syntax](../reference/plan-syntax.md#what-an-id-may-hold) page.

If you find yourself wanting the same id twice in one file, you probably want a single shared `@resource/*` upstream both depend on.

## One thing, declared twice

An `id` names an item. What the item manages is named by its atoms' [keys](../reference/resources.md#keys). Two items with two ids may manage one thing, and then they [must agree on it](./plans.md#two-items-one-thing): where they want different things for it, the run ends as a key conflict before the epochs are computed, so before any resource is probed.

Where they agree, the thing is one atom, in one epoch. It keeps the order of every item that declares it:

- It waits on everything any of those items requires.
- Whatever requires one of those items waits on it.
- What an item orders after it inside the item still comes after it, as a file's `mode` comes after its content.

```yaml
- module: "@resource/directory"
  id: "data"
  params: { state: "present", path: "/srv/data" }

- module: "@resource/directory"
  id: "data-again"
  params: { state: "present", path: "/srv/data" }
  requires: ["mount"]          # another item of this file: /srv/data waits on it too

- module: "@resource/command"
  id: "seed"
  params: { status: "install", install: "seed /srv/data", is_installed: "test -f /srv/data/seeded" }
  requires: ["data"]           # waits on /srv/data
```

One atom cannot come before itself. Where one of the items requires another, or requires something that waits on another, the order has a cycle, and the run ends as a dependency error that names the atom's key and the items, before any resource is probed:

```yaml
- module: "@resource/directory"
  id: "data"
  params: { state: "present", path: "/srv/data" }

- module: "@resource/directory"
  id: "data-again"
  params: { state: "present", path: "/srv/data" }
  requires: ["data"]           # a cycle: /srv/data would wait on itself
```
