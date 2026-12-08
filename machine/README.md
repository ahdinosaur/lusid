# lusid-machine

Declarative description of a lusid *target* machine.

Distinct from [`lusid-system`](../system): `System` describes the *current* host; `Machine` describes the *target*.

A `Machine` bundles its intended hostname, arch, OS, an optional `user` (the user a plan reads as `system.user`, in a check and in a run), an optional `remote = { host = "..." }` block (for SSH targets), and optional `MachineVmOptions` (cpu, memory, graphics - used by `--dev`).

A declared `user` is held to its rules as the entry is read from text (`UserError` in [`lusid-system`](../system)): its `name` and `primary_group` are not empty, and its `home` is absolute and spelled the one way a target path is (`is_one_spelling`, which `parse_target_path` in [`lusid-params`](../params) holds a plan's paths to). An entry outside them is refused by the key.
