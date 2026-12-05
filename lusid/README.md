# lusid

User-facing CLI. Reads `lusid.toml`, spawns the [`lusid-apply`](../lusid-apply) worker (embedded in this binary at build time), and renders its progress as a live [ratatui](https://docs.rs/ratatui) TUI.

## Subcommands

- `machines list` - table of machines from `lusid.toml`, or a JSON array under `--json`.
- `check [<machine>]` - say whether each machine's plan is sound, or one machine's, with no machine reached. The plan is read in this process, as far as a parse goes, with the `hostname`, `arch`, `os` and `user` its entry declares as its `system`. A line for each machine on stdout, or one JSON object under `--json`, and exit `1` where a plan has a mistake.
- `preview <machine>` and `apply <machine>` - the verb, then the machine's id. How the machine is reached is read from its entry: over SSH where the entry has a `remote`, and on this machine where it has none. `--dev` rehearses in the machine's dev VM in place of it. Each takes `--select <name>` and `--json`, and `apply` takes `--yes` and `--change-set <file>` too.
- `local apply` - apply locally; matches the entry whose `hostname` is `$(hostname)`.
- `dev {apply,ssh} --machine <id>` - bring up a QEMU VM via [`lusid-vm`](../vm), then apply or shell into it.
- `remote {apply,ssh} --machine <id>` - over SSH to a machine with a `remote = { host = "..." }` block.
- `local preview`, `dev preview --machine <id>`, `remote preview --machine <id>` - show what the plan would change on the machine, with a digest, and change nothing a plan manages. A plain log on stderr, or the worker's stream under `--json`.
- `apply --change-set <file>`, under `local`, `dev` and `remote` - apply exactly the change set in the stream a `preview --json` wrote, with no `--yes`, and no prompt but for a change the preview could not know, which the TUI asks about.
- `apply --select <name>` and `preview --select <name>`, under `local`, `dev` and `remote` - cover a part of the plan: the atoms a key or a path selects, and every atom those require.
- `mcp` - a Model Context Protocol server on stdin and stdout, for an agent to read the project through. Its tools change nothing a plan manages.

## Architecture

```
lusid CLI ──spawn──> lusid-apply ──stdout: AppUpdate JSON──> TUI (ratatui)
                                 ──stderr: text lines ─────> stderr pane
```

`check` is the one command that starts no worker: it calls [`lusid_apply::check`](../lusid-apply/README.md#check) in this process ([`src/check.rs`](./src/check.rs)), which reads a plan and writes no stream.

`lusid-apply` ships the structured domain types ([`ResourceParams`](../resource), [`Resource`](../resource), [`Operation`](../operation), …) on the wire; the TUI folds them into [`AppView`](../apply-stdio) and lowers them to ratatui text through [`lusid-render`](../render).

## Reaching a machine

`local`, `dev` and `remote` differ only in how they reach the machine the worker runs on. Each is a way in: a type that meets the `Way` trait of [`src/reach.rs`](./src/reach.rs). A way stages lusid's own files on its machine and starts the worker, then gives back what it took.

| Way | The worker runs | Staged before it starts | Given back after it ends |
|---|---|---|---|
| `local` | as a child of `lusid` | in lusid's cache: the worker, and the change set of an apply held to one | that change set, removed |
| `dev` | in the machine's VM, over SSH | in the home of the VM's user: the worker, the plan's directory at its place in the project under `project/`, the change set of an apply held to one and, where the machine has secrets, the VM's own key and the secrets re-encrypted for it | the SSH session |
| `remote` | on the machine, over SSH | under `/var/lib/lusid`: the secrets re-encrypted for the machine's host key, the plan's directory at its place in the project under `project/`, the change set of an apply held to one and the worker | those secrets, that change set and the SSH session |

- Every way hands the worker the project's directory on the worker's machine as `--root`, and the plan file in it as `--plan`. The worker names a plan file by its location within the root, so a file has the same name by every way in: `plans/web.lusid` is `/var/lib/lusid/project/plans/web.lusid` on a remote machine. `Job::command` builds both words, and `Job::staged_plan_dir` says where the plan's directory goes.
- One function, `way_in` in [`src/reach.rs`](./src/reach.rs), says which way in a run of a machine takes, and `preview <machine>` and `apply <machine>` both call it. It is pure: the machine's entry, the `--dev` flag and this machine's hostname in, a way out.
  - With `--dev`: `dev`, whatever the entry holds.
  - An entry with a `remote`: `remote`, on every machine, the one it declares included. Its `hostname` is not read.
  - An entry with none: `local`, where its `hostname` is this machine's. Any other hostname is refused, with both hostnames (`ConfigError::NotThisMachine`), and nothing is reached.
- `local`, `dev` and `remote` before a verb name the way in outright, and run the same three functions the two verbs do: `cmd_local_apply`, `cmd_dev_apply` and `cmd_remote_apply`.
- One function, `run_worker`, runs a worker by any way in. Every command and every MCP tool that runs a worker starts it there.
- What the worker does with the plan is the run's `Mode`: an apply, a parse or a preview. It is one word of the worker's command line, the same by every way in.
- The part of the plan an apply or a preview covers is its `selection`: the names `--select` gave, and none for the whole plan. A preview's `Mode` holds it, and so does each `Approval` but a change set, which holds the selection of its own preview. `Job::command` hands each name to the worker as `--select`, and the worker works out what they cover.
- What approves an apply is its `Approval`: the worker's ask before each epoch, `--yes`, or a change set. A change set reaches the worker as a file. `Job::change_set_file` gives its bytes, the same by every way in, each way stages them where it stages its other files, and `Job::command` names the file to the worker as `--change-set`. It names the file the person handed over too, as `--change-set-name`, which is what the worker calls the change set where it refuses it: the staged copy may be gone by the time the message is read. Such an apply is watched where its renderer is the TUI, which alone can show an ask and answer it, and `Job::command` then starts the worker as `--watched`: it asks about a change the preview could not know, where a run nobody watches ends as one that needs approval. `src/change_set.rs` reads a change set out of the stream a `preview --json` wrote, which is what `apply --change-set` is handed.
- What a way gives back, it gives back however the worker ended.
- No way stages or gives back the record of a run. The worker keeps it itself, on its machine, in the state directory of the user it runs as: [`lusid-apply`](../lusid-apply/README.md#the-record) says where that is by each way in.
- The dev and the remote way take every step on their machine through a `Session`: an SSH session, or in a test a stand-in that records each step and starts a worker of its own. So their steps run in a test with no connection.
- A new way in is one more type that meets `Way`.

## `lusid.toml`

```toml
log = "info"

[machines.my-laptop]
hostname = "laptop"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./plans/laptop.lusid"
params = { extra_pkgs = ["ripgrep"] }
```

CLI flags and env vars (`LUSID_CONFIG`, `LUSID_LOG`) override the corresponding TOML keys.

The `lusid-apply` worker is baked into the binary at build time (see [`build.rs`](./build.rs) and [`src/embedded.rs`](./src/embedded.rs)) - no runtime path to configure.
