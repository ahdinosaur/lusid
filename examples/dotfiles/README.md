# lusid dotfiles example

A minimal dotfiles-style setup demonstrating `state: "linked"` for
`@resource/file` and `@resource/directory`.

## What it does

Run `lusid apply localhost` and the plan creates two symlinks under `$HOME`:

- `~/.zshrc` → `examples/dotfiles/files/zshrc`
- `~/.config/helix/` → `examples/dotfiles/files/helix/`

Edits to the source files in this repo show up immediately at the symlink
targets - no re-apply needed.

## `sourced` vs `linked`

`@resource/file` and `@resource/directory` both offer two ways to materialise a host-path source on the target:

| State | What it does | Use when |
| --- | --- | --- |
| `state: "sourced"` | Copies bytes (file) or the tree (directory) into `path`. Accepts `mode`/`user`/`group`. | The bytes need to live on the target independently - system configs, deployable artifacts, runs in a dev VM or over SSH. |
| `state: "linked"` | Symlinks `path` to `source`. No `mode`/`user`/`group`. | Editing config files in place - changes take effect without re-applying. The dotfiles ergonomic this example uses. |

## Running

First set `hostname`, `os` and `user` in `lusid.toml` to your machine's own and your own. The entry has no `remote`, so lusid refuses it where its `hostname` is not this machine's, and a run ends before it probes anything where its `os` is not.

```sh
lusid --config examples/dotfiles/lusid.toml apply localhost
```

The apply needs `sudo`, though nothing in the plan does: lusid keeps the machine's managed set, `/var/lib/lusid/sets/dotfiles.json`, as root. So the run authenticates to `sudo` as it starts, and asks for your password where `sudo` wants one: see [`set`](../../docs/reference/lusid-toml.md#set). lusid's own screen cannot take a password yet, so where your `sudo` asks, the apply ends with nothing changed: [A step that needs root](../../docs/reference/cli.md#a-step-that-needs-root) says what can give it. A user who may not use `sudo` is refused before anything is probed. A preview needs none.

The plan reads `system.user.home`, the home of the `user` the entry declares, so the symlinks land under that home. Nothing reads `$HOME`.

To ask whether the plan is sound without applying it:

```sh
lusid --config examples/dotfiles/lusid.toml check
```

A check reads the plan with the `user` that `lusid.toml` declares, and not with whoever runs it, as an apply does.

Back up any existing `~/.zshrc` or `~/.config/helix/` first - `linked` atomically replaces files and stale symlinks at `path`.

Why use lusid for dotfiles? You get dependency ordering, idempotent re-apply, and the same machinery as your system configs.
