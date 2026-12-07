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
- [`@operation/podman-compose`](#operationpodman-compose) - compose project actions.

## Offline

A worker that is told its machine is not booted (see the [resources reference](./resources.md#offline)) asks each operation what it does there, before any probe. It asks the `on_change` operations of each item that has an atom the run covers.

| Operation | Offline |
| --- | --- |
| `@operation/command` | Runs, as on a live machine. |
| `@operation/systemd` | Not built yet. Until it is, the operation runs `systemctl`, which under `SYSTEMD_OFFLINE=1` starts, stops, restarts and reloads nothing and exits 0: the operation reads as done and did nothing. |
| `@operation/podman`, `@operation/podman-compose` | A plan error that names the item, whatever the action. |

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

## `@operation/podman-compose`

Discriminator: `action`. Single source of truth is `operation/src/operations/podman_compose.rs::PodmanComposeOperation::parse_params`.

```yaml
- module: "@operation/podman-compose"
  params:
    action: "up"
    project: "my_app"
    files: ["./compose.yaml"]
    working_dir: "./services"     # optional; default = first file's parent
    env_file: "./.env"            # optional
    sudo: false
```

| `action` | Required fields              | Optional fields                            | What                                                       |
| -------- | ---------------------------- | ------------------------------------------ | ---------------------------------------------------------- |
| `up`     | `project`, `files`           | `working_dir`, `env_file`, `sudo`          | `podman-compose -p <project> -f f1 ... up -d`.             |
| `down`   | `project`                    | `sudo`                                     | Remove containers + networks bearing the project label.    |
| `pull`   | `project`, `files`           | `working_dir`, `env_file`, `sudo`          | Refresh images without recreating. Pair with `up` to roll. |

The author-facing `up` does **not** install the lusid marker network: hash-based drift detection is owned by `@resource/podman-compose state: "present"`. Operators reaching for the operation form are choosing imperative control; mixing the two interfaces for the same project will cause every apply to detect drift and recreate.

`project` is validated against `^[a-z0-9][a-z0-9_-]{0,62}$`.

`files`, `working_dir` and `env_file` are each a `host-path`. As the plan is read, before any probe and in [`lusid check`](./cli.md#check) too, each must be there: a compose file and the `env_file` a regular file, and the `working_dir` a directory. One that is not is an error of the kind `HostPath`, which names the source by its place in the project, and is placed at the line and the column the plan writes it at. A run in a dev VM or over SSH stages each, as it stages an item's source.
