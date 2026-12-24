---
name: lusid-plans
description: Write a lusid plan and take it to a machine. Use when writing or changing a `.lusid` plan or a `lusid.toml`, or when checking, rehearsing, previewing or applying one.
---

# Lusid plans

A plan says what a machine should hold, and `lusid.toml` pairs each machine with its plan file. [example/](example/) is a small project that passes a check: [lusid.toml](example/lusid.toml), [web.lusid](example/web.lusid) and the file the plan copies.

## Write the plan

- **The syntax**: [docs/reference/plan-syntax.md](https://github.com/ahdinosaur/lusid/blob/main/docs/reference/plan-syntax.md).
- **The resource types, their params and the systems each is for**: the MCP tool `resource_types`, which answers for the lusid you run. With no MCP server: [docs/reference/resources.md](https://github.com/ahdinosaur/lusid/blob/main/docs/reference/resources.md).
- **A machine's entry**: [docs/reference/lusid-toml.md](https://github.com/ahdinosaur/lusid/blob/main/docs/reference/lusid-toml.md).

What goes wrong with no page to read:

- **Every item declares an `id`**, an operation inside `on_change` alone excepted. An `id` holds lowercase letters, digits and `-`, and starts with a letter or a digit.
- **A field lusid does not know is a plan error.** `require:` written for `requires:` stops the plan.
- **A plan file holds `name`, `version`, `params`, `setup` and `forget`, and any other key is a plan error.** `forgot:` written for `forget:` stops the plan. `forget` is a list of keys, as `"file:/etc/old.conf"`, beside `setup`: an apply drops each from the machine's managed set and leaves the thing as it is. It is how a thing lusid made is kept when its item goes, and the way through where a run is refused because its plan names nothing lusid made. A key an item still declares is refused there.
- **`requires` names an `id` or a key.** An entry with a `:` is a key, as `apt:nginx`, and names that atom wherever it is declared. Any other entry is the `id` of an item in the same plan file. `required_by` takes an `id` alone.
- **A `command` item needs an `is_installed`, which runs in every preview**, so it must only read. With none the plan is refused. It is split into words and run with no shell: for a pipe or `&&`, write `sh -c "..."`.
- **An upgrade item is kept in a plan file of its own**, under an entry of its own that writes a `set` of its own. In a machine's other plan it upgrades every package at each apply, and `--select` has no way to leave it out: [docs/guides/updating-a-machine.md](https://github.com/ahdinosaur/lusid/blob/main/docs/guides/updating-a-machine.md).
- **Nothing secret goes into `params`**, a machine's in `lusid.toml` or an item's. A machine's reach the worker's command line, which every user of the machine can read, and an item's are in the run's record. A secret is a file under `secrets/`, placed by `@resource/secret`: [docs/guides/secrets.md](https://github.com/ahdinosaur/lusid/blob/main/docs/guides/secrets.md).
- **A `linked` file or directory is refused by a run that is staged.** A run over SSH, and a rehearsal of an entry with a `remote`, reads a copy of the project that it removes at its end, so it ends as failed at the item, before it changes anything, and `lusid check` calls the item a mistake for such an entry. Use `sourced` there. The dev VM of an entry with no `remote` mounts the project where it stands, read-only, so `linked` holds in its rehearsal as on the machine: a program there that writes through the link fails, and a source that a symlink leads to outside the project is refused before the boot.
- **A run's user turns on how the machine is reached.** For an entry with a `remote` the worker runs as root, over SSH and in a rehearsal. For an entry with none it runs as whoever runs lusid on this machine, and in a rehearsal as the entry's `user`, whom the dev VM is made with as its login, or as the cloud image's user where the entry declares none. So under an entry with no `remote`, a file, a directory, a secret or a command that only root can write takes `sudo: true`. An apply whose worker is not root needs `sudo` whatever the plan marks, since it keeps the machine's managed set under `/var/lib/lusid/sets` as root: where `sudo` wants a password the run asks for it as it starts. On a terminal the TUI takes it in a box. Under the plain log, `--json` and the MCP tools nobody gives it: the run waits ten minutes for a person to attach on a terminal, with lusid's `runs` command and the run's name, holds the machine's one apply meanwhile, and then ends with nothing changed. So an agent applies alone only where `sudo` asks nothing, as on a server and in a dev VM whose login has no password. A preview and a parse need none for the set. A preview needs it for one thing beside the set, after a plan stopped naming a secret's file lusid made: it reads as root what lusid wrote of the secret.
- **A plan reads `system` from its machine's entry**, in a check and in a run alike: the `hostname`, `arch` and `os`, and the `user` where the entry declares one. A plan that reads `system.user` needs the entry to declare the user it is written for. The worker reads that user and does not act as it: [docs/reference/system.md](https://github.com/ahdinosaur/lusid/blob/main/docs/reference/system.md#where-it-comes-from).

## Take it to a machine

Five steps, by the commands or by the MCP tools:

1. **Check** the plan, with no machine reached.
2. **Rehearse**: apply it in the machine's dev VM, a local VM of the machine's shape.
3. **Preview** the machine. A preview gives a change set and its digest, and applies nothing.
4. **The operator approves** that change set.
5. **Apply** exactly that change set. Where the run stops short, go back to step 3.

Check, rehearse and preview freely. **An apply to a real machine always waits for the operator's yes to the change set it applies.**

### By the `lusid` verbs

```sh
lusid check web
lusid apply web --dev --yes
lusid preview web --json > preview.jsonl
lusid apply web --change-set preview.jsonl
```

- `web` is the machine's id in `lusid.toml`. `--config <path>` names a project that is not the working directory.
- **`--yes` approves every epoch unseen.** Give it only beside `--dev`, or beside `--root` in [a build](#a-build-into-a-root).
- **Step 4.** `preview.jsonl` holds the preview's events, a JSON object a line. The line before the last is the `ChangeSet` event: each atom's answer, the handlers that would fire, and the digest. Tell the operator each change, and wait for their yes. Or have them run `lusid apply web` at their own terminal, which previews, shows the whole preview and asks once.
- **Exit `3`**: the change set was not applied in full, as where the machine or the plan is not as it holds them. **Exit `4`**: a change the preview could not know needs approval. After either, preview again, show the operator what is new, and apply that change set.
- **A removal is a change the operator approves.** Where the plan stopped naming a file lusid made, the preview shows a `[would remove]` line for each such file that is there and is still what lusid wrote, and its `ChangeSet` event holds each under `removals`. The apply held to that change set deletes those files first, with nothing asked. Tell the operator each file that would be deleted, with the changes. A file that is no longer what lusid wrote is left, on a `[removal] would leave` line: tell the operator those too, since lusid stops tracking them. Never give `--yes` to a real machine yourself.
- Every flag and exit code: [docs/reference/cli.md](https://github.com/ahdinosaur/lusid/blob/main/docs/reference/cli.md).

### A build into a root

```sh
lusid apply web --root /mnt/image --yes
```

- `--root <dir>` applies the plan inside a root that no machine is booted from, such as the mounted root of an image, in place of the machine.
- **A build is free, as a rehearsal is.** It is no step of the loop above, and `plan_rehearse` builds into no root. Run one freely from a shell, with no yes of the operator's. It runs to its end, and held to a change set it applies a change the preview could not know and says so, where an apply to a machine would stop with exit `4`.
- **Releasing an image is the operator's.** A build that ran to its end approves nothing: wait for their yes before an image made from the root goes anywhere.
- Run it as root, as under `sudo`: entering a root takes root's privileges. A root is no sandbox, so build only into a root the operator handed you. No MCP tool builds into a root.

### By the MCP tools

`lusid mcp` serves them, for the project it is started in.

1. **Check.** No tool checks a plan. Run `lusid check web` where you have a shell. Where you have none, the rehearsal is what finds a mistake.
2. **Rehearse.** Call `plan_rehearse` with `machine`. It returns `run`, the name of the run it started.
   - **`run` is null**: no run started. Call again, until `run` is a name. A boot that failed is a tool error: tell the operator, and stop. A tool error that says to call again is none: call again.
   - Read the run with `run_events`, with `dev` set to true, from `0` and then from each `next`, until `ended` is set and `cut` is null.
   - An operation failed: read what it printed with `operation_output`, with `dev` set to true, and with the `operation` and the `seq` of its `OperationOutput` entry as `operation` and `from`. Give it `matching`, a text, for the lines that hold that text alone.
   - `vm` says how the VM stands: `booting`, or `waiting` where another VM's boot has the turn. Any call with `dev` set to true waits on the VM so, for up to 180 seconds. A reading tool then returns `vm` with null under each other key: call again until `vm` is `up`.
3. **Preview.** Call `plan_preview` with `machine`. It returns the change set and its `digest`.
4. **The operator approves.** Tell them each change, and wait for their yes.
5. **Apply.** Call `change_set_apply` with `machine` and `change_set`, the digest. It returns the run's name, and `run_events` reads the run.
   - The server asks a person on every call, with a form. The answer is the operator's, never yours.
   - A run whose `ended` has `how` as `failed` with `kind` as `not-as-approved`, or `how` as `needs-approval`, applied no change the operator did not see. Go back to step 3.
   - **A removal.** An entry of `plan_preview` whose `entry` is `removed` is a file lusid made that the plan stopped naming, and `change_set_apply` deletes it first. Tell the operator each such key in step 4: the server's ask lists the removals too. A file that is no longer what lusid wrote is no such entry: it is in the result's `would_be_left`, with why, and in no ask. Tell the operator each of those too: an apply leaves the file and lusid stops tracking it.

Beside the loop:

- `machines_list` gives the machines' ids.
- `plan_tree` gives each atom's key and path. `select`, on a rehearsal or a preview, takes those to cover a part of the plan.
- `runs_list` names the runs a machine keeps.
- `dev_run_cancel` tells a run in the dev VM to stop, and `run_cancel` one on the machine, which asks the operator. Neither cuts an operation that is out.
- Each tool's arguments and results: [docs/reference/cli.md](https://github.com/ahdinosaur/lusid/blob/main/docs/reference/cli.md#tools).
