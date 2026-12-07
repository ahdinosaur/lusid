# The `system` object

`system` is the second argument every plan's `setup` function receives. In a run it's populated from runtime detection on the machine running apply - so plans can branch on hostname, OS, arch, or the current user. In a [`lusid check`](./cli.md#check), which reaches no machine, it is what the machine's entry in `lusid.toml` declares: see [In a check](#in-a-check).

```yaml
setup: (params, system) =>
  - module: "@resource/file"
    id: "zshrc"
    params:
      state: "linked"
      source: "./zshrc"
      path: system.user.home + "/.zshrc"
```

## Fields

```text
system
├── hostname        string         e.g. "my-laptop"
├── arch            string         "x86-64" or "aarch64"
├── os
│   ├── type        string         "linux" (only Linux today)
│   ├── linux       string         "debian" / "ubuntu" / "arch"
│   ├── debian      number         only when linux = "debian"; major version (12, 13, …)
│   ├── ubuntu      string         only when linux = "ubuntu"; "YY.MM" (e.g. "22.04")
│   └── (none)                     when linux = "arch" - Arch is rolling
└── user                           in a check: the entry's `user`, or no `user` at all
    ├── name        string         current user running apply
    ├── home        string         current user's $HOME
    └── primary_group string       primary Unix group
```

The shape is `non_exhaustive` - new fields may be added without breaking existing plans.

## Branching on OS

`system.os.linux` is a string you can match on to pick distro-specific resources. The exact conditional syntax is Rimu's - see [rimu.dev](https://rimu.dev). The simplest portable pattern is to read fields directly:

```yaml
setup: (params, system) =>
  - module: "@resource/file"
    id: "zshrc"
    params:
      state: "linked"
      source: "./" + system.os.linux + "/zshrc"   # ./debian/zshrc, ./arch/zshrc
      path: system.user.home + "/.zshrc"
```

## Where it's detected

| Field | How |
| --- | --- |
| `hostname` | `hostname` syscall via the `hostname` crate. |
| `arch` | Compile-time `cfg(target_arch)`. |
| `os.type` / `os.linux` / version | `/etc/os-release` on Linux, via the `etc-os-release` crate. Unknown distros error rather than silently defaulting. |
| `user.name` | `$USER` on Unix, else the name of the real uid's entry in the user database. `$USERNAME` on Windows. |
| `user.home` | `$HOME` on Unix, `$USERPROFILE` on Windows. Every run reads it, whether its plan does or not: a `$HOME` that is not set, is not unicode, is empty or is no absolute path ends the run, as failed with the kind `Environment`, by a message that names `HOME`. |
| `user.primary_group` | `getgid()` + NSS group lookup. |

## In a check

`lusid check` reaches no machine, so it detects nothing. A plan is given what the machine's entry in `lusid.toml` declares:

| Field | In a check |
| --- | --- |
| `hostname` | The entry's `hostname`. |
| `arch` | The entry's `arch`. |
| `os` | The entry's `os`. |
| `user` | The entry's [`user`](./lusid-toml.md#user), with the three fields as written. An entry that declares none gives the plan no `system.user`. |

- Nothing is read off the machine lusid runs on: not its hostname, its architecture or its OS, and not the user who runs the check.
- The entry's `remote.user` is the SSH login, and stands in for nothing: a worker reached over SSH runs as root.
- A plan that reads `system.user` for an entry that declares no `user` has a mistake, and the check places it at the read:

  ```
  [mistake] laptop (plan): plans/laptop.lusid:9:13: Failed to evaluate plan setup: The plan reads `system.user`, and no user is declared for the machine: its entry in `lusid.toml` has no `user`
  ```

- A run reads none of this from the entry: it detects its `system` on the machine, as [above](#where-its-detected). So a check and a run read the same plan alike only where the entry says what the machine is, and where its `user` is the user the worker runs as.

## Caveat

In a run, `system` reflects the machine running apply, not the target machine. For an apply on this machine these are the same; for `lusid apply <machine> --dev` it's the dev VM's view *during apply*; for an apply over SSH it's the remote target's view.

The fields on `lusid.toml`'s `[machines.<id>]` are the *declared* machine spec - what you want it to be. `system` is what apply observes at runtime. Usually they match, but a plan that mismatches its declared OS will see the actual one in `system`.
