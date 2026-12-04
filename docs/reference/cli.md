# CLI reference

```
lusid [--config <path>] <subcommand>
```

## Global flags

| Flag | Env | Default | What |
| --- | --- | --- | --- |
| `--config <path>` | `LUSID_CONFIG` | `./lusid.toml` | Path to the project config. |
| `--log <level>` | `LUSID_LOG` | `error` | Log level: `error`, `warn`, `info`, `debug`, `trace`. |
| `--secrets-dir <path>` | `LUSID_SECRETS_DIR` | `<root>/secrets` | Override the secrets directory. |
| `--identity <path>` | `LUSID_IDENTITY` | `~/.ssh/id_ed25519` if present | SSH private key for decrypting project secrets. Required by `local apply`, `secrets cat`, `secrets edit`, `secrets rekey`; ignored by `secrets ls` and `secrets check`. |

The TOML `log = "..."` in `lusid.toml` is overridden by `--log` / `LUSID_LOG`.

## `machines list`

Print every machine declared in `lusid.toml` as a table.

```sh
lusid --config ./lusid.toml machines list
```

## `local apply`

Apply a plan to the local host. lusid looks up the entry whose `hostname` matches `$(hostname)`.

```sh
lusid --config ./lusid.toml local apply
```

Errors out if no machine matches the host's `hostname`.

## `dev apply --machine <id>`

Boot a local QEMU VM matching the machine spec, copy the plan in, apply over SSH.

```sh
lusid --config ./lusid.toml dev apply --machine my-server
```

The VM persists between runs - re-applying with the same `--machine` reuses the same VM. Cloud images are cached under `~/.cache/lusid/vm/images/`.

## `dev ssh --machine <id>`

Same VM bring-up as `dev apply`, then drop into an interactive shell.

```sh
lusid --config ./lusid.toml dev ssh --machine my-server
```

## `remote apply --machine <id>`

Apply over SSH to a real machine. Requires a `remote = { host = "..." }` block on the machine.

```sh
lusid --config ./lusid.toml remote apply --machine my-server
```

When the SSH `user` isn't root, lusid wraps the remote `lusid-apply` invocation in `sudo -n`. The user must have passwordless sudo configured.

Host-key verification is trust-on-first-use against `~/.ssh/known_hosts`. See [apply modes](../guides/apply-modes.md#host-key-verification).

## `remote ssh --machine <id>`

Open an interactive shell on a remote machine.

```sh
lusid --config ./lusid.toml remote ssh --machine my-server
```

## `secrets <subcommand>`

Manage age-encrypted secrets in the project's `secrets/` directory. See the [secrets guide](../guides/secrets.md) for a walkthrough.

| Subcommand | Action |
| --- | --- |
| `lusid secrets ls` | List `*.age` files and their effective recipients. |
| `lusid secrets cat <name>` | Decrypt to stdout. |
| `lusid secrets edit <name>` | Decrypt → `$EDITOR` → re-encrypt on save. |
| `lusid secrets rekey [<name>]` | Re-encrypt to the current recipient list. Bulk-rekeys without `<name>`. |
| `lusid secrets check` | Audit `secrets/` against `lusid-secrets.toml`. Non-zero exit on any finding. |

## Exit codes

`local apply`, `dev apply` and `remote apply`, and the `parse` command beside each, exit as their `lusid-apply` worker does:

| Code | When |
| --- | --- |
| `0` | The apply or the parse succeeded. An apply that changed nothing counts. |
| `1` | The plan, or what it targets, is wrong: a plan that does not load or validate, a dependency cycle, a missing secret, a bad host path, a resource that cannot be prepared, a probe or an operation that failed. |
| `2` | The environment is wrong: lusid's own directories or its HTTP client cannot be set up, the system cannot be inspected, the params are not valid, an operation's output cannot be read, or the worker's own output cannot be written. |
| `130` | The run was aborted at a per-epoch confirm: the operator said no, or the worker got no answer it could read. Epochs applied before it stay applied. |
| `128 + n` | Signal `n` ended a local worker, e.g. `143` for `SIGTERM`. A worker ended by `SIGINT` gives `130` too. |
| any other | The worker's own code, passed on as it is, e.g. `101` when the worker panicked. |

A dev or a remote worker runs over SSH, where lusid reads the exit status the server reports and nothing else. A server reports a command that a signal ended in a message with no exit status, so such a worker exits `1`, unless something between the server and the worker, such as a shell, turned the signal into a status of its own. A status above `255`, which no process exits with, exits `1` too.

Every other failure exits `1`: a config that does not load, no machine for this host, a worker that cannot be started or that ends with no exit status, an SSH connection that fails or is lost, a `secrets` command that fails. A command line lusid cannot read exits `2`.

After a dev or a remote worker fails, lusid still closes its SSH session, and a remote apply still clears the secrets it staged on the target.

One case exits `0` over a worker that did not succeed: quitting the TUI with `q` before the worker has ended.
