# Directory the `lusid` build script reads to embed `lusid-apply` blobs at
# compile time. See `lusid/build.rs` and `lusid/src/embedded.rs`.
export LUSID_APPLY_BINARIES_DIR := justfile_directory() / "embed"

# On Windows a recipe's lines are PowerShell's, which is Windows's own:
# `just` there finds no `sh` unless Git's own is put on the `PATH`.
# `build-here` and `test` each have a Windows form below, and the recipes
# of the windows example are for Windows alone. Every other recipe is
# written for `sh`, and is for Linux or for a Mac.
set windows-shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-Command"]

# Show available recipes.
default:
  @just --list

# Build `lusid-apply` for Linux on each supported worker arch and stage
# it under `./embed/` ready for the next `cargo build -p lusid` to embed,
# each by the name `lusid/build.rs` reads: `lusid-apply-<os>-<arch>`.
# Clears any previously-staged binaries first so toggling which arches are
# enabled below doesn't leave stale files in the embed dir. For a build
# of `lusid` for Linux: a Mac builds by `build-here`.
#
# Cross-compiling aarch64 from an x86-64 host requires:
#   Debian/Ubuntu:  gcc-aarch64-linux-gnu  libc6-dev-arm64-cross
#   Arch:           aarch64-linux-gnu-gcc  aarch64-linux-gnu-glibc
# plus `rustup target add aarch64-unknown-linux-gnu`. The linker is
# wired up in `.cargo/config.toml`. (The reverse - aarch64 → x86-64 -
# needs the mirror set of packages and works the same way.) CI builds
# each arch on a native runner instead; see `.github/workflows/release.yml`.
build-lusid-apply:
  rm -f {{ LUSID_APPLY_BINARIES_DIR }}/lusid-apply-*
  mkdir -p {{ LUSID_APPLY_BINARIES_DIR }}
  cargo build -p lusid-apply --target x86_64-unknown-linux-gnu --release
  cp ./target/x86_64-unknown-linux-gnu/release/lusid-apply {{ LUSID_APPLY_BINARIES_DIR }}/lusid-apply-linux-x86-64
  cargo build -p lusid-apply --target aarch64-unknown-linux-gnu --release
  cp ./target/aarch64-unknown-linux-gnu/release/lusid-apply {{ LUSID_APPLY_BINARIES_DIR }}/lusid-apply-linux-aarch64

# Build `lusid` for this machine alone, in release, with the one worker of
# this machine's system and arch embedded: `./target/release/lusid`.
# Builds `lusid-apply` first and embeds it straight from cargo's output
# (`LUSID_APPLY_NATIVE_BINARY` in `lusid/build.rs`), so it needs no cross
# compiler and nothing staged under `./embed/`. This is how a Mac builds
# `lusid`, whose build holds the local mode alone, and Windows builds it
# by the form under this one. On Linux it gives a `lusid` that runs a plan
# on this machine, and embeds no worker for a machine of the other arch.
[unix]
build-here:
  cargo build -p lusid-apply --release --locked
  env -u LUSID_APPLY_BINARIES_DIR LUSID_APPLY_NATIVE_BINARY={{ justfile_directory() }}/target/release/lusid-apply cargo build -p lusid --release --locked

# The second line takes `LUSID_APPLY_BINARIES_DIR` out of cargo's
# environment and names the worker, as `env -u` does above.

# The Windows form of `build-here`: `lusid` for this machine alone, in release, with its one worker embedded, as `.\target\release\lusid.exe`.
[windows]
build-here:
  cargo build -p lusid-apply --release --locked
  $env:LUSID_APPLY_BINARIES_DIR = $null; $env:LUSID_APPLY_NATIVE_BINARY = '{{ justfile_directory() }}\target\release\lusid-apply.exe'; cargo build -p lusid --release --locked

