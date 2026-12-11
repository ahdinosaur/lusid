# lusid-system

What a plan reads of a machine, and how a fact is read off the machine lusid runs on.

`System` bundles a hostname, a CPU arch, an OS (with distro + version on Linux) and a user: the struct plans receive as the `system` argument to `setup(params, system)` (serialized through [`rimu-interop`](../rimu-interop)).

A `System` is never detected. It is built from what a [`Machine`](../machine) declares, the machine's entry in `lusid.toml`, for a check and for a run alike: the worker of a run is handed it as `--system`. Its `user` is optional: a system with none is given to a plan with no `user` key.

Three facts can be read off this machine, each for a check of lusid's own and never for a plan:

- **Arch**: `cfg(target_arch)` → `X86_64` / `Aarch64`. It picks the worker embedded for this machine.
- **OS**: On Linux, parses `/etc/os-release` via `etc-os-release`; recognises Ubuntu / Debian / Arch. Unknown distros error rather than silently defaulting. On a Mac, runs Apple's `/usr/bin/sw_vers -productVersion` and keeps the major version, 11 or later; a reading it cannot parse is an error that names it. A run's worker holds the declared OS against it.
- **Hostname**: via the `hostname` crate. `lusid` holds it against an entry with no `remote`.

No user is read off a machine.

Types are `#[non_exhaustive]` where variant growth is expected, so adding a new OS variant is non-breaking.
