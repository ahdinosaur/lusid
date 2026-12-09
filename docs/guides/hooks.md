# `on_change` hooks

When a resource changes, you often want something else to happen - reload a service, regenerate a derived file, signal a process. `on_change` is how a plan declares those follow-up actions.

## The pattern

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

Read it as: "ensure the config file matches my source; when the config actually changes, reload nginx."

If you re-apply and the file already matches, the hook doesn't fire. Hooks run on real diffs, not on every apply. The one exception is a hook that a run left owed: it changed the file and stopped before the hook ran to a good end. [Gotchas](#gotchas) says which apply fires that one.

## What fires a hook

Any non-empty change to the resource - new bytes, different mode, different owner, anything that makes the resource emit at least one operation. There's no per-field granularity today; it's "the resource changed" vs. "the resource didn't change".

Where [two items declare one thing](../concepts/plans.md#two-items-one-thing) and agree on it, the thing is one atom of both. A change to it fires the hooks of each item, once each, and each item's hooks run in that item's own last epoch.

## What can go inside `on_change`

Inline `@operation/*` items only:

| Type | Use |
| --- | --- |
| `@operation/systemd` | `start` / `stop` / `restart` / `reload` a unit. |
| `@operation/command` | Run a shell command. |

`on_change` items can't carry an `id`, `requires`, or `required_by`. They inherit ordering from the resource they hang off.

## Ordering

Hooks run in a strictly-later epoch than the resource's own operations. If the resource writes a file and chmods it, both happen before any hook runs.

If another plan item `requires: ["resource-id"]`, it waits for both the resource *and* its hooks. Dependents see the hook's effect, not just the resource's state.

## Identical hooks coalesce

If ten resources in the same epoch each declare `on_change: reload nginx`, all ten hooks land in the next epoch and merge into **one** reload. This is the killer feature: you don't have to manually deduplicate handlers across a fleet of config edits.

```yaml
- module: "@resource/file"
  id: "site-a"
  params: { path: "/etc/nginx/conf.d/site-a.conf", source: "./a.conf", state: "sourced" }
  on_change:
    - module: "@operation/systemd"
      params: { name: "nginx.service", action: "reload" }

- module: "@resource/file"
  id: "site-b"
  params: { path: "/etc/nginx/conf.d/site-b.conf", source: "./b.conf", state: "sourced" }
  on_change:
    - module: "@operation/systemd"
      params: { name: "nginx.service", action: "reload" }
```

Two file edits, one reload.

## Common shapes

### Reload after edit

```yaml
- module: "@resource/file"
  id: "backup-cron"
  params: { path: "/etc/cron.d/backup", source: "./backup.cron", state: "sourced" }
  on_change:
    - module: "@operation/command"
      params: { command: "sudo systemctl reload cron" }
```

### Run a command after install

```yaml
- module: "@resource/apt"
  id: "postfix"
  params:
    package: "postfix"
  on_change:
    - module: "@operation/command"
      params: { command: "sudo newaliases" }
```

## Gotchas

- **Cross-epoch coalescing isn't handled.** If resource `a` reloads nginx, `b` also reloads nginx, and `b` `requires: ["a"]` (different epoch), nginx reloads **twice**. Workaround: pull the reload into a single downstream `@resource/command`, or accept the duplicate (most reloads are idempotent).
- **A hook that fails is owed.** If a hook fails, apply aborts, and the run's log ends with a `[left owed]` line for the item. The resource is now in its target state, and the hook still runs on the next apply:
  - `lusid apply <machine> --yes` and `--step` fire it again, as the plan has it now. So mend the hook in the plan, and apply.
  - `lusid apply <machine>` with neither flag applies a preview's change set, which holds the hook as owed, and fires it where the preview found something else to change. Where it found nothing else, it applies nothing and leaves the hook owed: apply with `--yes`, or run the operation by hand (`sudo systemctl reload nginx`).
  - Taking the `on_change` out of the plan forgives it: the next such apply drops what was owed.
  - [The CLI reference](../reference/cli.md#canceling-a-run) has the rest, which holds for a run that was canceled or killed before its hook too.

## See also

- [Concepts: dependencies and hooks](../concepts/dependencies.md).
- [Concepts: operations](../concepts/operations.md).
- The [`nginx-cluster` example](../../examples/nginx-cluster/) is a working multi-machine plan with config-driven service control.