# Run the whole test suite, the tests that run the `lusid` binary included.
# Builds `lusid-apply` from the code as it stands, for this machine alone,
# and embeds it in the `lusid` under test straight from cargo's output
# (`LUSID_APPLY_NATIVE_BINARY` in `lusid/build.rs`). Needs no cross
# compiler, and needs `cargo-nextest`.
#
# The tests run under nextest, each in a process of its own: under
# `cargo test` a binary's tests share one process, and a child that one
# test starts holds a copy of every descriptor the others hold open until
# it execs. Extra arguments go to `cargo nextest run`, e.g.
# `just test plan_mistake` for the tests with that in their name. nextest
# runs no doctests, so `cargo test --doc` runs them after, every time and
# with no extra arguments.
[unix]
test *args:
  cargo build -p lusid-apply --locked
  env -u LUSID_APPLY_BINARIES_DIR LUSID_APPLY_NATIVE_BINARY={{ justfile_directory() }}/target/debug/lusid-apply cargo nextest run --workspace --all-features --locked {{ args }}
  env -u LUSID_APPLY_BINARIES_DIR LUSID_APPLY_NATIVE_BINARY={{ justfile_directory() }}/target/debug/lusid-apply cargo test --doc --workspace --all-features --locked

# The Windows form of `test`: the tests of the whole workspace but `lusid-ssh` and `lusid-vm`, which no build for Windows holds.
[windows]
test *args:
  cargo build -p lusid-apply --locked
  $env:LUSID_APPLY_BINARIES_DIR = $null; $env:LUSID_APPLY_NATIVE_BINARY = '{{ justfile_directory() }}\target\debug\lusid-apply.exe'; cargo nextest run --workspace --exclude lusid-ssh --exclude lusid-vm --all-features --locked {{ args }}
  $env:LUSID_APPLY_BINARIES_DIR = $null; $env:LUSID_APPLY_NATIVE_BINARY = '{{ justfile_directory() }}\target\debug\lusid-apply.exe'; cargo test --doc --workspace --exclude lusid-ssh --exclude lusid-vm --all-features --locked

# `deny.toml` is the list of licenses, and says what a license must let
# lusid do to be on it. `notices.sh` says how the notices are made, and
# what it refuses. Needs `cargo-deny` and `jq`. For Linux and for a Mac,
# as `notices` is.

# Hold each package a build of lusid takes, its tests' among them, to the licenses `deny.toml` allows, and each binary's `notices.txt` to what the lock gives.
licenses:
  cargo deny --locked check licenses
  sh ./notices.sh --check

# Write `lusid/notices.txt` and `lusid-apply/notices.txt` again, which the binaries print: due after a change to `Cargo.lock`, to `notices/` or to the toolchain.
notices:
  sh ./notices.sh

# -----------------------------------------------------------------------------
# Example: examples/nginx-cluster
#
# Two Debian 13 x86-64 servers, each running nginx with a per-machine greeting.

# List the machines defined in the nginx-cluster example.
nginx-cluster-list:
  cargo run -p lusid --release -- --config ./examples/nginx-cluster/lusid.toml machines list

# Boot the web-a VM (if not already running) and apply the plan to it.
nginx-cluster-apply-a: build-lusid-apply
  cargo run -p lusid --release -- --config ./examples/nginx-cluster/lusid.toml apply web-a --dev

# Boot the web-b VM (if not already running) and apply the plan to it.
nginx-cluster-apply-b: build-lusid-apply
  cargo run -p lusid --release -- --config ./examples/nginx-cluster/lusid.toml apply web-b --dev

# Open an SSH session to the web-a dev VM (e.g. to `curl localhost`).
nginx-cluster-ssh-a:
  cargo run -p lusid --release -- --config ./examples/nginx-cluster/lusid.toml ssh web-a --dev

# Open an SSH session to the web-b dev VM.
nginx-cluster-ssh-b:
  cargo run -p lusid --release -- --config ./examples/nginx-cluster/lusid.toml ssh web-b --dev

# -----------------------------------------------------------------------------
# Example: examples/arch-desktop
#
# One Arch Linux x86-64 machine with a minimal XFCE desktop + LightDM.

