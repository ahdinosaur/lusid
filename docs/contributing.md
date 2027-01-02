# Contributing

How the codebase fits together, for people working on lusid itself.

For end-user docs, see [the index](./README.md).

## Workspace layout

lusid is a Cargo workspace. The crates split by responsibility:

### Pipeline

| Crate | What it does |
| --- | --- |
| [`plan`](../plan/) | Loads `.lusid` files, evaluates Rimu, produces a tree of typed `ResourceParams`. |
| [`params`](../params/) | Param schema + the typed parser used at the resource boundary. |
| [`resource`](../resource/) | Resource types: params → atoms → state → change → operations. |
| [`operation`](../operation/) | Concrete mutations that run on the target. |
| [`causality`](../causality/) | Dependency ordering - `compute_epochs` flattens a tree into topological layers (Kahn). |
| [`tree`](../tree/) | Generic `Tree` and arena-backed `FlatTree` types. |
| [`lusid-apply`](../lusid-apply/) | Pipeline orchestrator. Loads a plan, runs the pipeline, streams JSON `AppUpdate`s on stdout. |

### CLI

| Crate | What it does |
| --- | --- |
| [`lusid`](../lusid/) | User-facing CLI. Reads `lusid.toml`, spawns `lusid-apply`, renders progress in a ratatui TUI. |
| [`apply-stdio`](../apply-stdio/) | Shared wire protocol between `lusid-apply` and the TUI. |
| [`render`](../render/) | Lowers structured domain types to ratatui text or plain strings. |
| [`config`](../lusid/src/config.rs) | `lusid.toml` schema. |

### Targets

| Crate | What it does |
| --- | --- |
| [`vm`](../vm/) | Local QEMU VMs for `--dev`. |
| [`ssh`](../ssh/) | Async SSH client (russh-based) for runs in a dev VM and over SSH. |
| [`machine`](../machine/) | Declarative target-machine description. |
| [`system`](../system/) | What a plan reads of a machine (hostname, arch, OS, user), as its entry declares it. |

### Plumbing

| Crate | What it does |
| --- | --- |
| [`ctx`](../ctx/) | Shared runtime context (root path, XDG dirs, HTTP client). |
| [`cmd`](../cmd/) | Thin wrapper over `tokio::process::Command` with sudo / stdio routing. |
| [`fs`](../fs/) | Async filesystem helpers with rich errors. |
| [`http`](../http/) | HTTP client for fetching remote artifacts. |
| [`store`](../store/) | Abstract content store for bytes referenced by a plan. |
| [`rimu-interop`](../rimu-interop/) | Rust ↔ Rimu value bridge. |
| [`secrets`](../secrets/) | Age-encrypted secret loading + the `@resource/secret` machinery. |

Each crate has its own README with a fuller orientation.

## Reading order

For someone new to the codebase, [`AGENTS.md`](../AGENTS.md) at the repo root has a "Reading order" section pointing at the most useful files. Briefly:

1. `lusid-apply/src/lib.rs` - pipeline overview.
2. `plan/src/lib.rs` - how a `.lusid` becomes a tree.
3. `params/src/lib.rs` - schema and validation.
4. `causality/src/epoch.rs` - Kahn's algorithm in lusid form.
5. `lusid/src/tui/mod.rs` - TUI rendering.

## Pipeline summary

```
lusid CLI
  │ spawn
  ▼
lusid-apply
  │ 1. plan()                                   → PlanTree<ResourceParams>
  │ 2. ResourceParams::resources()              → tree of Resource atoms
  │ 3. Resource::state(ctx) (async, per leaf)   → tree of (Resource, State)
  │ 4. Resource::change(state)                  → tree of Option<Change>
  │ 5. Change::operations()                     → tree of Operation
  │ 6. compute_epochs()                         → Vec<Vec<Operation>>
  │ 7. per epoch: merge + apply (stream output)
  ▼
a reader           - the TUI (ratatui), the plain log, --json or an MCP tool
```

