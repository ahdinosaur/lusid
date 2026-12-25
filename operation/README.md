# lusid-operation

Concrete mutations that run on the target machine - `apt install`, `write file`, `git clone`. Operations are the leaves of the per-epoch causality tree applied by `lusid-apply`.

## `OperationType` trait

Every operation family implements [`OperationType`]:

- **`offline`** - what one operation does on a machine that is not booted, read from the operation alone (`Offline`). A worker that is told it is offline asks it of each `on_change` operation its run can fire, before any probe. An operation of a resource's change is never asked: its atom has answered. `Offline::NothingToDo` is for an operation that acts on what is running, where nothing runs: the run never starts it, and shows it as nothing to do.
- **`merge`** - coalesce same-family operations within an epoch. Package managers union their install sets; order-sensitive families (file, command, git) keep operations as-is.
- **`apply`** - start the operation and return `(completion_future, stdout_stream, stderr_stream)`. The caller drives all three concurrently so output streams live to the TUI.

## Privileged operations

`apt` and `pacman` wrap commands with `Command::sudo()`; `git` and `command` do not. When adding a family: only escalate when the tool actually needs root.

## A file's write and its mode

`FileOperation::Write` holds the mode its file is to be at, where the file's item declares one. With no `sudo` the file is then never at another mode: the bytes go into a sibling temp file its owner alone can read, which is set to the mode and renamed (`write_file_atomic_at_mode` and `copy_file_atomic_as` in `fs/src/lib.rs`). Under `sudo`, `install -m` is given the mode. GNU coreutils 9.7's `install` was watched to make a new file at the path, in place of one that is there, at `0600` while the bytes go in, and to set the mode after: so the file is never readable by more than its mode lets read it. A write with no mode is a copy at its source's permission bits, and under `sudo` at `0644`, or `0600` for a secret.

It holds the user and the group its file is to belong to too, where the item declares them. With no `sudo` the temp file is given them before its mode and before it is renamed (`give_what_may_be_given` in `fs/src/lib.rs`), so the file at the path is never the writer's first. Under `sudo`, `install` is given `-o` and `-g`, and makes the file root's at `0600` while the bytes go in, then gives it the owner and the mode, as watched with a FIFO for its source: GNU coreutils 9.7's `install -m 640 -o 2 -g 3`, run as root in a user namespace over a file owned by `1:1`, left it owned by `2:3`, and with `-o` a user that names nobody it refused and left the file as it was. A worker that is not root may give a file a group it is in and no other user, which coreutils' `chgrp` and `chown` were watched to do. So a write gives what it may: a name that names nobody on the machine, or an owner the kernel refuses with `EPERM`, is left as the write makes it, and the file's `user` and `group` atoms, which run after, fail and say why. A uid or a gid that a user namespace does not map, which the kernel refuses with `EINVAL`, is left so too with no `sudo`. Under `sudo` in such a namespace `install` refuses it, and the write fails.

## Streaming output

Process-spawning families (apt, pacman, command, git) expose the child's `ChildStdout` / `ChildStderr` directly. Non-process families (`file`) return `tokio::io::empty()`.

## Exit status

Every family that shells out starts its command with `spawn::spawn_checked`, or with `spawn::spawn_read` where it reads one exit as more than a failure, so a command that fails is an operation that fails. `src/spawn.rs` says what its future resolves to. One that passes its command's output on into streams of its own, since it runs more than one command or reads whether its command printed, starts it with `spawn::streamed` or `spawn::passed_on`.
