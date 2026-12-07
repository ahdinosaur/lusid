# lusid-system

Runtime detection of the host machine.

`System` bundles hostname, CPU arch, OS (with distro + version on Linux), and current user - the same struct plans receive as the `system` argument to `setup(params, system)` (serialized through [`rimu-interop`](../rimu-interop)).

Contrast with [`lusid-machine`](../machine): `System` describes the *current* host; `Machine` describes the *target*.

A `System` need not be detected. `lusid check` reaches no machine and builds one from what a `Machine` declares, and its `user` is then optional: a system with none is given to a plan with no `user` key.

Detection covers:

- **Arch**: `cfg(target_arch)` → `X86_64` / `Aarch64`.
- **OS**: On Linux, parses `/etc/os-release` via `etc-os-release`; recognises Ubuntu / Debian / Arch. Unknown distros error rather than silently defaulting.
- **Hostname**: via the `hostname` crate.
- **User**: on Unix the name is `$USER`, else the real uid's entry in the user database, and the home is `$HOME`, refused by an error that names it where it is not set, is not unicode, is empty or is no absolute path. On Windows, `$USERNAME` / `$USERPROFILE`.

Types are `#[non_exhaustive]` where variant growth is expected, so adding a new OS variant is non-breaking.
