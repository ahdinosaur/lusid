# The `system` object

`system` is the second argument every plan's `setup` function receives. It is what the machine's entry in `lusid.toml` declares: its `hostname`, its `arch`, its `os`, and its [`user`](./lusid-toml.md#user) where it declares one. A plan can branch on any of them. A [`lusid check`](./cli.md#check), a preview and an apply of one entry read the same `system`, by every way in: on this machine, in the dev VM, over SSH and inside a root. Nothing of it is detected on a machine.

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
│   ├── type        string         "linux", "macos" or "windows"
│   ├── linux       string         only when type = "linux"; "debian" / "ubuntu" / "arch"
│   ├── debian      number         only when linux = "debian"; major version (12, 13, …)
│   ├── ubuntu      string         only when linux = "ubuntu"; "YY.MM" (e.g. "22.04")
│   ├── (none)                     when linux = "arch" - Arch is rolling
│   ├── macos       number         only when type = "macos"; major version (14, 15, …)
│   └── windows     number         only when type = "windows"; the release (10, 11)
└── user                           the entry's `user`, or no `user` at all
    ├── name        string         the user's name
    ├── home        string         the user's home
    └── primary_group string       the user's primary Unix group; no such key for a Windows entry
```

The shape is `non_exhaustive` - new fields may be added without breaking existing plans.

## Branching on OS

`system.os.type` is `"linux"`, `"macos"` or `"windows"`. On a Linux, `system.os.linux` is a string you can match on to pick distro-specific resources. A macOS or a Windows entry's `system.os` holds no `linux` key, so a plan written for more than one system reads `system.os.type` first. The exact conditional syntax is Rimu's - see [rimu.dev](https://rimu.dev). The simplest portable pattern is to read fields directly:

```yaml
setup: (params, system) =>
  - module: "@resource/file"
    id: "zshrc"
    params:
      state: "linked"
      source: "./" + system.os.linux + "/zshrc"   # ./debian/zshrc, ./arch/zshrc
      path: system.user.home + "/.zshrc"
```

## Where it comes from

| Field | From |
| --- | --- |
| `hostname` | The entry's `hostname`. |
| `arch` | The entry's `arch`. |
| `os` | The entry's `os`. |
| `user` | The entry's [`user`](./lusid-toml.md#user), with its fields as written: three for a Linux or a macOS entry, and for a Windows entry the name and the home, with no `primary_group`. `lusid.toml` is refused as it loads where a name or a group is empty or the home is not spelled as a path of the entry's `os` is, so a plan reads no such user. An entry that declares none gives the plan no `system.user`. |

- Nothing is read off a machine in their place: not the hostname, the architecture or the OS of the machine lusid or its worker runs on, and not the user who runs either.
- The entry's `remote.user` is the SSH login, and stands in for nothing.
- A plan that reads `system.user` for an entry that declares no `user` has a mistake, placed at the read. A check says it so, and a preview or an apply ends with the same error, as a plan error:

  ```
  [mistake] laptop (plan): plans/laptop.lusid:9:13: Failed to evaluate plan setup: The plan reads `system.user`, and no user is declared for the machine: its entry in `lusid.toml` has no `user`
  ```

## What is held against the machine

- **The OS.** A preview or an apply compares the entry's `os` with the OS of the machine its worker runs on, read from `/etc/os-release` on Linux, from Apple's `sw_vers -productVersion` on a Mac, whose major version is the one compared, and on Windows from the version the system gives a program (`RtlGetVersion`), whose build says the release: 11 from build 22000 on, and 10 before it. Where they differ the run ends before any probe, as failed with the kind `Environment` and exit code 2, by a message that names both. A distro lusid does not know, or a reading of `sw_vers` it cannot take a major version of 11 or later from, ends the run the same way. A Windows Server, and a Windows that says another version than 10.0, is refused by the same reading: an entry declares neither. On Windows the comparison is made as on every system, by the worker [a `lusid` built for Windows starts](./cli.md#a-build-for-windows). A check reaches no machine, and compares nothing.
- **The hostname of an entry with no `remote`.** lusid refuses such an entry where its `hostname` is not this machine's, before any worker starts: see [How a machine is reached](./lusid-toml.md#how-a-machine-is-reached). The worker itself holds the hostname against nothing, so one entry can stand for many machines made from one image.
- **On Windows, the rights lusid was started with.** They are read off the worker's own process and say the run's [side](./lusid-toml.md#side): the machine's for an administrator's, and the user's for a standard user's. An entry's `side` that says the other is refused before the plan is read. No fact of `system` holds them, so a plan reads to the same items on either side.
- **Nothing else.** The architecture picks which worker is sent to a machine reached over SSH. The user is only read.

## The user is read, not acted as

`system.user` says who the plan is written for. It does not change who the worker runs as on a machine: whoever runs lusid for an entry with no `remote`, and root over SSH. What an item makes with no owner named is that user's. So is a `sourced` file or directory, whoever owns its source: over SSH the project is staged by the SSH user, and what is copied from it is root's. On Windows what an administrator's run made was the administrators' group's, on the one machine it was read on: Windows 11, in an administrator's session over SSH. Microsoft's pages do not settle who owns what an administrator's program makes.

Under [`--dev`](./cli.md#--dev) the worker is who the entry's own way gives. For an entry with a `remote` it is root. For an entry with none it is the declared user: root where that is root, and any other as the VM's login, which the VM is made with. For an entry with neither it is the user of the cloud image.
