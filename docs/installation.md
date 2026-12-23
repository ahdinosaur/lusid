# Installation

Two paths: download a pre-built release, or build from source.

On a Mac and on Windows, build from source: [How to install lusid on a Mac](./installing-on-a-mac.md) and [How to install lusid on Windows](./installing-on-windows.md) have each step.

## Download a release

Releases ship `lusid` for Linux on x86-64 and aarch64. The `lusid-apply` worker is embedded for both architectures, so one binary drives same-arch and cross-arch targets - there's no second binary to download or path to configure.

1. Pick the archive for your machine from the [latest release](https://github.com/ahdinosaur/lusid/releases):

    - `lusid-<version>-x86_64-unknown-linux-gnu.tar.gz` - x86-64 Linux.
    - `lusid-<version>-aarch64-unknown-linux-gnu.tar.gz` - aarch64 Linux.

    Each archive ships with a matching `.sha256` file.

2. Verify and extract (substitute `<version>` and `<target>`):

    ```sh
    sha256sum -c lusid-<version>-<target>.tar.gz.sha256
    tar -xzf lusid-<version>-<target>.tar.gz
    ```

3. Install onto your `PATH`:

    ```sh
    sudo install -m 0755 lusid /usr/local/bin/lusid
    ```

Skip ahead to [Verify](#verify), or read on to build from source.

## Build from source

Use this path on a Mac, on Windows, on an arch we don't ship, or to track `main`.

### Prerequisites

- **Rust** (stable toolchain).
- **[`just`](https://github.com/casey/just)** - runs the build recipes.
- **aarch64 cross-compile toolchain.** The `lusid-apply` worker builds for both x86-64 and aarch64 (so a host can drive a guest VM of either arch), so the build below needs the cross-tools. [Build for this machine alone](#build-for-this-machine-alone) needs none.

#### Cross-compile toolchain

- **Debian / Ubuntu**

  ```sh
  sudo apt install gcc-aarch64-linux-gnu libc6-dev-arm64-cross
  ```

- **Arch**

  ```sh
  sudo pacman -S aarch64-linux-gnu-gcc aarch64-linux-gnu-glibc
  ```

- **All distros**

  ```sh
  rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
  ```

The aarch64 linker is wired up in `.cargo/config.toml`.

### Build

```sh
git clone https://github.com/ahdinosaur/lusid
cd lusid
just build-lusid-apply           # builds the apply worker, stages under ./embed/
cargo build -p lusid --release   # builds the CLI; picks up ./embed/ by default
```

You get one binary at `./target/release/lusid`.

The `lusid-apply` worker is **embedded** in the CLI binary at build time. On the first run on this machine it's extracted to `~/.cache/lusid/lusid-apply/<version>/<arch>/`, on a Mac to `~/Library/Caches/lusid/lusid-apply/<version>/<arch>/`, and on Windows to `%LOCALAPPDATA%\lusid\cache\lusid-apply\<version>\<arch>\`. On Windows lusid starts a worker only from a directory and a file that no account but the one it runs as, the system and the administrators holds a right to, and [refuses by name](./reference/cli.md#a-build-for-windows) any other. For a run in a dev VM or over SSH it's streamed to the target over SFTP. No path to configure at runtime.

The example recipes (e.g. `just nginx-cluster-apply-a`) chain both steps for you.

### Build for this machine alone

```sh
just build-here   # builds the worker for this machine, then the CLI with it embedded
```

You get `./target/release/lusid` with one worker embedded, the one built for this machine's system and architecture. It needs no cross-compile toolchain.

This is how lusid is built on a Mac and on Windows, where the binary is `.\target\release\lusid.exe`: [How to install lusid on a Mac](./installing-on-a-mac.md) and [How to install lusid on Windows](./installing-on-windows.md) say what to install first. A build for either holds the local mode alone: a run on the machine it runs on. See [A build that holds the local mode alone](./reference/cli.md#a-build-that-holds-the-local-mode-alone) for what it refuses. On Linux the recipe gives a `lusid` that runs a plan on this machine, and has no worker for a machine of the other architecture.

## For dev VMs (local QEMU)

If you want to apply plans inside a local VM, install QEMU and the image-building tools:

- **Debian**

  ```sh
  sudo apt install qemu-system-x86 qemu-utils genisoimage ovmf virtiofsd
  ```

- **Arch**

  ```sh
  sudo pacman -S qemu-full cdrtools virtiofsd
  ```

A dev VM runs the QEMU of its machine's `arch`: `qemu-system-x86_64` for `x86-64`, and `qemu-system-aarch64` for `aarch64`. lusid looks for that one, `qemu-img` and `mkisofs` on the `PATH`, and refuses a `--dev` run by the name of the one that is missing.

The dev VM of an entry with no `remote` mounts the project's directory, and `virtiofsd` is the program that serves it. lusid looks for it on the `PATH`, then at `/usr/libexec/virtiofsd`, where Debian's package puts it, then at `/usr/lib/virtiofsd`, where Arch's does. Where none of the three holds it, `--dev` is refused by its name before a VM is made, with each place that was looked in. The dev VM of an entry with a `remote` mounts nothing and needs no `virtiofsd`.

You don't need these to apply to a real machine you already own, without `--dev`.

## On a target machine

The worker fetches one thing itself, an `apt-repo` item's `key_url`, and needs the machine's CA certificates for it. A plan with no such item runs on a machine with none. Without them, that fetch fails and says the machine has no CA certificates. A program a plan runs, as `git` or `apt`, reads the certificates on its own terms. Install them, as on Debian:

```sh
sudo apt install ca-certificates
```

## Verify

```sh
lusid --help
```

## Next

- [Quickstart](./quickstart.md) - write and apply your first plan.
