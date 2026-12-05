# Apply modes

lusid has three ways to apply a plan, depending on where the target machine is. Each way has a `preview` beside its `apply`, which reaches the machine the same way, shows what the plan would change there, and changes nothing a plan manages: see [Preview first](#preview-first).

## Local

Apply to the host you're sitting at.

```sh
lusid --config ./lusid.toml local apply
```

lusid picks the entry in `lusid.toml` whose `hostname` matches `$(hostname)`. If no entry matches, it errors out.

Use this for the machine in front of you - laptop dotfiles, dev workstation, the box you're SSH'd into for a one-off change.

## Dev VM

Boot a local QEMU VM matching the machine spec, copy the plan in, apply over SSH.

```sh
lusid --config ./lusid.toml dev apply --machine my-server
```

The first run downloads a cloud image for the machine's `arch` + `os` combination (around 400 MB for Debian, 700 MB for Arch); subsequent runs reuse it. The VM persists between runs - re-applying with the same `--machine` reuses the same VM.

Open an interactive shell on the VM:

```sh
lusid --config ./lusid.toml dev ssh --machine my-server
```

This is the iteration loop: change your plan, `dev apply`, see what happens, repeat - without touching real hardware.

### Resources / prerequisites

You need QEMU and mkisofs installed locally - see [installation](../installation.md#for-dev-apply-local-qemu-vms).

## Remote

Apply over SSH to a real machine.

```toml
# lusid.toml
[machines.my-server]
hostname = "my-server"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./server.lusid"
remote = { host = "my-server.example.com" }
```

```sh
lusid --config ./lusid.toml remote apply --machine my-server
lusid --config ./lusid.toml remote ssh --machine my-server   # interactive shell
```

`remote` accepts:

- `host` (required) - the SSH target.
- `port` (default `22`).
- `user` (default `"root"`).
- `ssh_key` - path to the operator's SSH private key. Defaults to `~/.ssh/id_ed25519` if unset.

When `user` is not `root`, lusid wraps the remote `lusid-apply` invocation in `sudo -n`. The SSH user must have passwordless sudo configured - otherwise the apply blocks on a prompt and fails.

### Host-key verification

Trust-on-first-use against `~/.ssh/known_hosts`. The first connection pins whatever key the server presents (matching OpenSSH's `StrictHostKeyChecking=accept-new`). Subsequent connections refuse mismatches.

> **The first apply assumes the network path between you and the target is clean.** If there's any doubt - applying across the public internet, on captive Wi-Fi, to a fresh cloud VM - verify the target's `/etc/ssh/ssh_host_ed25519_key.pub` out-of-band and seed `~/.ssh/known_hosts` yourself before the first run.

## Preview first

Each way in has a `preview`, which takes what its `apply` takes, except the two flags that approve one, `--yes` and `--change-set`:

```sh
lusid --config ./lusid.toml local preview
lusid --config ./lusid.toml dev preview --machine my-server
lusid --config ./lusid.toml remote preview --machine my-server
```

A preview probes everything the plan manages and prints a digest that names the set of changes an apply would make, then each of those changes. It asks nothing and runs no operation.

- It reaches the machine as the apply does, so `dev preview` boots the VM, and `remote preview` connects over SSH and stages lusid's own files on the target.
- A probe reads the machine, with one exception: the probe of a `@resource/command` item runs the command its plan gives as `is_installed`. Write one that only reads.
- A change marked `follows a change` is a prediction. The thing was probed before an earlier change of the same plan was made, and an apply probes it again after that change.
- Add `--json` for a program: the change set is then an event of the stream on stdout.

The [CLI reference](../reference/cli.md#preview) has the output, the JSON and the exit codes.

### Apply what was previewed

Keep the stream a preview writes under `--json`, and hand it to the apply beside it:

```sh
lusid --config ./lusid.toml remote preview --machine my-server --json > preview.jsonl
lusid --config ./lusid.toml remote apply --machine my-server --change-set preview.jsonl
```

The change set in that file is the approval, so this apply needs neither a terminal nor `--yes`. It applies exactly what the preview found, and nothing else.

- The apply probes each epoch again, and applies it only where the machine is as the preview found it.
- Where it is not, the run stops before that epoch's first operation, says how the epoch differs from what was approved, and exits `3`. Earlier epochs stay applied. Preview again, and apply that change set.
- A change marked `follows a change` was a prediction, and a prediction that missed stops the run the same way. So a plan whose later epochs rest on earlier ones may take more than one round of preview and apply.
- An atom the preview lists as `[unknown]` could not be probed until an earlier item is applied. Where the apply finds that it would change, nothing approved it. In the terminal UI the apply asks about it, in the prompt it shows before an epoch. With no terminal UI, as in a pipe or under `--no-tui` or `--json`, nobody can answer, so the run ends before that epoch as one that needs approval, and exits `4`: preview again, and apply that change set.
- `--yes` beside `--change-set` is refused: it would approve what the change set does not hold.

An apply is approved in one of three ways, and the [CLI reference](../reference/cli.md#approving-an-apply) says what each approves:

- **The prompt before each epoch**, on a terminal: a yes approves the changes that prompt showed.
- **`--yes`**: every epoch is approved unseen, whatever it turns out to hold.
- **`--change-set <file>`**: the whole change set a preview gave is approved, and nothing else.

## Which one when

| Use case | Mode |
| --- | --- |
| Editing your own laptop's config | `local apply` |
| Iterating on a plan before deploying it | `dev apply` |
| Seeing what an apply would change, before it | `local preview` / `dev preview` / `remote preview` |
| Configuring a real server (cloud, homelab, SBC) | `remote apply` |
| Quick shell on the target | `remote ssh` / `dev ssh` |
| One-off CI run that applies to a fresh ephemeral box | `remote apply` |
| Applying exactly what was reviewed, with no terminal | `preview --json`, then `apply --change-set` |
