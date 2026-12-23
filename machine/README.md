# lusid-machine

Declarative description of a lusid *target* machine.

Distinct from [`lusid-system`](../system): `System` describes the *current* host; `Machine` describes the *target*.

A `Machine` bundles its intended hostname, arch, OS, an optional `user` (the user a plan reads as `system.user`, in a check and in a run), an optional `remote = { host = "..." }` block (for SSH targets), and optional `MachineVmOptions` (cpu, memory, graphics, and a password for the login - used by `--dev`). A key of `vm` it does not name is refused. A `login_password` is not empty and holds no control character or line break (`LoginPasswordError`), and is no secret.

A declared `user` is held to its rules as the entry is read from text, by the `os` the entry declares beside it (`DeclaredUser::on` and `UserError` in [`lusid-system`](../system)). Its `name` is not empty. Its `home` is absolute and spelled the one way a path of that system is (`is_one_spelling`, which `parse_target_path` in [`lusid-params`](../params) holds a plan's paths to, by the same `os`). An entry of a Linux or a macOS machine names a `primary_group` that is not empty, and a Windows entry names none. An entry outside them is refused by the key.

What an entry of `lusid.toml` says beside these is no part of a `Machine`: its plan, its set, its lock, and what it says of the machine's list, `listed` and `kinds`. [`lusid`](../lusid)'s `MachineConfig` holds those, and [`lusid.toml`](../docs/reference/lusid-toml.md) lists every key.
