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
| `pull`   | `project`, `files`           | `working_dir`, `env_file`, `sudo`          | Refresh images without recreating. Pair with `up` to roll. Needs podman 5.0.0 or later. |

Nothing an `up` or a `pull` prints is on the run's stream or in its record, since `podman-compose` may print a value of the env file: the run says of the operation that its output is withheld, and one whose `podman-compose` fails names the `podman-compose` command to run by hand on the machine to read why ([the secrets guide](../guides/secrets.md#where-plaintext-lives)). A `pull` that fails at its look for a failed pull names a `podman` command instead, as "A pull that fetched every image" says below. A `down` runs `podman` alone, and its output is on the stream.

An `up` that exits 0 and leaves a service with no container, or with one that did not start, fails, as an up of the resource does: [`@resource/podman-compose`](./resources.md#resourcepodman-compose), "An up that made every container", says which services are looked for and what a compose file must be for that.

**A pull that fetched every image**: `podman-compose pull` exiting 0 does not say that each image was fetched. `podman-compose` 1.3.0 exits 0 where a registry refused an image or could not be reached, and the `up` behind it would then run over the image the machine held. podman keeps an event of each pull that failed, `pull-error`, from 5.0.0 on. So once the pull has exited 0, lusid asks podman for those events since the pull started, with `podman events --stream=false --since <the pull's start> --filter event=pull-error`. Nothing `podman-compose` printed is read, and no compose file is read for its images.

- **A pull that failed meanwhile fails the `pull`**, with an error that names that `podman events` command, whose output lists each such pull with its image and podman's reason. What it printed during the run is withheld with the pull's, since an image's name may hold a value of the env file.
- **It is any pull by the same podman**, the user's or root's under `sudo: true`: an event does not say which program asked. So a pull of another project that fails at that moment fails this `pull` too, and the command the error names shows which image it was.
- **A podman older than 5.0.0 is refused**, before the pull runs: it keeps no such event, so the look would pass every pull. The `pull` runs `podman --version` first and reads the major version from the line it prints, `podman version 5.4.2`. A line it cannot read so, or a `podman --version` that fails, is refused the same way. So a `pull` cannot be used on such a machine.
- **A podman that cannot list its events fails the `pull`**, after it ran, with an error that names the command: one whose `events_logger` is `none` exits 125 from `podman events`. The loggers `journald` and `file` were each seen to list a failed pull.
- **What the look does not find**: an image that `podman-compose` asks no registry for. For `localhost/<name>` that the machine does not hold, 1.3.0 was seen to exit 0 and run no pull at all, so podman keeps no event. An `up` of that project then leaves the service with no container, which the up's own look finds. Nor is a failed pull found where `podman events` exits 0 and lists nothing of it, as it may where the user cannot read the journal podman writes to: none such was run.
- Seen on Debian 13 with podman 5.4.2 and `podman-compose` 1.3.0, and on no other version. That podman writes the event once for a pull that failed whole, and none for a registry it passed over on the way to one that answered, is by `Runtime.Pull` in `libimage/pull.go` of `containers/common` 0.62.3, and one such pull was run. By that file, a pull under the policy `newer` of an image the machine holds returns no error where the registry could not be asked, so it leaves no event. `podman pull` is under that policy only where it is asked for, and whether `podman-compose` hands a service's `pull_policy` to it was not run.

The author-facing `up` does **not** install the lusid marker: hash-based drift detection is owned by `@resource/podman-compose state: "present"`. Operators reaching for the operation form are choosing imperative control; mixing the two interfaces for the same project will cause every apply to detect drift and recreate.

`project` is validated against `^[a-z0-9][a-z0-9_-]{0,62}$`.

`files`, `working_dir` and `env_file` are each a `host-path`. As the plan is read, before any probe and in [`lusid check`](./cli.md#check) too, each must be there: a compose file and the `env_file` a regular file, and the `working_dir` a directory. One that is not is an error of the kind `HostPath`, which names the source by its place in the project, and is placed at the line and the column the plan writes it at. A run in a dev VM or over SSH stages each, as it stages an item's source.
