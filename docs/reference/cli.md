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
| `--no-tui` | `LUSID_NO_TUI` | off | Print a plain log on stderr where the TUI would be drawn. See [Output](#output). |

The TOML `log = "..."` in `lusid.toml` is overridden by `--log` / `LUSID_LOG`.

## `machines list`

Print every machine declared in `lusid.toml` as a table, in the order of their ids.

```sh
lusid --config ./lusid.toml machines list
lusid --config ./lusid.toml machines list --json
```

With `--json`, stdout is one JSON array and nothing else, an object per machine, with the table's columns as its fields:

```json
[
  {
    "id": "web",
    "plan": "/home/me/infra/web.lusid",
    "hostname": "web-a",
    "arch": "x86-64",
    "os": { "type": "linux", "linux": "debian", "debian": 13 },
    "remote": { "user": "root", "host": "web-a.lan", "port": 22 }
  }
]
```

- `id` is the machine's `[machines.<id>]` in `lusid.toml`.
- `plan` is the plan file's absolute path.
- `os` is in the shape `lusid.toml` gives it.
- `remote` is `null` for a machine with no `remote` block. Otherwise its `user` and `port` are what `remote apply` uses, the defaults `root` and `22` where `lusid.toml` gives none.

The array is printed on one line. A config that does not load exits `1`, with the error on stderr and nothing on stdout. So does a plan path that is not valid UTF-8, which JSON cannot hold, though the table prints it.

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

## `mcp`

Serve the project to an agent over the [Model Context Protocol](https://modelcontextprotocol.io) (MCP), on stdin and stdout.

```sh
lusid --config ./lusid.toml mcp
```

An MCP client starts this command as a stdio server, for the project `--config` names.

- Stdout carries the protocol's messages, one JSON object per line, and nothing else. lusid's log goes to stderr, at the level `--log` gives.
- The server takes a client that opens with `server/discover`, as the 2026-07-28 revision of the protocol has it, and one that opens with `initialize`, as the revisions before it do.
- It runs until the client closes stdin, and then exits `0`, whatever the client asked before: a client may send `server/discover` and go. A stdin that can no longer be read counts as closed.
- `lusid.toml` is read when the server starts, as for every command, and again at each call of a tool, so a tool answers for the file as it stands. A tool that fails returns a tool error, a result with `isError` set and the message as its text: a `lusid.toml` that no longer loads is one.
- The server runs one worker at a time. A call that needs a run waits while another call's run goes on.

### Tools

Every tool changes nothing a plan manages, and its description says so in those words.

| Tool | Arguments | Returns |
| --- | --- | --- |
| `machines_list` | None. | The project's machines, as [`machines list --json`](#machines-list) prints them. |
| `plan_tree` | `machine`, a machine's id. `via`, the way to reach it: `local`, `dev` or `remote`. | The tree of atoms the machine's plan makes, as a list of its nodes. |

A result is one JSON object, as the call's `structuredContent`, and the same JSON as its one block of text.

`machines_list` returns the machines under `machines`, and reads `lusid.toml` and nothing else:

```json
{
  "cut": null,
  "machines": [
    {
      "arch": "x86-64",
      "hostname": "web-a",
      "id": "web",
      "os": { "debian": 13, "linux": "debian", "type": "linux" },
      "plan": "/home/me/infra/web.lusid",
      "remote": { "host": "web-a.lan", "port": 22, "user": "root" }
    }
  ]
}
```

It sets the protocol's `readOnlyHint`, which is a hint to the client and no guard.

`plan_tree` returns the tree of atoms a machine's plan makes, under `nodes`. It starts a run that only parses, as `local parse`, `dev parse` or `remote parse` does: the worker reads the plan, probes nothing and runs no operation.

```json
{
  "cut": null,
  "nodes": [
    { "atom": null, "epoch": null, "index": 0, "meta": {}, "parent": null },
    { "atom": null, "epoch": null, "index": 1, "meta": {}, "parent": 0 },
    {
      "atom": { "Directory": { "Present": { "path": "/srv/www" } } },
      "epoch": 0,
      "index": 2,
      "meta": { "id": { "SubItem": { "item_id": "directory", "scope_id": "expe09kf3p7wa942thjlcy8n" } } },
      "parent": 1
    }
  ]
}
```

- The nodes are in the order of their indices, the root first. A node comes after its parent, so a list that was cut still holds whole paths from the root.
- `index` is the node's index in the tree, which is how the [event stream](#--json) names an atom.
- `parent` is the index of the branch that holds the node, and `null` for the root.
- `meta` is what the plan gives the node: its `id`, its `requires` and `required_by`, and its `handlers`, the operations of its `on_change`. A key with nothing to hold is left out.
- `atom` is the atom as the stream holds it, and `epoch` is the resource epoch it runs in, counted from `0`. Both are `null` for a branch.

What reaching the machine does depends on `via`, and the tool's description says it too:

| `via` | What it does |
| --- | --- |
| `local` | Runs the worker on this machine, and writes the worker into lusid's cache directory here. The machine named must be this one, by its hostname. |
| `dev` | Boots the machine's VM where it is not running, as [`dev apply`](#dev-apply---machine-id) does, and makes it first where there is none. The VM is left running. Copies into it the worker, the plan directory, and the plan's secrets where it has any, with the VM's own key, which reads them. All of these stay there. |
| `remote` | Connects to the machine over SSH and stages lusid's own files under `/var/lib/lusid` there, with `sudo -n` for a user other than root: the worker, the plan directory, and the plan's secrets where it has any. The secrets are cleared afterwards, and the worker and the plan directory stay. A host key seen for the first time is added to `~/.ssh/known_hosts` here. |

A run that did not succeed is a tool error. The tool reads how the run ended from the stream's final event and from how the worker exited, and returns the tree only where both say the run succeeded. A plan error's text holds the plan file, the line and the column where the error has a place in the file, then the message, then how the worker exited:

```
the run failed (plan): /home/me/infra/web.lusid:7:14: <message> (lusid-apply exited with code 1)
```

The file is named as the worker read it: on `dev` and `remote`, the copy on the machine.

The tool reads the stream as every reader in lusid does, so a stream lusid would refuse under `--json` is a tool error. A machine that cannot be reached the way `via` names is one too: an id `lusid.toml` does not have, `local` for a machine that is not this one, `remote` for a machine with no `remote` block.

The tree holds what the plan evaluates to, so a value that `params` in `lusid.toml` hands the plan is in it where an atom uses it. A file whose contents are a secret is an atom that names the secret, without its text.

It sets `readOnlyHint` to `false`, since reaching a machine writes lusid's own files. It leaves `destructiveHint` unset, which the protocol reads as true: a `remote` run replaces the files lusid staged before and clears its secrets directory there. Both are hints.

### A bounded result

A tool's result holds one list, and the list's JSON is at most 24 KiB, 24,576 bytes. `cut`, beside the list, says whether that is all of it:

- `null`: the list is whole.
- `{ "returned": 140, "total": 400 }`: the list was cut. It holds the first 140 of 400 items.

The cut falls at a whole item, so the list is always valid JSON. An item that is over the bound by itself is left out with every item after it, so `returned` can be `0`. The bound is on the list alone: the result carries it twice, as structured content and as text. `machines list --json` prints every machine, whatever their number.

## Output

What an `apply` or a `parse` writes, and where:

| Mode | When | Stdout | Stderr |
| --- | --- | --- | --- |
| TUI | Stdout is a terminal, with neither `--no-tui` nor `--json`. | The terminal UI. | lusid's log. |
| Plain log | Stdout is not a terminal, or `--no-tui`. | Nothing. | A digest, one line per event. The worker's stderr. lusid's log. |
| JSON | `--json`, whatever stdout is. | The worker's event stream, and nothing else. | The worker's stderr. lusid's log. |

lusid's own log lines go to stderr in every mode, for every command, at the level `--log` gives. The worker logs at the same level on its own stderr, which the plain log and `--json` pass on. An error that ends lusid is a log line too, so it is on stderr.

### `--json`

Each `apply` and each `parse`, of `local`, `dev` and `remote`, takes `--json` after the subcommand. [`machines list`](#machines-list) has a `--json` of its own, which prints a JSON array, and no other command takes one.

```sh
lusid --config ./lusid.toml local apply --yes --json
lusid --config ./lusid.toml remote parse --machine my-server --json
```

Stdout is then the stream of the `lusid-apply` worker: one JSON object per line, each line the bytes the worker wrote, written as it arrives. lusid draws no TUI, prints no digest and adds no line of its own. [`apply-stdio`](../../apply-stdio/README.md) lists the events.

Three lines of one run's fifteen:

```json
{"seq":0,"event":{"StreamVersion":{"version":1}}}
{"seq":2,"event":{"ResourcesStart":{}}}
{"seq":14,"event":{"RunEnded":{"Succeeded":{"had_changes":true}}}}
```

For a program that reads it:

- Every line holds one event, under `event`, and its sequence number, under `seq`. The numbers start at `0` on the first line and rise by one, with none missing, so a reader can tell that it has every line up to the one it holds.
- The first line is the version of the stream, the event `StreamVersion`. Check it before you read on: a reader written for one version may misread another.
- The last line is the final event, `RunEnded`, which says how the run ended: succeeded and whether anything changed, failed with the error, or aborted. A failed operation names its atoms, a failed probe its atom, and a plan error its file, and its place there where the error points at one. It carries the highest sequence number.
- A stream that ends on any other line is a failed run: the worker panicked or was killed before it could say how it ended. The exit code is not `0`, even where the worker's own was.
- An empty stream with an exit code that is not `0` is a run that failed in lusid itself, before the worker wrote a line: a config that does not load, a machine that is not in it, no worker embedded for the target, a connection that fails. The error is on stderr.
- An apply needs `--yes`. Without it lusid exits `1` before it starts a worker, since it passes no answer on to a per-epoch confirm.
- The exit code is the worker's, as [Exit codes](#exit-codes) gives it, except over a stream lusid refuses. lusid reads each line before it passes it on, and exits `1` over a stream that opens with a version it does not know or with none, over a line that is no event, and over a stream whose worker exited `0` with no final event. Over a version it does not know, the error on stderr names the version lusid read and the one it knows. A refused line is not passed on, and no line after it is. lusid embeds its worker, so the two are one version, and none of these happens in a run that works.
- A stdout that lusid cannot write to exits `1`.
- The stream may change between versions of lusid, and the version on its first line changes with it. Nothing more is promised yet.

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

Every other failure exits `1`: a config that does not load, no machine for this host, a worker that cannot be started or that ends with no exit status, an SSH connection that fails or is lost, a `secrets` command that fails, an [`mcp`](#mcp) session that ends in any way but its stdin closing. So does a worker's stream that lusid refuses, in the TUI, the plain log and under `--json`: one that opens with a version lusid does not know or with none, one with a line that is no event, and one that ends with no final event though its worker exited `0`. A command line lusid cannot read exits `2`.

After a dev or a remote worker fails, lusid still closes its SSH session, and a remote apply still clears the secrets it staged on the target.

One case exits `0` over a run that did not succeed: quitting the TUI with `q` before the worker has ended, or before lusid has read its stream to the end.
