# Quickstart

A minimal end-to-end walkthrough: write a plan, check it, apply it locally.

This assumes you've finished [Installation](./installation.md) and have `lusid` on your PATH.

## 1. Make a project

A lusid project is a directory with a `lusid.toml` and one or more `.lusid` plan files.

```sh
mkdir my-machine && cd my-machine
```

## 2. Declare the machine

Create `lusid.toml`:

```toml
[machines.workstation]
hostname = "dev"       # this machine's, as `hostname` prints it
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./dev.lusid"
set = "my-machine"     # the project's own name
```

Set `hostname` to whatever `hostname` prints on this machine, and `os` to its OS. This entry has no `remote`, so it is the machine lusid runs on: you name it by its id (`workstation` here), and lusid refuses it where its `hostname` is not this machine's. A run ends before it probes anything where the `os` is not the machine's. A plan reads all of the entry's facts as [`system`](./reference/system.md). Every entry names its [`set`](./reference/lusid-toml.md#set), the name of what lusid keeps on the machine: write the project's own name. One `lusid.toml` can describe many machines.

## 3. Write the plan

Create `dev.lusid`:

```yaml
name: "dev"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/apt"
    id: "tools"
    params:
      packages: ["curl", "git", "htop"]
```

This says: ensure `curl`, `git`, and `htop` are installed via `apt`. Plans are written in [Rimu](https://rimu.dev) - a small expression language. The `setup` function returns a list of items.

## 4. Check

```sh
lusid --config ./lusid.toml check
```

```
[sound] workstation: dev.lusid: 3 atom(s) in 1 epoch(s)
```

`check` reads the plan where you are and reaches no machine, so it works before the box exists. A mistake in the plan exits `1` with the plan file, the line and the column:

```
[mistake] workstation (plan): dev.lusid:5:5: ...
```

## 5. Apply

An apply as yourself needs `sudo`, whatever the plan holds: lusid keeps the machine's managed set as root, so the run authenticates to `sudo` as it starts. Where your `sudo` asks nothing, the apply runs. Where it wants your password the run asks for it, and lusid's own screen cannot take one yet: the apply ends with nothing changed, so until it can, run this step as root. See [`set`](./reference/lusid-toml.md#set) and [A step that needs root](./reference/cli.md#a-step-that-needs-root). A preview needs none.

```sh
lusid --config ./lusid.toml apply workstation
```

You'll see a live TUI. It first previews the plan: it observes current state, computes the changes and shows them all, with nothing applied. On a fresh machine the footer then asks `Apply this change set?`. Press `↵`, and the TUI shows the apt install as it runs. Press `q` to leave once it is done.

## 6. Re-apply

```sh
lusid --config ./lusid.toml apply workstation
```

Same plan, second time: the preview finds nothing to change, so lusid asks nothing and applies nothing. Press `q` to leave. Re-applying is always safe - lusid only runs operations needed to close the gap between current state and what you declared.

## What just happened

1. lusid loaded `dev.lusid`, evaluated `setup(params, system)`, and got back a list of resources.
2. Each resource probed the system (`dpkg -l curl` etc.) to find current state.
3. lusid diffed current vs. desired - first run had three missing packages.
4. The three diffs merged into one `apt install curl git htop` operation.
5. You approved that change, and the operation ran with its stdout streamed back to the TUI.

## Next

- Try the [runnable examples](../examples/) - nginx cluster, Arch desktop, dotfiles.
- Learn the **[Plan structure](./concepts/plans.md)**.
- Add **[dependencies between resources](./concepts/dependencies.md)**.
- Apply to a **[VM or remote machine](./guides/apply-modes.md)**.
