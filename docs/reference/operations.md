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
| `@operation/systemd` | `start`, `stop`, `restart` and `reload` are nothing to do: each acts on a running unit, and nothing runs. The operation is never started, and the run shows it as nothing to do. `enable` and `disable` run, as on a live machine: they act on the unit files. With `user: true` those two are a plan error that names the item, since the worker is root in the root and acts as no other user. |
| `@operation/podman`, `@operation/podman-compose` | A plan error that names the item, whatever the action. |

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

Nothing an `up` or a `pull` prints is on the run's stream or in its record, since `podman-compose` may print a value of the env file: the run says of the operation that its output is withheld, and one that fails names the `podman-compose` command to run by hand on the machine to read why ([the secrets guide](../guides/secrets.md#where-plaintext-lives)). A `down` runs `podman` alone, and its output is on the stream.

An `up` that exits 0 and leaves a service with no container, or with one that did not start, fails, as an up of the resource does: [`@resource/podman-compose`](./resources.md#resourcepodman-compose), "An up that made every container", says which services are looked for and what a compose file must be for that.

The author-facing `up` does **not** install the lusid marker: hash-based drift detection is owned by `@resource/podman-compose state: "present"`. Operators reaching for the operation form are choosing imperative control; mixing the two interfaces for the same project will cause every apply to detect drift and recreate.

`project` is validated against `^[a-z0-9][a-z0-9_-]{0,62}$`.

`files`, `working_dir` and `env_file` are each a `host-path`. As the plan is read, before any probe and in [`lusid check`](./cli.md#check) too, each must be there: a compose file and the `env_file` a regular file, and the `working_dir` a directory. One that is not is an error of the kind `HostPath`, which names the source by its place in the project, and is placed at the line and the column the plan writes it at. A run in a dev VM or over SSH stages each, as it stages an item's source.