Each phase emits start / per-node / complete events as newline-delimited JSON on stdout. The TUI and the plain log fold them into a view and render it, `--json` passes them on to `lusid`'s stdout, and an MCP tool that runs a worker reads them itself.

## Project conventions

(Cribbed from [`AGENTS.md`](../AGENTS.md) - read it for the full set.)

### Coding style

- Error handling: `thiserror` + rich enums, no `anyhow`-style catchalls.
- Many crates use `displaydoc::Display` - follow that pattern.
- Blank line between error enum variants.
- Prefer small pure functions.
- Keep public APIs conservative - add new types/functions before changing signatures.
- Import order: std, external crates, internal `lusid_*` crates, within crate (`crate::` / `self::` / `super::`), blank line between groups.

### Spans are load-bearing

Most errors carry a `Spanned<T>` or embed a `Span` so diagnostics can point at the offending plan line. When adding parsing or validation:

- Preserve spans.
- Prefer `Spanned<Error>` over bare `Error` for value-attributable failures.

### Causality IDs must be unique

`compute_epochs` fails on duplicate IDs across leaves/branches. No id in a planned tree is random, so two runs of one plan give the same tree. Code that gives a node an id scopes it by the item's path (see `map_plan_subitems` and `SubItemScope` for the pattern).

### Stdout JSON protocol

`lusid-apply` writes only newline-delimited `AppUpdate` JSON to stdout. Tracing goes to stderr. Don't print human-readable text to stdout from apply. `--notices` prints text there: it starts no run, and its notices are all it prints.

`lusid --json` passes that stream on as its own stdout, so the same holds for `lusid` under the flag: nothing but the worker's lines on stdout, and its log on stderr. The stream opens with its version and numbers its lines: see [`apply-stdio`](../apply-stdio/README.md).

### Privileged operations

Anything that needs root wraps its command in `Command::sudo()`. Only escalate when the underlying tool actually needs it (`apt`, `pacman` - yes; `git`, `command` - no, unless the user asks).

### Comments

- Default to no comments. Add one only when the WHY is non-obvious.
- Don't reference time-bound context ("added for X", "the old way was Y") - that rots.
- `Note(cc): xxx` for observations preserved without an action.
- `TODO(cc): xxx` for things we should change later.

## Adding a new resource

