# Files and directories

`@resource/file` and `@resource/directory` both materialise something from a source on your machine onto the target. They support two states for *how* that materialisation happens - `sourced` and `linked` - plus `present` and `absent` for the simple cases.

## `sourced` - copy the bytes

```yaml
- module: "@resource/file"
  id: "nginx-conf"
  params:
    state: "sourced"
    source: "./config/nginx.conf"
    path: "/etc/nginx/nginx.conf"
    mode: 0o644
    user: "root"
    group: "root"
```

- **What happens.** lusid reads `source` from your machine and writes the bytes to `path` on the target, atomically.
- **Drift.** Edits to `source` only propagate on the next apply.
- **Mode / owner.** Optional `mode` / `user` / `group` fields. With no `user` and no `group` the file is owned by the user the worker runs as: you on this machine, root over SSH. With no `mode` it has the permission bits of `source` on your machine, and with one it is written at that mode. Under `sudo: true` it is root's, with mode `0644` where the item names none. The [resource reference](../reference/resources.md#resourcefile) has the whole of it, and what differs for a directory.
- **Use when.** The bytes need to live on the target independently of your filesystem - system configs, deployable artifacts, anything you'd apply over SSH, or in the dev VM of a machine reached over SSH, where the operator's machine isn't reachable from the target.

For directories, `sourced` recursively copies the tree, and a link in the tree is copied as a link.

For a Windows machine a `sourced` file or directory takes no `mode`, `user` or `group`, and a source tree that holds a link is refused as the plan is read: see [On Windows](../reference/resources.md#on-windows).

## `linked` - symlink to the source

```yaml
- module: "@resource/file"
  id: "zshrc"
  params:
    state: "linked"
    source: "./dotfiles/zshrc"
    path: system.user.home + "/.zshrc"
```

- **What happens.** lusid creates a symlink at `path` pointing to `source`. Not for a Windows machine: lusid makes no link there, and the plan's read refuses the item.
- **Drift.** Edits to `source` show up immediately - no re-apply needed.
- **Mode / owner.** Refused. Linux symlinks don't have meaningful permissions of their own, and chmod / chown via the link would silently mutate the source file in your repo.
- **Use when.** You're editing config files in place and want changes to take effect without re-applying. The classic dotfiles ergonomic.

The same applies to `@resource/directory` with `state: "linked"`.

A link needs its source to stay where it is, so `linked` is for a machine lusid runs on: an entry with no `remote`. Its [dev VM](./apply-modes.md#dev-vm) mounts the project at the same path, so the link holds in a rehearsal too. The mount is read-only, so a program in the VM that writes through the link fails there, where on the machine itself it writes.

A run over SSH, and a run in the dev VM of an entry with a `remote`, reads a copy of the project that it removes at its end, so a link into it would lead to nothing. Such a run refuses a `linked` item: it ends as failed before it probes or changes anything, with an error that names the item's `path`, points at its `source` in the plan file and says to use `sourced`. [`lusid check`](../reference/cli.md#check) calls the item a mistake for an entry with a `remote`, with no machine reached.

## Source validation

Both `sourced` and `linked` validate at plan-load time (before any resource probes the target) that:

- `source` exists on the operator's machine.
- It has the expected type - regular file for `@resource/file`, directory for `@resource/directory`.

This catches typos and stale paths up front, with a diagnostic pointing at the offending line in your plan source.

## `present` and `absent`

For files/directories you don't need to source:

```yaml
- module: "@resource/file"
  id: "myapp-config"
  params:
    state: "present"
    path: "/etc/myapp/config"
    mode: 0o600
    user: "myapp"
    group: "myapp"
```

`present` ensures the path exists with the given attributes. `absent` removes it.

A `present` directory can also be held to a list of entries with `keep_only`: every entry the list does not name is removed. See the [resource reference](../reference/resources.md).

## Sourced vs. linked: when to use what

| Situation | State |
| --- | --- |
| Dotfile you edit daily | `linked` |
| System config you commit to a repo | `sourced` |
| Dotfile rehearsed in the dev VM of an entry with no `remote` | `linked` |
| Anything applied over SSH, or in the dev VM of an entry with a `remote` | `sourced`: `linked` is refused there |
| Config for a binary running with stricter perms than your editor | `sourced` |

If you're not sure, `sourced` is the safer default - it works in every apply mode and the file on the target is a regular file with whatever mode you set.

`linked` is the right call when you want the dotfiles ergonomic: change a file in your repo, the change is live immediately.

## See also

- [The `dotfiles` example](../../examples/dotfiles/) - a minimal `linked` setup for `~/.zshrc` and `~/.config/helix/`.
- [Resource reference](../reference/resources.md) - full param schemas for `@resource/file` and `@resource/directory`.