# List the machines defined in the arch-desktop example.
arch-desktop-list:
  cargo run -p lusid --release -- --config ./examples/arch-desktop/lusid.toml machines list

# Boot the desktop VM, apply the plan, and watch LightDM appear in the QEMU window.
arch-desktop-apply: build-lusid-apply
  cargo run -p lusid --release -- --config ./examples/arch-desktop/lusid.toml apply desktop --dev

# Open an SSH session to the desktop dev VM.
arch-desktop-ssh:
  cargo run -p lusid --release -- --config ./examples/arch-desktop/lusid.toml ssh desktop --dev

# -----------------------------------------------------------------------------
# Example: examples/macos
#
# One Mac, applied twice from one description: the user's side by the user
# and the machine's side by an administrator. Each recipe calls the `lusid`
# that `just build-here` built and no `cargo`, so whoever runs one needs no
# toolchain. `examples/macos/README.md` says what each side changes.

macos_example_lusid := justfile_directory() / "target/release/lusid" + " --config " + justfile_directory() / "examples/macos/this-mac.toml"
macos_example_log := justfile_directory() / "target/macos-example"

# A run on this machine is held to its entry's hostname and OS, and the
# example's entries declare an example's Mac.

# Write `examples/macos/this-mac.toml`: the macos example's entries with this Mac's hostname, arch, macOS version and user.
macos-example-entries:
  sh ./examples/macos/this-mac.sh

# Starts no `sudo` and asks nothing: each apply runs under `--yes`, with
# the plain log, and the second one's log is held to its last line.

# Apply the macos example's user's side twice, and fail unless the second apply ends `run succeeded: no changes`.
macos-example-apply-user: macos-example-entries
  {{ macos_example_lusid }} --no-tui apply mac-user --yes
  {{ macos_example_lusid }} --no-tui apply mac-user --yes 2>&1 | tee {{ macos_example_log }}-user.log
  sh ./examples/macos/ended-unchanged.sh {{ macos_example_log }}-user.log

# macOS keeps a domain whose last key was deleted as an empty file, which
# lusid leaves: the last line removes it where `defaults` reads no key of
# the domain.

# Take the macos example's user's side back: each thing it made, gone.
macos-example-take-back-user: macos-example-entries
  {{ macos_example_lusid }} --no-tui apply mac-user-back --yes
  defaults read lusid.example > /dev/null 2>&1 || rm -f "$HOME/Library/Preferences/lusid.example.plist"

# Run it on a terminal, as an administrator: `sudo` asks for a password,
# which lusid's screen takes in a box and its plain log cannot. Each apply
# draws that screen, and `q` leaves it once the header says the run ended.
# The second run's ending is then read from its record, the newest of
# `lusid runs`, and held to its last line. The `sed` takes that run's name
# out of the listing's JSON, which opens `{"runs":[{"run":"<name>"`.

