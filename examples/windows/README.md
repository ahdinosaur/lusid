# lusid windows example

One Windows machine, applied twice from one description: the user's side from a standard user's session, and the machine's side from an administrator's. It uses each resource type lusid has for Windows alone but [`winget-upgrade`](../../docs/reference/resources.md#resourcewinget-upgrade), which would upgrade every package winget holds on the machine: `winget`, `registry`, `scheduled-task` and `windows-service`, with a `user`, a `file` and a `directory`, under names that say they are lusid's example, and a second plan takes it all back.

## What it changes

`windows.lusid` is the description. lusid reads an item's [side](../../docs/reference/lusid-toml.md#side) from what it needs: an item marked `sudo: true`, a service and an account are the machine's, and the rest are the user's.

| Side | What | Where |
| --- | --- | --- |
| user | A winget package of the user's own, `mvdan.shfmt`: one portable program with no dependencies | winget's directory for the user's packages |
| user | A value of the user's hive, `greeting` | `HKCU\Software\lusid-example` |
| user | A directory, and a script in it that does nothing, `hello.cmd` | `lusid-example` in the user's home |
| user | A task of the user's, `lusid-example-user-task`, which starts that script at the user's sign-in | The Task Scheduler |
| machine | A winget package of the machine's, `MikeFarah.yq`: one portable program with no dependencies | winget's directory for the machine's packages |
| machine | A value of the machine's hive, `volume` | `HKLM\SOFTWARE\lusid-example` |
| machine | A directory and the same script, each written as an administrator | `C:\Program Files\lusid-example` |
| machine | A task of the machine's, `lusid-example-machine-task`, which starts that script as the machine starts, as `LocalService` | The Task Scheduler |
| machine | A service, `lusid-example-service`, made from that script, which starts on demand and is never started | The service manager |
| machine | A local account, `lusid-example`, in the group `Users`, with a password nobody holds | The machine's accounts |

- **The two sides name two packages.** One id in the user's scope and in the machine's is two packages to lusid, and nobody has read what winget does with one id in both at once. So each side has a package of its own, and the two sides can be applied on one machine.
- **A task is made from its item's own fields**, and a `file` item puts its program there. Each task is registered to start `hello.cmd`, a script that does nothing and exits. lusid starts no task, and nobody has read one of these as it starts: a console window may show for a moment at a sign-in.
- **The service is never started.** A program that runs as a service speaks to the service manager, which a script cannot: Windows would give up on its start. The item says `start: "demand"` and `running: false`, so lusid makes the service and starts nothing.
- **The account is enabled, and no password signs in to it.** Where the machine runs OpenSSH's server, read [A user on Windows](../../docs/reference/resources.md#a-user-on-windows) first.

`take-back.lusid` names each of those as gone, with `state: "absent"`. Dropping the items from `windows.lusid` would not do it. lusid leaves an account it made that the description stops naming, and refuses a run whose plan names nothing of what its set holds as made: see [What the description stopped naming](../../docs/reference/cli.md#what-the-description-stopped-naming).

`lusid.toml` holds four entries of one machine: `win-user` and `win-machine` apply a side of `windows.lusid`, and `win-user-back` and `win-machine-back` a side of `take-back.lusid`. On Windows the rights lusid is started with say the side, and each entry's `side` is held to them: `win-user` started as an administrator is refused by name, and so is `win-machine` started as a standard user. The four keep one set name, so a run after a switch of plan file says that the set was last written by the other one: a `[set]` line, and no refusal.

## Before you run it

- **Build lusid on the machine**, with `just build-here`. The recipes below call `.\target\release\lusid.exe` and no `cargo`.
- **winget** is there, as it is on Windows 11. lusid does not install winget.
- **Read that the machine holds none of the example's names.** Each of these says that the thing is not there:

  ```powershell
  winget list --id mvdan.shfmt --exact --source winget
  winget list --id MikeFarah.yq --exact --source winget
  reg query HKCU\Software\lusid-example
  reg query HKLM\SOFTWARE\lusid-example
  Test-Path "$env:USERPROFILE\lusid-example", 'C:\Program Files\lusid-example'
  schtasks /query /tn lusid-example-user-task
  schtasks /query /tn lusid-example-machine-task
  sc.exe query lusid-example-service
  net user lusid-example
  ```

  Where the machine holds one, give the example another name in both plan files, and a registry key's new name in the two take-back recipes of the `justfile` too, which remove the key by its name. A package has the name winget's source gives it: where the machine holds one of the two, name another package. An apply writes over a value, a file or a task of the example's name that holds anything else, and gives an account of that name the example's full name and group, and the take-back removes whatever is there under each name: the directory with all it holds, the package, the task, the service and the account.
- **The group `Users` has that name on a Windows in English.** On a Windows in another language, name the group as that machine does, in `windows.lusid`.

## Running

lusid holds an entry with no `remote` to the machine it runs on: its `hostname` and its `os`. So every recipe first writes `this-windows.toml` beside `lusid.toml`, the same four entries with this machine's hostname, arch, Windows release and user, and runs over that file. `just windows-example-entries` writes it alone. Each recipe is for Windows alone, and its lines are PowerShell's.

The user's side, in a standard user's session:

```powershell
just windows-example-apply-user
just windows-example-take-back-user
```

- The first applies `win-user` under `--yes`, then applies it again, with the plain log. It fails unless the second apply's last line is `run succeeded: no changes`.
- The second applies `win-user-back`, then removes the key `HKCU\Software\lusid-example` where it holds no value and no key: lusid deletes a value and removes no key.
- Its set is the user's own, `%LOCALAPPDATA%\lusid\state\sets\lusid-example.json`, and stays after the take-back.

The machine's side, in an administrator's session:

```powershell
just windows-example-apply-machine
just windows-example-take-back-machine
```

- An administrator's session is one whose programs hold an administrator's rights from their start: a terminal opened with "Run as administrator", or a session over SSH that holds them. lusid asks for no password and starts no second program.
- The first applies `win-machine` twice, and fails unless the second apply's last line is `run succeeded: no changes`.
- The second applies `win-machine-back`, then removes the key `HKLM\SOFTWARE\lusid-example` where it holds no value and no key.
- Its set is the machine's, `%ProgramData%\lusid\sets\lusid-example.json`, which is the administrators' and stays after the take-back.
- A machine with Administrator protection turned on needs a person at its screen for this side: see [`side`](../../docs/reference/lusid-toml.md#side).

How any of these runs ended is read later from its record: `.\target\release\lusid.exe --config examples\windows\this-windows.toml runs win-user` lists the runs, newest first, and the same with a run's name and `--no-tui` prints that run's log.

Neither side rests on the other, so they are applied in either order.

## What stays after the take-back

- **What winget leaves.** After the uninstall of a portable package, the `PATH` of its scope keeps a `;` where winget's directory of links was, and winget's own `Links` and `Packages` directories stay, empty: see [`@resource/winget`](../../docs/reference/resources.md#resourcewinget).
- **lusid's own files**: the user's set and each run's record under `%LOCALAPPDATA%\lusid\state`, the worker lusid unpacked under `%LOCALAPPDATA%\lusid\cache`, and the machine's set under `%ProgramData%\lusid`. On a machine that keeps nothing else of lusid's, remove `%LOCALAPPDATA%\lusid` and `%ProgramData%\lusid` once no run is in flight.

Left out: a `command`, a `git` and a `secret` item, and an `on_change` hook, which lusid has none of for Windows yet.
