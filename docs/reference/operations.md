# Operations reference

Operations are imperative actions invoked from a `@resource/*` plan item's `on_change` block. They're not idempotent on their own - they just run whenever the parent resource has a non-empty state diff.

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

An operation whose command exits non-zero fails, and the apply stops there. See [Operations](../concepts/operations.md#when-an-operation-fails).

Available operation modules are listed in `plan/src/operation.rs::AVAILABLE_OPERATION_MODULES`. Today:

- [`@operation/command`](#operationcommand) - shell out to an arbitrary command.
- [`@operation/systemd`](#operationsystemd) - reload / restart / start / stop a unit.
- [`@operation/podman`](#operationpodman) - container actions.

Each one starts a program of Linux's or of macOS's. None is for Windows yet, so an `on_change` in the plan of a machine whose [entry](./lusid-toml.md#os) declares Windows is a mistake at the hook, which names the operation, as the plan is read:

```
[mistake] desk (plan): plans/desk.lusid:11:17: Failed to convert plan item to resource: `@operation/command` is not for windows: no operation is for it yet, so a plan for it takes no `on_change`
```

## Offline

A worker that is told its machine is not booted (see the [resources reference](./resources.md#offline)) asks each operation what it does there, before any probe. It asks the `on_change` operations of each item that has an atom the run covers.

| Operation | Offline |
| --- | --- |
| `@operation/command` | Runs, as on a live machine. |
| `@operation/systemd` | `start`, `stop`, `restart` and `reload` are nothing to do: each acts on a running unit, and nothing runs. The operation is never started, and the run shows it as nothing to do. `enable` and `disable` run, as on a live machine: they act on the unit files. With `user: true` those two are a plan error that names the item, since the worker is root in the root and acts as no other user. |
| `@operation/podman` | A plan error that names the item, whatever the action. |

An operation that is nothing to do is never run and read as done: under `SYSTEMD_OFFLINE=1` a `systemctl restart` exits 0 and does nothing. The run says which operations it left, where its handlers fire: in the plain log on a `[left]` line, in a preview at the end of the item's `[would fire]` line, and in the stream as the event `OperationsLeftOffline` and the `left_offline` of a change set's handler. An epoch whose handlers hold nothing else asks for no approval.

## `@operation/command`

See the resource counterpart's docs for the shape; the operation form mirrors it.

```yaml
- module: "@operation/command"
  params:
    command: "systemctl reload nginx"
    executor: "shell"   # optional; "shell" (default) or "direct"
    sudo: true          # optional
```

## `@operation/systemd`

```yaml
- module: "@operation/systemd"
  params:
    name: "nginx.service"
    action: "reload"    # "enable" | "disable" | "start" | "stop" | "restart" | "reload"
    user: false         # optional; --user if true
```

`name` is the unit's whole name, with its type's suffix, as a [`@resource/systemd`](./resources.md#a-units-whole-name) item's is. A name with none, as `nginx`, is a plan error at the name's place, and so is a name with nothing before its suffix, as `.service`, or with a character before it that no unit's name holds, as `ss*.service`. [A unit's whole name](./resources.md#a-units-whole-name) gives the characters.

## `@operation/podman`

Discriminator: `action`. Single source of truth for valid values is `operation/src/operations/podman.rs::PodmanOperation::parse_params`.

```yaml
- module: "@operation/podman"
  params:
    action: "start"
    name: "redis"
    sudo: false
```

| `action`   | Required fields | Optional fields |
| ---------- | --------------- | --------------- |
| `start`    | `name`          | `sudo`          |
| `stop`     | `name`          | `sudo`          |
| `remove`   | `name`          | `sudo`          |

`create` is intentionally not exposed: it writes a `lusid.config-hash` label that the resource layer owns. Use `@resource/podman state: "present"` for declarative container creation.
