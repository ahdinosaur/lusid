# lusid macos example

One Mac, applied twice from one description: the user's side by the user, and the machine's side by an administrator. It uses each resource type lusid has for macOS alone but [`brew-upgrade`](../../docs/reference/resources.md#resourcebrew-upgrade), which would upgrade every package the Mac's Homebrew holds, and [`brew-refresh`](../../docs/reference/resources.md#resourcebrew-refresh), which would bring that Homebrew to its newest version: `brew`, `defaults` and `launchd`, with a `user`, a `file` and a `directory`, under names that say they are lusid's example, and a second plan takes it all back.

## What it changes

`macos.lusid` is the description. lusid reads an item's [side](../../docs/reference/lusid-toml.md#side) from what it needs: an item that needs root is the machine's, and the rest are the user's.

| Side | What | Where |
| --- | --- | --- |
| user | A Homebrew formula, `hello`, which has no dependencies | Homebrew's prefix |
| user | A setting of the user's, `greeting` in the domain `lusid.example` | The user's defaults |
| user | A directory, a file in it, and a property list | `~/lusid-example` |
| user | A launchd job of the user's, `lusid.example.agent`, loaded from that property list | The user's login domain, `gui/<uid>` |
| machine | A local account, `lusid-example`, with the uid 4242, a home and no password | The machine's directory, and `/Users/lusid-example` |
| machine | A setting of the machine's, `volume` in the domain `lusid.example` | `/Library/Preferences/lusid.example.plist` |
| machine | A property list, written as root | `/Library/LaunchDaemons/lusid.example.daemon.plist` |
| machine | A launchd job of the machine's, `lusid.example.daemon`, loaded from it | The system domain |

Each job runs `/usr/bin/true` once as it is loaded, and nothing more.

`take-back.lusid` names each of those as gone: `state: "absent"`, and `loaded: false` for a job. Dropping the items from `macos.lusid` would not do it. lusid leaves an account it made that the description stops naming, and refuses a run whose plan names nothing of what its set holds as made: see [What the description stopped naming](../../docs/reference/cli.md#what-the-description-stopped-naming).

`lusid.toml` holds four entries of one Mac: `mac-user` and `mac-machine` apply a side of `macos.lusid`, and `mac-user-back` and `mac-machine-back` a side of `take-back.lusid`. The four keep one set, so a run after a switch of plan file says that the set was last written by the other one: a `[set]` line, and no refusal.

## Before you run it

- **Build lusid on the Mac**, with `just build-here`. The recipes below call `./target/release/lusid` and no `cargo`.
- **Homebrew** is installed, for the user's side, with what its version list needs: the apply that installs the formula reads that list first. [`@resource/brew`](../../docs/reference/resources.md#resourcebrew) says what that is, a `jq` and a Homebrew from 5.1.13 on.
- **Read that the Mac holds none of the example's names.** Each of these says that the thing is not there:

  ```sh
  brew list --formula | grep -x hello
  defaults read lusid.example
  defaults read /Library/Preferences/lusid.example
  ls -d ~/lusid-example /Users/lusid-example /Library/LaunchDaemons/lusid.example.daemon.plist
  launchctl print gui/$(id -u)/lusid.example.agent
  launchctl print system/lusid.example.daemon
  id lusid-example
  dscl . -list /Users UniqueID | grep -w 4242
  ```

  Where the Mac holds one, give the example another name in both plan files, and a job's new label in its property list under `files/` too. An apply writes over a setting or a file of the example's name that holds anything else, and the take-back removes whatever is there under each name: the directory with all it holds, the formula, and the account with its home.
- **The user's job needs a login domain**, which macOS makes when the user signs in at the desktop. `launchctl print gui/$(id -u)` prints it where it is there. Without one the `launchd` item fails its probe, by name.

## Running

lusid holds an entry with no `remote` to the machine it runs on: its `hostname` and its `os`. So every recipe first writes `this-mac.toml` beside `lusid.toml`, the same four entries with this Mac's hostname, arch, macOS version and user, and runs over that file. `just macos-example-entries` writes it alone.

The user's side asks nothing, and starts no `sudo`:

```sh
just macos-example-apply-user
just macos-example-take-back-user
```

- The first applies `mac-user` under `--yes`, then applies it again, with the plain log. It fails unless the second apply's last line is `run succeeded: no changes`.
- The second applies `mac-user-back`, then removes `~/Library/Preferences/lusid.example.plist` where the domain holds no key: macOS keeps a domain whose last key was deleted as an empty file, and lusid removes no domain.
- Its set is the user's own, `~/Library/Application Support/lusid/state/sets/lusid-example.json`, and stays after the take-back.

The machine's side needs an administrator, on a terminal:

```sh
just macos-example-apply-machine
just macos-example-take-back-machine
```

- `sudo` asks for a password, which lusid's screen takes in a box. The plain log shows no ask, so these recipes draw the screen. Leave it with `q` once its header says the run ended.
- The first applies `mac-machine` twice, then reads the second run's ending from its record and fails unless it is `run succeeded: no changes`.
- The second applies `mac-machine-back`. The account's home goes with the account. It then removes `/Library/Preferences/lusid.example.plist` the same way, under `sudo`, which may ask for the password on the terminal.
- macOS may refuse a change to accounts over SSH until Remote Login allows full disk access for remote users, in System Settings under General, Sharing, the `i` beside Remote Login. Where the run is refused so, allow it there or run on the Mac's own terminal: see [A user on macOS](../../docs/reference/resources.md#a-user-on-macos).
- Its set is the machine's, `/Library/Application Support/lusid/sets/lusid-example.json`, which is root's and stays after the take-back.
- How any of these runs ended is read later from its record: `./target/release/lusid --config examples/macos/this-mac.toml runs mac-machine` lists the runs, newest first, and the same with a run's name and `--no-tui` prints that run's log.

Apply the machine's side first where a description's user items rest on its machine items. Here neither side rests on the other.

A cask is left out: the one `brew` item installs a formula. A cask is the same item with `cask: true`, and some run an installer under `sudo`, which lusid hands no password: see [`@resource/brew`](../../docs/reference/resources.md#resourcebrew).