1. New module under `resource/src/resources/`.
2. Implement `ResourceType` for a zero-sized marker (`struct MyResource;`).
3. Give its atoms a [key](./reference/resources.md#keys) in `ResourceType::key`, with a test beside it that holds the key of each kind of atom the type makes. [`resource/README.md`](../resource/README.md) says what goes into one.
4. Derive `PartialEq` and `Eq` on its atom, with a test that holds when two atoms of one key [agree](./reference/resources.md#two-items-one-key).
5. Say when its atom [cannot be probed yet](./reference/resources.md#probes-a-preview-cannot-make-yet) in `ResourceType::cannot_probe_yet`, with a test for each case in which it says so. [`resource/README.md`](../resource/README.md) says what the answer is read from.
6. Add a variant to each of `ResourceParams`, `Resource`, `ResourceState`, `ResourceStateError`, `ResourceChange` in `resource/src/lib.rs`.
7. Thread it through the match arms in `resource/src/lib.rs`, `Resource::key` and `ResourceStateError::cannot_probe_yet` among them.
8. Register the module in `plan/src/resource.rs` so plans can reference `@resource/<id>`.
9. Document it in [`docs/reference/resources.md`](./reference/resources.md), with its row in the table of keys, in the table of what two atoms compare, and in the table of what each probe does where what it rests on is not there.

If the resource needs new operation types, follow the same pattern in `operation/`.

## Build / test

```sh
cargo build
just test
cargo clippy --workspace -- -D warnings
cargo fmt --all
just licenses
```

`just test` runs the whole suite. It builds `lusid-apply` for your machine alone, embeds it in the `lusid` under test, then runs the workspace's tests under [nextest](https://nexte.st), with any arguments you add passed to `cargo nextest run`, and the doctests under `cargo test --doc`. It needs no cross compiler, and it needs `cargo-nextest`, as the [README's prerequisites](../README.md#development) say. The recipe's comment in the `justfile` says why each test runs in a process of its own.

The tests under `lusid/tests/main/` are one test program, a module per file. They run the built `lusid` binary over a scratch project in a temp dir, so they need that worker. Run outside `just test` they fail and say so, since a worker staged in `./embed/` may be older than the code.

### CI

A push to `main` and a pull request run [`ci.yml`](../.github/workflows/ci.yml) on GitHub's hosted runner for Ubuntu 24.04, a job for each of `cargo check`, `just test --profile ci`, `just licenses`, `cargo fmt --all -- --check` and `cargo clippy`.

A test that needs root, a second user or a mount of its own gets it in a user namespace, with `unshare`, where the suite is not root. Ubuntu 24.04 denies a program with no AppArmor profile every capability in a user namespace it makes, so those tests fail there. The job `Test` lifts the restriction on its runner first, with `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`. The same line does it on a machine of your own, until it boots again: [Ubuntu's release notes](https://discourse.ubuntu.com/t/ubuntu-24-04-lts-noble-numbat-release-notes/39890), "Unprivileged user namespace restrictions", say what the restriction is for.

The profile `ci`, in `.config/nextest.toml`, goes on after a test fails, and writes a report of the run. Where that run is red, `.github/failed-tests.py` writes the failed tests as annotations of the job: an error names each one, and a notice holds each thing they said as they failed. The script's head says how the two are read together, what GitHub keeps of them, and what is in the job's log alone. The job runs the script's examples first, as `python3 -B -m doctest .github/failed-tests.py` does.

Only someone signed in to GitHub reads a job's log. Anyone reads its annotations, from GitHub's API:

```sh
curl -fsS 'https://api.github.com/repos/ahdinosaur/lusid/actions/workflows/ci.yml/runs?branch=main&per_page=1' | jq '.workflow_runs[0] | {id, head_sha, conclusion}'
curl -fsS 'https://api.github.com/repos/ahdinosaur/lusid/actions/runs/<run id>/jobs' | jq '.jobs[] | {id, name, conclusion}'
curl -fsS 'https://api.github.com/repos/ahdinosaur/lusid/check-runs/<job id>/annotations' | jq -r '.[] | .title, .message'
```

### Licenses and notices

`just licenses` holds two things, and CI runs it. It needs [`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny) and `jq`: `cargo install cargo-deny --version 0.20.2 --locked`, the release CI takes.

- **Every package a build of lusid takes is under a license `deny.toml` allows.** That is each package of any system and any feature, and those of the tests. One that is not fails the check, by its name. A license is added to the list only once it is read to let lusid ship the package, in the change that brings the package. A package that `Cargo.lock` names and no build takes is not read.
- **Each binary's notices are what the lock gives.** `lusid notices` and `lusid-apply --notices` print `lusid/notices.txt` and `lusid-apply/notices.txt`, which `notices.sh` writes: what the binary is made from on any system lusid is built for, and the license files of those packages. The check writes both again and fails where a committed one differs.

So a change to `Cargo.lock`, to `rust-toolchain.toml` or to `notices/` is followed by `just notices`, and the two files go in the same commit.

`notices.sh` picks no license and recognizes no text: it copies the files a package ships whose names say a license, a notice or its authors, and each line of copyright any of its files holds. It refuses a package that ships no such file, by name. The license is then fetched from the package's repository and kept under `notices/`, in a directory named for the package and its version. The words of a notice in a source file are not found either, and are kept there by hand. [`notices/README.md`](../notices/README.md) says how to look for one, how to add one, and where each kept file is from.

### On a Mac

A Mac's build of `lusid` holds the local mode alone, and two recipes build and test it:

```sh
just build-here
just test
```

`just build-here` builds `lusid` in release with the one worker of this machine embedded, and needs no cross compiler. `just test` is the same recipe as on Linux.

A test that rests on what Linux alone has, such as a user namespace or `/proc`, is not built on a Mac: it carries `#[cfg(target_os = "linux")]`, under a comment that says what it rests on. A test of code a Mac's build leaves out carries that code's condition, which is `#[cfg(target_os = "linux")]` too. `git grep -n -B2 -e 'cfg(target_os = "linux")'` lists both. No test is skipped at run time. [`AGENTS.md`](../AGENTS.md), "Testing", has the rule.

No push runs anything on a Mac: CI on a push is Linux alone. A change is proven on a Mac by those two recipes run on one, reached over SSH from the machine the work is done on:

```sh
ssh <mac> 'mkdir -p <scratch>/lusid'
rsync -a --delete --exclude target/ ./ <mac>:<scratch>/lusid/
ssh <mac> 'cd <scratch>/lusid && RUSTFLAGS=-Dwarnings just build-here && RUSTFLAGS=-Dwarnings just test'
```

- `<mac>` is the Mac as `ssh` names it, and `<scratch>` a directory there of the run's own, removed once the work is done.
- The copy is the checkout as it stands, uncommitted work included, so a fix is tried on the Mac before it is committed.
- `RUSTFLAGS=-Dwarnings` fails the build on a warning of the compiler's, as CI does on Linux.
- The Mac holds the toolchain `rust-toolchain.toml` pins, `just`, `cargo-nextest` and Homebrew, from 5.1.13 on and with a `jq` it finds, as [`@resource/brew`](./reference/resources.md#resourcebrew) says. Two tests read the Mac's own Homebrew, one for its version list and one for what waits, with `brew list --versions --json`, `brew list --versions` and `brew outdated --json=v2`: they install and upgrade nothing, and fail by `brew`'s name on a Mac without it. A Mac whose `stable` is the pinned release, with no toolchain of that name, runs both recipes under `RUSTUP_TOOLCHAIN=stable`, so that rustup installs nothing there.
- `just test --no-fail-fast` runs every test past the first that fails, which lists every failure of a first run.

A green run proves that `lusid` and its worker build for a Mac with no warning of the compiler's, and that every test built there passes on that Mac. It applies no plan to it, and the tests leave nothing under the user's `~/Library/Application Support/lusid` or `~/Library/Caches/lusid`.

The workflow [`macos.yml`](../.github/workflows/macos.yml) runs the same two recipes on GitHub's hosted runner for macOS 15, which is arm64. It is started by hand, and no proof rests on it:

- On GitHub: the repository's Actions tab, the workflow "macOS", "Run workflow", on the branch to test.
- With the `gh` CLI: `gh workflow run macos.yml --ref <branch>`, then `gh run watch`.

GitHub starts a workflow by hand only once its file is on the default branch, so `macos.yml` is on `main` before its first run.

### On Windows

`lusid` and its worker build for Windows, and two recipes build and test them, the same two as on a Mac:

```powershell
just build-here
just test
```

Each has a Windows form in the `justfile`, under `[windows]`, beside the form for Linux and a Mac, under `[unix]`:

- **A recipe's lines are PowerShell's on Windows** (`set windows-shell`). `just` runs a recipe with `sh` unless it is told another shell, and Git for Windows puts no `sh` on the `PATH` by default: there `just` 1.42.4 ends with "could not find the shell". PowerShell is Windows's own, `powershell.exe` under its `System32`.
- **`just build-here`** gives `.\target\release\lusid.exe`, with the one worker of this machine embedded. Its second line takes `LUSID_APPLY_BINARIES_DIR` out of cargo's environment and names the worker cargo built, as `env -u` does in the other form.
- **`just test`** runs the tests of the whole workspace but `lusid-ssh` and `lusid-vm`, which no build for Windows holds, then the doctests. Extra arguments go to `cargo nextest run`, as on every system.
- The recipes of [the windows example](#the-windows-example) are for Windows alone. Every other recipe of the `justfile` is written for `sh`, and is for Linux or for a Mac.
- **A service to try a [`windows-service`](./reference/resources.md#resourcewindows-service) item with** is `cargo build --release -p lusid-operation --example lusid-test-service`, which gives `.\target\release\examples\lusid-test-service.exe`: a program that runs as a service and does nothing else. No test of the suite makes a service, and [the windows example](#the-windows-example) makes one that it never starts. So a change to how that type starts or stops a service is tried by hand, in an administrator's session, with a plan that makes a service from that program under a name that says it is a test, and takes it back.

A `lusid` built for Windows holds the local mode alone: `lusid check` reads a project's plans there, `preview` and `apply` start a run on the machine, which goes on without `lusid`, and `lusid runs` lists and shows the records a worker kept. [The CLI reference](./reference/cli.md#a-build-for-windows) says what it does with each command. A worker a standard user starts, through `lusid` or by hand, previews and applies a plan of files, directories, [registry values](./reference/resources.md#resourceregistry) of the user's own hive, [scheduled tasks](./reference/resources.md#resourcescheduled-task) of the user's own and [winget packages](./reference/resources.md#resourcewinget) of the user's own, keeps the run's record under `%LOCALAPPDATA%\lusid\state\runs` and the user's set under `%LOCALAPPDATA%\lusid\state\sets`, and lists and shows its records, as `--list-runs` and `--show-run`. One an administrator starts applies the items marked `sudo: true`, each [`user`](./reference/resources.md#a-user-on-windows) and each [`windows-service`](./reference/resources.md#resourcewindows-service), and keeps the machine's set under `%ProgramData%\lusid\sets`. A `file`, a `directory`, a `registry` value, a `scheduled-task`, a `user`, a `windows-service`, a `winget` package and a [`winget-upgrade`](./reference/resources.md#resourcewinget-upgrade) item are for Windows, and an item of another type is a mistake at that item. A run that reaches a piece with no Windows case ends with a refusal that names it, and exits non-zero. A preview that would write a lock ends with "lusid has no Windows case of a machine's lock read off the machine yet".

Each piece that rests on Unix is left out of the build, and refuses by name where a run would reach it. [`AGENTS.md`](../AGENTS.md), "Reaching a machine", says how such a piece is written.

A Windows machine needs, before the first build, the tools below. [How to install lusid on Windows](./installing-on-windows.md) says how to install each but `cargo-nextest`:

- `rustup`, which installs the toolchain `rust-toolchain.toml` pins as the first `cargo` runs.
- Microsoft's C++ build tools with a Windows SDK. Four crates under the worker build with them: `psm` is assembled by its `ml64.exe`, and `stacker`, `aws-lc-sys` and `libsqlite3-sys` are compiled by its `cl.exe`. `aws-lc-sys` takes its assembly from the objects it ships, so it needs no NASM. `libsqlite3-sys` is the SQLite that `rusqlite` 0.44.0 carries, compiled in, with which a [`winget-upgrade`](./reference/resources.md#resourcewinget-upgrade) item's probe reads winget's index.
- `just`, and `cargo-nextest`, as the [README's prerequisites](../README.md#development) say.
- `git`, which the tests of the `git` type run, and the tests of a command that is given its stdin.
- `winget`, which comes with Windows 11, with its own source in reach. Five tests read the machine's own winget and install nothing:
  - Three are of the worker's suite: one asks it for a package no source holds, one for thirty such packages at once, and one reads its [version list](./reference/cli.md#the-versions-before-and-after), with `winget dscv3 package --export`.
  - Two are of `lusid-resource`'s, each in a module named `windows_tests`, for the probe of a [`winget-upgrade`](./reference/resources.md#resourcewinget-upgrade) item. One reads the machine's own copy of winget's index and holds that it names `Microsoft.AppInstaller` (`resource/src/resources/winget_upgrade/index.rs`). One makes the probe of the user's scope (`resource/src/resources/winget_upgrade.rs`). They need Windows PowerShell, which is Windows's own.
  - No test starts a `winget upgrade`.
  - A test's `winget` may start in the same millisecond as another test's, or as one of another checkout's suite on the machine, and then ends having read nothing. The four that start a `winget` each [start such a `winget` again](./reference/resources.md#resourcewinget), so they stand through it. The preview of thirty packages can meet it by itself: its worker starts thirty `winget` together.
  - A test's `winget` may also read while another `winget` of the same user brings winget's source up to date, and may then exit with 0x80071130. The four start such a `winget` again too, five starts at most, which was enough for each deployment a machine gave. It takes a source that is due, with a newer package of it to install, so most runs of the suite meet none, and no test can order one.

A test that rests on what Unix alone has, such as a link, a mode, an owner or `sh`, is not built on Windows: it carries `#[cfg(unix)]`, under a comment that says what it rests on. One that rests on Linux alone carries `#[cfg(target_os = "linux")]`, and is not built there either. No test is skipped at run time. To read the marks:

- A helper that only such tests call carries the same mark.
- A module whose every test rests on one thing is marked once, on its `mod` line in the suite's `main.rs`.
- What only a build for Windows does has its tests under `#[cfg(windows)]`, most in a module named `on_windows` or `windows_tests`.
- Which modules of the two suites that run a built binary a build for Windows holds, what each holds and which tests it marks is in the head comment of each suite's `main.rs`: [the worker's](../lusid-apply/tests/main/main.rs) and [the `lusid` binary's](../lusid/tests/main/main.rs).
- `git grep -n -B6 -e 'cfg(unix)' -e 'cfg(all(test, unix))' -e 'cfg(target_os = "linux")'` lists every such mark, and a test's reason is in the lines above it.
- [`AGENTS.md`](../AGENTS.md), "Testing", has the rules for writing a test.

No push runs anything on Windows. A change is proven there by the two recipes run on a Windows machine, reached over SSH from the machine the work is done on. The commands below are for a machine whose SSH server starts PowerShell, which joins commands with `;`. Windows's own default there is `cmd.exe`, which does not take them as written:

```sh
ssh <windows> 'New-Item -ItemType Directory -Force <scratch>\lusid | Out-Null'
tar -cf - --exclude target --exclude .git . | ssh <windows> 'tar -xf - -C <scratch>/lusid'
ssh <windows> 'cd <scratch>\lusid; $env:RUSTFLAGS = "-Dwarnings"; $global:LASTEXITCODE = 1; just build-here; if ($LASTEXITCODE -eq 0) { just test }; exit $LASTEXITCODE'
```

- `<windows>` is the machine as `ssh` names it, and `<scratch>` a directory there of the run's own, removed once the work is done.
- The copy is the checkout as it stands, uncommitted work included. `tar` leaves on the machine a file that was removed here, so remove it there by name.
- `$global:LASTEXITCODE = 1` comes first, since PowerShell sets no code where `just` is not there to start, and an `exit` of none is 0: read on Windows 11, the line without it gave `ssh` the exit status 0 over a program that was not there.
- `$env:RUSTFLAGS = "-Dwarnings"` fails the build on a warning of the compiler's, as CI does on Linux. A build for Windows compiles lines no build for Linux does, so a warning there is seen nowhere else.
- Windows ends no command at a time limit of its own, and ending the SSH client ends nothing on the machine. A machine that others share runs each command under a limit of its own making. Where that limit is a job that lets no process leave it, a run a test starts through `lusid` is started in the job, and ends with it.
- The suite passes in a standard user's session and in an administrator's. Each suite hands a worker the rights it reads itself as holding, a standard user's unless a test hands another, and a directory for the machine's sets, so no test writes `%ProgramData%\lusid`. Two things only an administrator's session shows. One is that the machine's sets are made the administrators' own, which `set::windows_tests` holds there, and holds as refused by name in a standard user's. The other is that a worker handed no rights reads the session's own as an administrator's and takes the machine's side: one test of the worker's `users_run` holds that there, and the user's side in a standard user's.
- `just test --no-fail-fast` runs every test past the first that fails.

A green run proves that `lusid` and its worker build for Windows with no warning of the compiler's, and that every test built there passes on that machine. The files and the directories it writes are under each test's scratch directory, which the test removes, and the tests leave nothing of lusid's under the user's profile or under `%ProgramData%`: each suite hands `lusid` and each worker a `%LOCALAPPDATA%` and a directory for the machine's sets inside the test's scratch directory. A `lusid` or a worker run by hand writes under the user's own `%LOCALAPPDATA%\lusid`: the records and the user's set under `state`, and the unpacked worker under `cache`.

### The macos example

[`examples/macos`](../examples/macos/) is one description of a Mac that uses each resource type that is for macOS alone but [`brew-upgrade`](./reference/resources.md#resourcebrew-upgrade) and [`brew-refresh`](./reference/resources.md#resourcebrew-refresh), so `brew`, `defaults` and `launchd`, with a `user`, a `file` and a `directory`. It holds no `command`, `git` or `secret` item. The suite proves the probes of `brew`, `defaults`, `launchd` and `user` over recorded readings, on any system. The example is what runs their probes and their operations on a real Mac, so a change to one of them is proven there.

A `brew-upgrade` item stays out of the example: an apply of it would upgrade every package the Mac's Homebrew holds. A change to its probe is proven by `just test` on a Mac, where one test reads that Mac's own Homebrew for what waits, and by a preview of a plan that holds the item, which changes nothing: `lusid preview <machine>` names each package `brew outdated --json=v2` names there. A change to its operation is proven only by an apply of such a plan, on a Mac whose owner said yes to that upgrade. The item has been applied on one Mac, over a Homebrew made for the proof, outside Homebrew's standard place: it upgraded one formula and left a pinned one. No apply has upgraded a cask, and none has run over a Homebrew in its standard place.

A `brew-refresh` item stays out of the example too: an apply of it brings the Mac's Homebrew to its newest version. Its probe starts no `brew`, so a preview of a plan that holds the item proves only that the plan reads. A change to its operation is proven by an apply of such a plan, on a Mac whose owner wants Homebrew refreshed, or over a Homebrew made for the proof.

`lusid check` reads the example in the suite, on every system. On a Mac, after `just build-here`, four recipes apply it and take it back. Each calls `./target/release/lusid` and no `cargo`:

```sh
just macos-example-apply-user        # the user's side, twice
just macos-example-take-back-user
just macos-example-apply-machine     # the machine's side, twice: an administrator, on a terminal
just macos-example-take-back-machine
```

- **Each recipe writes the entries first.** A run on this machine is held to its entry's `hostname` and `os`, so `examples/macos/this-mac.sh` writes `this-mac.toml` from `lusid.toml`, with the Mac's own hostname, arch, macOS version and user. The file is ignored by git.
- **An apply recipe applies twice**, and fails unless the second apply's last line is `run succeeded: no changes`: `examples/macos/ended-unchanged.sh` holds the log to it, and has its tests in `lusid/tests/main/examples.rs`.
- **The user's side needs nobody.** It runs under `--yes` with the plain log, starts no `sudo`, and runs over SSH as the Mac's user:

  ```sh
  ssh <mac> 'cd <scratch>/lusid && just macos-example-apply-user && just macos-example-take-back-user'
  ```

  The user must be signed in at the Mac's desktop, since the job is loaded into the login domain: `launchctl print gui/$(id -u)` prints `type = login` where it is there.
- **The machine's side is a person's.** `sudo` asks for a password, and only lusid's screen takes one, so its recipes run on a terminal, and `q` leaves each screen once the run has ended. The apply recipe then reads the second run's ending from its record.
- **Read the names first.** The [example's page](../examples/macos/README.md#before-you-run-it) lists the commands that say the Mac holds none of them.
- **A take-back leaves lusid's own files**: the user's set and each run's record under `~/Library/Application Support/lusid`, the worker lusid unpacked under `~/Library/Caches/lusid`, and the machine's set under `/Library/Application Support/lusid`, which is root's. On a Mac that keeps nothing else of lusid's, remove the three once no run is in flight.
- **A reading that differs on the Mac** is fixed in its resource, and the Mac's output goes into that type's recorded readings.

### The windows example

[`examples/windows`](../examples/windows/) is one description of a Windows machine that uses each resource type that is for Windows alone but [`winget-upgrade`](./reference/resources.md#resourcewinget-upgrade), so `winget`, `registry`, `scheduled-task` and `windows-service`, with a `user`, a `file` and a `directory`. It holds no `command`, `git` or `secret` item, and no `on_change`: lusid has none of them for Windows. The suite proves the probes of `winget`, `registry`, `scheduled-task`, `windows-service` and a Windows `user` over recorded readings, on any system, and on a Windows machine it reads that machine's own winget, registry, Task Scheduler, service manager and accounts and changes none of them. It writes files and directories there, under a scratch directory. The example is what installs a package, writes a value, registers a task, and makes a service and an account on a real Windows machine, and takes each back, so a change to one of those is proven there. It starts and stops no service: that is still tried by hand, as [On Windows](#on-windows) says.

A `winget-upgrade` item stays out of the example: an apply of it would upgrade every package winget holds on the machine it runs on. A change to its probe is proven by `just test` on a Windows machine, where two tests read that machine's own winget for what waits, and by a preview of a plan that holds the item, which changes nothing: `lusid preview <machine>` names, for the item's scope, each package `winget upgrade --source winget --scope <scope>` lists there. A change to its operation is proven only by an apply of such a plan, on a machine whose owner said yes to that upgrade. One such apply has run on a Windows machine: it upgraded one portable package of a user's own, with every other package that waited in that scope held back by a pin. None has upgraded a packaged app or a package with an installer, and none has run for the machine.

`lusid check` reads the example in the suite, on every system. On a Windows machine, after `just build-here`, four recipes apply it and take it back. Each is for Windows alone, and calls `.\target\release\lusid.exe` and no `cargo`:

```powershell
just windows-example-apply-user        # the user's side, twice: a standard user's session
just windows-example-take-back-user
just windows-example-apply-machine     # the machine's side, twice: an administrator's session
just windows-example-take-back-machine
```

- **Each recipe writes the entries first.** A run on this machine is held to its entry's `hostname` and `os`, so `examples/windows/this-windows.ps1` writes `this-windows.toml` from `lusid.toml`, with the machine's own hostname, arch, Windows release and user. The file is ignored by git.
- **An apply recipe applies twice**, and fails unless the second apply's last line is `run succeeded: no changes`: `examples/windows/ended-unchanged.ps1` holds the log to it, and has its tests in `lusid/tests/main/examples.rs`, which a Windows machine runs.
- **Each script is started with `-ExecutionPolicy Bypass`**, for that one process: Windows runs no script file by default. A machine whose policy is set by its organization may refuse it all the same, by PowerShell's own words.
- **The rights say the side.** The user's recipes run in a standard user's session and the machine's in an administrator's, and each entry's `side` is held to the session's rights, so a recipe run in the other kind of session is refused by name. Both run under `--yes` with the plain log and ask nothing, so both run over SSH:

  ```sh
  ssh <windows> 'cd <scratch>\lusid; $global:LASTEXITCODE = 1; just windows-example-apply-user; if ($LASTEXITCODE -eq 0) { just windows-example-take-back-user }; exit $LASTEXITCODE'
  ```

  Where the machine runs each command under a job that lets no process leave it, each run is started in that job, as [On Windows](#on-windows) says: the recipe waits for its run to end, so the run ends first.
- **Read the names first.** The [example's page](../examples/windows/README.md#before-you-run-it) lists the commands that say the machine holds none of them.
- **A take-back leaves lusid's own files, and what winget leaves of a portable package.** The example's page, [What stays after the take-back](../examples/windows/README.md#what-stays-after-the-take-back), says which, and what to remove on a machine that keeps nothing else of lusid's.
- **A reading that differs on the machine** is fixed in its resource, and the machine's output goes into that type's recorded readings.

The `justfile` has shortcuts for the examples - e.g. `just nginx-cluster-apply-a` chains the worker build, CLI build, and apply.

## Before submitting changes

A short checklist:

- Span-aware errors preserved where applicable?
- stdout JSON protocol still well-formed (no stray prints in `lusid-apply`)?
- Causality IDs unique and dependencies valid?
- New operations safe / non-interactive / appropriately `sudo()`-wrapped?
- Tests for logic-heavy changes?
