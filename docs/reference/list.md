# List file reference

A list is a file on a machine that says which kinds of change the machine takes. A machine that holds one is listed: a run that holds one change off the list is refused whole, before its first operation, and each such change is named. A machine with no list runs as any machine does, unless its entry in `lusid.toml` says otherwise: see [What the machine's entry says](#what-the-machines-entry-says).

A list stops a mistake: a description that grew a change nobody meant for this machine. It is no defense against whoever starts the run. See [What a list does not hold](#what-a-list-does-not-hold).

## Example

```toml
version = 1

[[kind]]
key = "file:/etc/caddy/Caddyfile"
change = "modified"

[[kind]]
key = "file.mode:/etc/caddy/Caddyfile"
change = "modified"

[[kind]]
key = "apt:caddy"
change = "added"
```

## Where it lies

The list is `/etc/lusid/list.toml`, on the machine itself. The worker reads that file and no other: no flag of `lusid`, no key of `lusid.toml` and nothing the sender says names another file. Two things keep it unread, a build and a Windows machine: see below.

- **No file there**: the machine is not listed. Where the machine's entry says it is listed, the run is refused: see [What the machine's entry says](#what-the-machines-entry-says).
- **A file there that cannot be read, or is no list**: every run is refused before any probe, as failed with the kind `environment` and exit `2`, a run that only parses the plan among them. It is never read as no list.
- **A build reads none.** A run [into a root](./cli.md#--root-dir) applies the whole description, whatever list the root holds. So a description writes the list into an image with a `file` item, as it writes any file.

A booted machine with no list becomes listed by the first apply that writes the file, of an entry with no `listed` and no `kinds`. From then on no run of lusid's changes the list: see [What no list allows](#what-no-list-allows). A new image changes it, or a hand.
- **A Windows machine holds no list.** A worker there reads no file for one: `/etc/lusid/list.toml` is no place on Windows that only an administrator writes. So a Windows entry that says `listed = true` is refused, as `lusid.toml` loads and by the worker, and the entry's `kinds` hold its runs as they do on any machine with no list.

## Keys

The file is TOML. A key that is not listed here is refused.

| Key | Type | Required | What |
| --- | --- | --- | --- |
| `version` | integer | yes | The version of this format: `1`. |
| `[[kind]]` | table | no | One for each kind of change the machine takes. A list with none allows no change. |

### `[[kind]]`

| Key | Type | Required | What |
| --- | --- | --- | --- |
| `key` | string | yes | The key of the thing, written out whole, as a preview and a refusal write it: see [Keys](./resources.md#keys). The key says the resource type, the scope and the aspect. |
| `change` | string | yes | `added`, `removed` or `modified`. |

- A kind allows a change of that `change` at that `key`, and nothing else. Keys are compared as equal.
- A list only allows. It has no deny rule, and no pattern: a key whose name holds `*` or `?` is refused as the list is read. So is a key of no resource type of lusid's.
- An aspect is a key of its own. A list that takes a file's new content and its mode holds `file:<path>` and `file.mode:<path>`.

## What a kind is

A change's kind is its key and how it changes: `added` where the change makes what was not there, `removed` where it takes away what was, and `modified` for every other. A preview shows each change with its key and that word.

- A file's write is `added` where no file was there and `modified` where one was.
- Every change of a `systemd` unit is `modified`, and a unit has one key for its enabling and its starting. So a kind at a unit's key lets both change, either way.
- A kind at `apt:<package>` as `added` lets in what apt pulls in with the package.
- A locked machine's own atom is listed as `apt.lock:packages`.
- A kind at `apt-refresh:lists` as `modified` lets in the refresh of an [`apt-refresh`](./resources.md#resourceapt-refresh) item, which is a change on every run.
- A kind at `apt-upgrade:packages` as `modified` lets in every upgrade an [`apt-upgrade`](./resources.md#resourceapt-upgrade) item makes: each package it moves and each it adds, whatever their names.
- A kind at `brew-refresh:homebrew` as `modified` lets in the refresh of a [`brew-refresh`](./resources.md#resourcebrew-refresh) item, which is a change on every run, with whatever Homebrew does as it refreshes.
- A kind at `brew-upgrade:packages` as `modified` lets in every upgrade a [`brew-upgrade`](./resources.md#resourcebrew-upgrade) item makes, whatever the names of its packages.
- A kind at `pacman-upgrade:packages` as `modified` lets in every upgrade a [`pacman-upgrade`](./resources.md#resourcepacman-upgrade) item makes: each package it moves and each it adds, whatever their names.
- A kind at `winget-upgrade@user:packages` as `modified` lets in every upgrade a [`winget-upgrade`](./resources.md#resourcewinget-upgrade) item makes of the user's packages, whatever their names, and one at `winget-upgrade:packages` every upgrade of the machine's.

## What a run is held to

- **The whole change set, before the first operation and before any ask about a change.**
  - An apply of a [change set](./cli.md#--change-set-file) is checked as the change set is read, before any probe.
  - An apply with no change set, under `--yes` or asked an epoch at a time, first probes every atom it covers, as a preview does, and reads what it would [remove](./cli.md#what-the-description-stopped-naming). So such an apply probes each atom twice.
  - A preview sends its change set, then ends as the apply would.
- **Each epoch again, as the apply finds it**, before that epoch's ask and its first operation, and the removals as the apply reads them again. A change the preview predicted may turn out another kind once an earlier change is made, and it is refused there. The epochs applied before it stay applied.
- **A change is held under its own key, and under each key it takes as `removed`.** The removal of a package takes each package that needs it, and the removal of a pacman package takes its `aur:` key too. Each has to be on the list as `removed`.
- **A removal is held as a change is.** A thing lusid made that the description stopped naming is removed only where the list holds its key as `removed`.
- `--yes` is held to the list as any run is. The list is a ceiling: it lets through nothing that an approval does not.

## What the machine's entry says

The machine's entry in `lusid.toml` may say two things of the list: [`listed` and `kinds`](./lusid-toml.md#listed-and-kinds). Neither widens the list, names another file or keeps the list unread.

- **`listed = true`: the machine is listed.** A run of the entry that finds no file at `/etc/lusid/list.toml` is refused before anything of the plan is read, as failed with the kind `environment` and exit `2`, and the message names the file and the key. So a box whose list has gone missing takes no change.
- **`kinds`: the kinds the entry takes.** They are written as the list's kinds are, a `key` and a `change` each. A run is held to the kinds that both the machine's list and the entry's `kinds` hold, by every check under [What a run is held to](#what-a-run-is-held-to). A kind the entry names and the machine's list does not is not allowed.
- **On a machine with no list**, a run of an entry with `kinds` and no `listed = true` is held to the `kinds` alone, as to a list.
- **The refusal says what the run was held to**: the machine's list, the list as the entry's `kinds` narrow it, or the entry's `kinds` on a machine with no list. It does not say which of the two left a change out.
- **An entry that says neither** leaves the run held to the machine's list alone.
- **A build reads neither**, as it reads no list.

## What no list allows

Each of these refuses the run, whatever the list holds:

- **A handler that would fire.** An `on_change` that a change fires, and one an earlier apply left owed.
- **An atom that cannot be probed**: one that waits on an earlier change of the run, as an item whose probe starts a program an earlier item installs.
- **A `command` item.** Its probe runs the plan's own `is_installed`, so the run is refused before any probe, and a preview of it sends no change set.
- **A change at the list's own file or at a directory above it**, by an item of any type and at any aspect: `/etc/lusid/list.toml`, `/etc/lusid`, `/etc` and `/`.

So a description with a `command` item, a handler that fires or an item that waits on an earlier one cannot be applied to a listed machine.

## The refusal

A refused run ends as failed with the kind `off-the-list`, and lusid exits `5`. The message names each thing off the list, never cut. A fresh preview mends nothing: change the description, the machine's list, or the entry's `kinds` where they are what the run was held to.

Under [`--json`](./cli.md#--json) the final event's error has the kind `OffTheList`. Its `check` says which check refused the run: `Whole`, the whole change set's, with nothing removed and no operation run, `Removals`, the removals' as an apply read them again, with nothing removed, or `Epoch`, with the epoch under `resource_epoch`, counted from `0`. Its `off` holds one entry for each thing:

| Entry | What |
| --- | --- |
| `Change` | The atom of `key` would change as `kind`, and the list holds no such kind. |
| `Removal` | The thing of `key`, which the description stopped naming, would be removed. |
| `Taken` | The change at `by` takes the thing of `key`, which the list does not hold as `removed`. |
| `Handlers` | The `on_change` of `item` would fire, for `atoms`. |
| `Unknown` | The atom of `key` cannot be probed until `waits_on` is applied. With an empty `waits_on`, its probe failed. |
| `Command` | The atom of `key` is a `command` item's. |
| `ListFile` | A change at `key`, the list's own file or a directory above it. |

A probe that failed ends the run as it does on any machine, ahead of a change off the list.

## What a list does not hold

- **It is no defense against the sender**, unless the machine is a [strict box](../guides/listed-machine.md#a-strict-box). On any other machine the worker that reads the list is one the sender stages, and a sender who stages another worker gets past it. The list holds a run of lusid's own worker to what the machine takes. A strict box starts its own worker, from its image, whatever the sender asks for, so there the sender has no other worker to stage.
- **Deleting the file unlists the machine**, with no word from lusid, unless the run's entry says [`listed = true`](#what-the-machines-entry-says). That word is the sender's: a run of an entry without it takes every change.
- **The entry's `listed` and `kinds` are the sender's words**, on a strict box too. They stop a mistake, and whoever takes them out of `lusid.toml` is held to the machine's list alone.
- **Nothing holds the file to an owner or a mode.**
- **A path is compared as written.** A change that reaches the list's file through a link, or by a path with `..` in it, is not seen as one at the list.
- **`lusid check` reads no list.** A list that is no list is found by the machine's first run, which is refused.
- **A test or a run on your own machine reads that machine's list**, where it has one.

## See also

- [A listed machine](../guides/listed-machine.md) - writing a list into an image, and what to do when a run is refused.
- [Resources](./resources.md#keys) - how a key is written, and each type's aspects.
- [CLI](./cli.md#exit-codes) - the exit codes.
