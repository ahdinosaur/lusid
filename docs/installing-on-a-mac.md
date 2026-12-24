# How to install lusid on a Mac

There is no release of lusid for macOS yet, so you build it on the Mac it will run on. Install four tools by hand first, in this order.

Each step links its maker's page. If the two differ, follow the maker's.

## 1. Apple's command line tools

They hold `git`, and the linker Rust needs. Xcode comes with them: if it is installed, go on to step 2.

```sh
xcode-select --install
```

Click Install in the dialog it opens. To check:

```sh
pkgutil --pkg-info=com.apple.pkg.CLTools_Executables
```

It prints the package's version.

Apple's page: <https://developer.apple.com/documentation/xcode/installing-the-command-line-tools>

## 2. Rust

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

This installs rustup, Rust's installer. Open a new terminal, then:

```sh
rustc --version
```

It prints a version, which need not be the one lusid is built with. [`rust-toolchain.toml`](../rust-toolchain.toml) pins that one, and rustup [installs it](https://rust-lang.github.io/rustup/environment-variables.html) the first time you build.

Rust's page: <https://rust-lang.org/tools/install/>

## 3. Homebrew

lusid's [`brew` items](./reference/resources.md#resourcebrew) run Homebrew, and lusid does not install it. The next step uses it too.

Install it as the account that will apply those items. Is that account no administrator? Follow [Homebrew's steps for one](https://docs.brew.sh/Installation#running-without-sudo) in place of this command.

```sh
/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
```

Do what it prints under "Next steps". Then, in a new terminal:

```sh
brew --version
```

Homebrew's pages: <https://brew.sh> for the install, and <https://docs.brew.sh/Manpage> for the command.

## 4. just

[`just`](https://just.systems/man/en/packages.html) runs lusid's build recipe.

```sh
brew install just
just --version
```

just's page: <https://just.systems/man/en/quick-start.html>

## Build lusid

Get the source, with [`git clone`](https://git-scm.com/docs/git-clone):

```sh
git clone https://github.com/ahdinosaur/lusid
```

Then, in the `lusid` directory it makes:

```sh
just build-here
```

You get one binary, `target/release/lusid`. To check, print its [help](./reference/cli.md):

```sh
./target/release/lusid --help
```

To call it as `lusid`, copy it to a directory on your `PATH`, such as `~/.cargo/bin`, which rustup put there. If two accounts will apply the Mac, pick a directory both can run it from.

## What a Mac's lusid does

- **It applies plans to the Mac it runs on, and to no other machine.** It reaches nothing over SSH and starts no dev VM: see [A build that holds the local mode alone](./reference/cli.md#a-build-that-holds-the-local-mode-alone).
- **A Mac with a standard user and a separate administrator is applied twice** from one description, once by each: see [A machine with two accounts](./guides/apply-modes.md#a-machine-with-two-accounts). The `brew` items are the user's.

## Before an apply

Some items need something of you first:

- **[`user`](./reference/resources.md#a-user-on-macos)**: macOS may ask on the Mac's screen before it lets a program change accounts. Over SSH it may refuse, until you allow full disk access for remote users: System Settings, General, Sharing, the `i` beside Remote Login.
- **[`launchd`](./reference/resources.md#resourcelaunchd)**, a job of the user's: that user is signed in at the desktop.
- **[`brew`](./reference/resources.md#resourcebrew)**, a cask whose installer needs root: install it by hand, unless your `sudo` asks for no password.
- **[`brew`](./reference/resources.md#resourcebrew)**, on a Mac with no `jq`: an apply that installs or uninstalls a package first reads [Homebrew's version list](./reference/cli.md#the-versions-before-and-after), and Homebrew needs a `jq` for that. `jq --version` prints a version where the Mac has one, as macOS 26.6.2 does. Where it prints none, `brew install jq`. A Homebrew before 5.1.13 cannot give the list: `brew --version` says which the Mac has, and `brew update` brings a newer one. A [`brew-upgrade`](./reference/resources.md#resourcebrew-upgrade) item reads the list in a preview too, so its probe needs both. An apply of a [`brew-refresh`](./reference/resources.md#resourcebrew-refresh) item reads it too, so that item refreshes no Homebrew before 5.1.13: run `brew update` there once by hand.

## Next

- [Quickstart](./quickstart.md) - write and apply your first plan. In its `lusid.toml`, declare the Mac's [`os`](./reference/lusid-toml.md#os), and its `arch`, which is `"aarch64"` on Apple silicon. In its plan, use resource types that are [for macOS](./reference/resources.md#systems).
- [The macos example](../examples/macos/) - one Mac's description, with each resource type that is for macOS alone but `brew-upgrade` and `brew-refresh`.
