# How to install lusid on Windows

There is no release of lusid for Windows yet, so you build it on the machine it will run on. Install four tools by hand first, in this order.

Each step links its maker's page. If the two differ, follow the maker's. Type each command in PowerShell. `winget`, which some of them call, [comes with Windows 11](https://learn.microsoft.com/en-us/windows/package-manager/winget/).

## 1. Microsoft's C++ build tools

They hold the linker Rust needs, and the compiler some of lusid's libraries are built with. They come with Visual Studio, as the Windows SDK does, and need [an administrator](https://learn.microsoft.com/en-us/visualstudio/install/command-line-parameter-examples) to install.

```powershell
winget install --id Microsoft.VisualStudio.Community --source winget --force --override "--add Microsoft.VisualStudio.Component.VC.Tools.x86.x64 --add Microsoft.VisualStudio.Component.VC.Tools.ARM64 --add Microsoft.VisualStudio.Component.Windows11SDK.28000 --addProductLang En-us"
```

This is the Community edition, whose license is not for everyone. The page below says who it is for, and how to install another edition or only the build tools.

To check, on an x64 machine, run [`vswhere`](https://github.com/microsoft/vswhere/wiki/Find-VC), which [comes with Visual Studio](https://learn.microsoft.com/en-us/visualstudio/install/tools-for-managing-visual-studio-instances):

```powershell
& "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
```

It prints the directory Visual Studio is in, and nothing where the tools are missing. An error that `vswhere.exe` is not there means that Visual Studio is missing too. Rust needs the Windows SDK too, which this does not check: the page below has a section for a machine without it.

Rust's page for these tools: <https://rust-lang.github.io/rustup/installation/windows-msvc.html>

## 2. Rust

Download `rustup-init.exe` from [Rust's page](https://rust-lang.org/tools/install/) and run it. It installs rustup, Rust's installer, for your account alone. Open a new terminal, then:

```powershell
rustc --version
```

It prints a version, which need not be the one lusid is built with. [`rust-toolchain.toml`](../rust-toolchain.toml) pins that one, and rustup [installs it](https://rust-lang.github.io/rustup/environment-variables.html) the first time you build.

## 3. Git

```powershell
winget install --id Git.Git -e --source winget
```

Open a new terminal, then:

```powershell
git --version
```

Git's pages: <https://git-scm.com/install/windows> for the install, and <https://git-scm.com/docs/git> for the command.

## 4. just

[`just`](https://just.systems/man/en/packages.html) runs lusid's build recipe.

```powershell
winget install --id Casey.Just --exact
```

Open a new terminal, then:

```powershell
just --version
```

just's page: <https://just.systems/man/en/quick-start.html>

## Build lusid

Get the source, with [`git clone`](https://git-scm.com/docs/git-clone):

```powershell
git clone https://github.com/ahdinosaur/lusid
```

Then, in the `lusid` directory it makes:

```powershell
just build-here
```

You get one binary, `target\release\lusid.exe`. To check, print its [help](./reference/cli.md):

```powershell
.\target\release\lusid.exe --help
```

To call it as `lusid`, copy it to a directory on your `PATH`, such as `.cargo\bin` in your home, which rustup put there. If an administrator will run it too, pick a directory that only administrators can write: whoever can change that file runs what they like with an administrator's rights.

## What lusid does not do on Windows

- **It installs none of the tools above**, and not `winget`, which its [`winget`](./reference/resources.md#resourcewinget) and [`winget-upgrade`](./reference/resources.md#resourcewinget-upgrade) items run.
- **It reaches no other machine.** A build for Windows applies plans to the machine it runs on: nothing over SSH, and no dev VM. See [A build that holds the local mode alone](./reference/cli.md#a-build-that-holds-the-local-mode-alone).
- **It does not apply both sides in one run.** A machine with a standard user and a separate administrator is applied twice from one description, once by each: see [A machine with two accounts](./guides/apply-modes.md#a-machine-with-two-accounts).
- **It answers no consent prompt, and shows none.** lusid reads the rights it was started with. For the machine's side, start it from a terminal opened with "Run as administrator".
- **It does not get past Administrator protection.** A machine with [that setting](https://learn.microsoft.com/en-us/windows/security/application-security/application-control/administrator-protection/) on needs a person at its screen for the machine's side.
- **It sets no `mode`, owner or group on a file, and makes no link.** An item that asks for one is refused by name: see [`file` on Windows](./reference/resources.md#on-windows).
- **It signs no machine in, and stores no password.** No resource type does either.
- **It has no `command`, `git` or `secret` type for Windows yet.** So a description there has no way to set up a sign-in, and an item takes no [`on_change`](./guides/hooks.md) hook. [Systems](./reference/resources.md#systems) lists the types it has.

## Before an apply

- **A [`winget`](./reference/resources.md#resourcewinget) item** accepts its package's license for you.
- **A [`winget-upgrade`](./reference/resources.md#resourcewinget-upgrade) item** upgrades every package winget holds for you, or with `sudo: true` every package it holds for the machine, and accepts each one's license for you. Preview first: the preview names each package with its old version and its new. lusid restarts nothing, and does not say where an installer wants a restart.
- **A [`windows-service`](./reference/resources.md#resourcewindows-service) lusid makes, or a machine's [`scheduled-task`](./reference/resources.md#resourcescheduled-task)** runs its program as the account the item names. `LocalSystem` holds every right on the machine. `LocalService` and `NetworkService` cannot read a program in a user's own folder.

## Apply the machine's side over SSH

An administrator's SSH session holds the administrator's rights from its start, with no prompt, [by design](https://github.com/PowerShell/Win32-OpenSSH/issues/1713) of Windows's OpenSSH server. So sign in over SSH as the administrator, and run lusid in that session as you would at the screen.

To see which rights a session holds, run [`whoami`](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/whoami) in it:

```powershell
whoami /groups
```

`High Mandatory Level` in its list is an administrator's rights, and `Medium Mandatory Level` a standard user's.

This was read on Windows 11, for a local administrator who signed in with a key. A session signed in to with a password was not read, and neither was a machine with Administrator protection on.

## Next

- [Quickstart](./quickstart.md) - write and apply your first plan. In its `lusid.toml`, declare the machine's [`os`](./reference/lusid-toml.md#os). In its plan, use resource types that are [for Windows](./reference/resources.md#systems), and write each path [the Windows way](./reference/resources.md#target-paths).
- [The windows example](../examples/windows/) - one Windows machine's description, with each resource type that is for Windows alone but `winget-upgrade`.