# Apply the macos example's machine's side twice, on a terminal, and fail unless the second apply ends `run succeeded: no changes`.
macos-example-apply-machine: macos-example-entries
  {{ macos_example_lusid }} apply mac-machine --yes
  {{ macos_example_lusid }} apply mac-machine --yes
  {{ macos_example_lusid }} --no-tui runs mac-machine "$({{ macos_example_lusid }} runs mac-machine --json | sed -E 's/^."runs":.."run":"([^"]+)".*/\1/')" 2>&1 | tee {{ macos_example_log }}-machine.log
  sh ./examples/macos/ended-unchanged.sh {{ macos_example_log }}-machine.log

# The last line removes the domain's empty file, as the user's take-back
# does, under `sudo`, which may ask for the password on the terminal.

# Take the macos example's machine's side back, on a terminal as an administrator: each thing it made, gone.
macos-example-take-back-machine: macos-example-entries
  {{ macos_example_lusid }} apply mac-machine-back --yes
  defaults read /Library/Preferences/lusid.example > /dev/null 2>&1 || sudo rm -f /Library/Preferences/lusid.example.plist

# -----------------------------------------------------------------------------
# Example: examples/windows
#
# One Windows machine, applied twice from one description: the user's side
# from a standard user's session and the machine's side from an
# administrator's. Each recipe is for Windows alone, and calls the `lusid`
# that `just build-here` built and no `cargo`, so whoever runs one needs no
# toolchain. `examples/windows/README.md` says what each side changes.

windows_example := justfile_directory() + '\examples\windows'
windows_example_lusid := "& '" + justfile_directory() + '\target\release\lusid.exe' + "' --config '" + windows_example + '\this-windows.toml' + "' --no-tui"
windows_example_log := justfile_directory() + '\target\windows-example'

# A run on this machine is held to its entry's hostname and OS, and the
# example's entries declare an example's machine. The script is started
# with `-ExecutionPolicy Bypass`, for that one process: Windows runs no
# script file by default.

# Write `examples\windows\this-windows.toml`: the windows example's entries with this machine's hostname, arch, Windows release and user.
[windows]
windows-example-entries:
  powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File '{{ windows_example }}\this-windows.ps1'

# Asks nothing: each apply runs under `--yes`, with the plain log, which
# lusid writes on stderr. The second one's is kept, each line as its text,
# and held to its last line. Windows PowerShell exits 1 after a program
# whose stderr it redirected, whatever the program's code, so that line
# ends with lusid's own. The code is set to 1 first: where `lusid.exe` is
# not there to start, PowerShell sets none, and an `exit` of none is 0.

# Apply the windows example's user's side twice, as a standard user, and fail unless the second apply ends `run succeeded: no changes`.
[windows]
windows-example-apply-user: windows-example-entries
  {{ windows_example_lusid }} apply win-user --yes
  $global:LASTEXITCODE = 1; {{ windows_example_lusid }} apply win-user --yes 2>&1 | ForEach-Object { $_.ToString() } | Tee-Object -FilePath '{{ windows_example_log }}-user.log'; exit $LASTEXITCODE
  powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File '{{ windows_example }}\ended-unchanged.ps1' '{{ windows_example_log }}-user.log'

# lusid removes no registry key, so the key it made for the value stays,
# empty: the last line removes it where it holds no value and no key.

# Take the windows example's user's side back, as a standard user: each thing it made, gone.
[windows]
windows-example-take-back-user: windows-example-entries
  {{ windows_example_lusid }} apply win-user-back --yes
  if (Test-Path -LiteralPath 'HKCU:\Software\lusid-example') { $key = Get-Item -LiteralPath 'HKCU:\Software\lusid-example'; if ($key.ValueCount -eq 0 -and $key.SubKeyCount -eq 0) { Remove-Item -LiteralPath 'HKCU:\Software\lusid-example' } }

# Run it in an administrator's session, which has its rights from its
# start: lusid asks for no password on Windows, so the plain log serves as
# it does for the user's side.

# Apply the windows example's machine's side twice, as an administrator, and fail unless the second apply ends `run succeeded: no changes`.
[windows]
windows-example-apply-machine: windows-example-entries
  {{ windows_example_lusid }} apply win-machine --yes
  $global:LASTEXITCODE = 1; {{ windows_example_lusid }} apply win-machine --yes 2>&1 | ForEach-Object { $_.ToString() } | Tee-Object -FilePath '{{ windows_example_log }}-machine.log'; exit $LASTEXITCODE
  powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File '{{ windows_example }}\ended-unchanged.ps1' '{{ windows_example_log }}-machine.log'

# The last line removes the value's empty key, as the user's take-back
# does.

# Take the windows example's machine's side back, as an administrator: each thing it made, gone.
[windows]
windows-example-take-back-machine: windows-example-entries
  {{ windows_example_lusid }} apply win-machine-back --yes
  if (Test-Path -LiteralPath 'HKLM:\SOFTWARE\lusid-example') { $key = Get-Item -LiteralPath 'HKLM:\SOFTWARE\lusid-example'; if ($key.ValueCount -eq 0 -and $key.SubKeyCount -eq 0) { Remove-Item -LiteralPath 'HKLM:\SOFTWARE\lusid-example' } }
