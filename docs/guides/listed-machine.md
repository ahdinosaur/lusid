# A listed machine

Hold a machine to the kinds of change you mean it to take: write its list into its image, say in its entry that it is listed, and know what a refusal names. [The list's reference](../reference/list.md) has the format and every rule.

A list stops a mistake. It does not stop whoever starts the run, unless the machine is [a strict box](#a-strict-box): see [What a list is not](#what-a-list-is-not).

## The steps, for an image

```sh
# 1. Write the list as a file of the project, beside the plan: files/list.toml.

# 2. Have the plan write it into the image, with a `file` item
#    whose path is /etc/lusid/list.toml.

# 3. Say in the machine's entry in lusid.toml that it is listed:
#      listed = true

# 4. Build the image. A build reads no list, so it writes this one.
sudo lusid --config ./lusid.toml apply web --root /mnt/image --yes

# 5. Commit lusid.toml, the plan and files/list.toml.
```

[Building an image](./building-an-image.md) has the rest of a build.

## Writing the list

The list is one file on the machine, `/etc/lusid/list.toml`. It holds one `[[kind]]` for each kind of change the machine takes:

```toml
version = 1

[[kind]]
key = "file:/etc/caddy/Caddyfile"
change = "modified"

[[kind]]
key = "file.mode:/etc/caddy/Caddyfile"
change = "modified"
```

- **Take each key from a preview.** A preview shows each change with its key and one of `added`, `removed` and `modified`. Write those two words down as they stand. A key is written out whole: a list holds no pattern.
- **List each aspect.** A file's content, its mode, its user and its group are four keys.
- **A list with no kind allows no change.** The machine then takes a run that changes nothing, and no other.

## Getting it onto the machine

The description writes the list, as it writes any file:

```yaml
- module: "@resource/file"
  id: "list"
  params:
    state: "sourced"
    source: "./files/list.toml"
    path: "/etc/lusid/list.toml"
```

- **A build writes it.** A run into a root reads no list and applies the whole description, this file among it.
- **A booted machine with no list takes it once**, by a run of an entry with no `listed` and no `kinds`. The first apply that writes the file makes the machine listed. An entry with `kinds` cannot take the list there: its run is held to the `kinds`, and no list allows a change at the list's file.
- **From then on no run of lusid's changes the list.** A change at the list's own file, or at `/etc/lusid`, `/etc` or `/`, refuses the run, whatever the list holds. A new image changes the list, or a hand.
- **So the item stays in the description and finds nothing to do** on the listed machine, as long as the file there is the one the description holds. Edit the file in the project and the next live run is refused, by the list's own key: build a new image.

## Saying the machine is listed

A machine with no file at `/etc/lusid/list.toml` is not listed, and takes every change. So a box whose list went missing, by a hand or by an image built without it, would take everything, with no word from lusid. The entry's `listed` closes that:

```toml
[machines.web]
# ...
listed = true
```

- A run of this entry that finds no list on the machine is refused by name, before anything is probed.
- Leave it out of an entry whose machine has no list yet, as the entry you take the first list to a booted machine with. Leave `kinds` out of that entry too.
- It turns nothing off. `listed = false` is the same as no `listed`: where the machine holds a list, the run is held to it.

## Narrowing the list for one entry

An entry may take fewer kinds than its machine does. Two entries of one machine then give two lists of kinds: one for a routine change, and one that takes all the machine's list allows.

```toml
[machines.web-config]
# ...
listed = true
kinds = [
  { key = "file:/etc/caddy/Caddyfile", change = "modified" },
]
```

- **A run is held to the kinds both hold**: the machine's list and the entry's `kinds`.
- **It only narrows.** A kind the entry names and the machine's list does not is still refused.
- **`kinds = []` takes no change.**
- **On a machine with no list, the run is held to the entry's `kinds` alone.** Say `listed = true` beside them to have such a machine refused.

[`lusid.toml`](../reference/lusid-toml.md#listed-and-kinds) has both keys.

## When a run is refused

A refusal changes nothing, unless it says an epoch was found off the list: the epochs before that one stay applied. A fresh preview mends none of these.

| The refusal | What it means | The roads out |
| --- | --- | --- |
| `<key> would be added`, `removed` or `modified` | The description holds a change the list does not, or the entry's `kinds` do not. The message says which the run was held to. | Take the change out of the description. Or add the kind: to the entry's `kinds`, or to the machine's list, by a new image. |
| `<key> would be removed with the change at <key>` | A removal takes a second thing with it, as a package that needs the removed one. | List the second key as `removed` too. Or keep the first. |
| `the on_change of <item> would fire` | No list allows a handler. | Take the `on_change` out for this machine, or apply the change by a new image. |
| `<key> cannot be probed until <key> is applied` | No list allows an item that waits on another. | Build the earlier item into the image. |
| `<key> is a command` | No list allows a `command` item: its probe runs the plan's own words. | Take it out for this machine, or build it into the image. |
| `<key> is the list's own file or a directory above it` | No run changes the list. | Build a new image. |
| `the machine holds no list at /etc/lusid/list.toml` | The entry says `listed = true`, and the list is gone. | Find out why before anything else. Then put the list back, by a new image. |
| `the machine's list ... is no list` | The file does not read as a list. Every run is refused. | Mend the file, by a new image or by hand. |

Lusid exits `5` for a run that holds what the list does not allow, and `2` for a list that is missing or does not read. [The refusal](../reference/list.md#the-refusal) has what `--json` gives.

## What no list allows

Whatever the list holds, a listed machine refuses:

- a handler that would fire, an `on_change`
- an item that cannot be probed until an earlier one is applied
- a `command` item
- a change at the list's own file or a directory above it

So keep a listed machine's live changes to plain things: a file, a package, a unit. Everything else goes into its image.

## A strict box

A listed machine holds a run of lusid's own worker. Whoever holds the machine's SSH key can still start anything else there. A strict box closes that: its sshd allows the key one command, the box's own worker, and that worker takes the plan over the session and holds it to the box's list.

```sh
# 1. In the box's image: the worker, the list, and the key's one command.
#    /usr/local/bin/lusid-apply          the worker, of your lusid's version
#    /etc/lusid/list.toml                the list
#    /root/.ssh/authorized_keys:
#      command="/usr/local/bin/lusid-apply --session",restrict ssh-ed25519 AAAA... you

# 2. In the machine's entry in lusid.toml:
#      listed = true
#      remote = { host = "web-a.example.com", strict = true }

# 3. Preview and apply as for any machine.
lusid --config ./lusid.toml preview web
```

**What the box's image holds:**

- **The worker**, `lusid-apply`, at a path only root can write. It must be of your lusid's version of the stream: the box's worker says its version first, and lusid refuses a box of another, with both numbers, and sends it nothing. So a box made from an image is reached by the lusid that made the image, or by one of the same version.
- **The list**, at `/etc/lusid/list.toml`, as for any [listed machine](#the-steps-for-an-image).
- **The forced command, for the key that reaches the box.** In the login's `authorized_keys`, before the key: `command="/usr/local/bin/lusid-apply --session",restrict`. sshd then starts that command whatever the key's holder asks for, a shell, another command or SFTP, and `restrict` turns off forwarding and the terminal (`sshd(8)`, "AUTHORIZED_KEYS FILE FORMAT"). A `ForceCommand` under a `Match` in `sshd_config` does the same for every key the `Match` takes.
  - Write nothing after `--session`. The command line is the box's own, and no word of a sender's reaches it.
  - Every key that reaches the box must be held so. A second key with no `command` opens a shell.
- **Who the worker runs as** is the box's to say, in its forced command: the login the key is under, where the command is the worker alone, as above. The worker needs root for what a plan changes and to read the host key that opens the secrets, so the login is root, with `PermitRootLogin prohibit-password` or `forced-commands-only`.
- **`/run/lusid`** is where a session's files land, in memory. Root's worker makes it. For a worker that is not root the image makes it at each boot, as that user's alone, with the mode 0700.
- **No variable for the worker from a sender.** The worker reads `LUSID_SESSIONS_DIR` and `LUSID_APPLY_HOLD` from its environment, which are doors for tests, and where its records lie from `XDG_STATE_HOME`. sshd hands on a variable only where `AcceptEnv` names it, and Debian's names `LANG`, `LC_*`, `COLORTERM` and `NO_COLOR` alone. Name no `LUSID_*` and no `XDG_*` there.

**What the entry says:** `strict = true` in its [`remote`](../reference/lusid-toml.md#remote). lusid then stages nothing on the box and opens no shell there: `preview`, `apply`, `runs` and the MCP tools each go through the one command, and `lusid ssh` is refused. An entry that leaves the key out is refused by the box, by name, and the refusal says to add it.

**What a strict box costs:**

- A run's files are held in the box's memory until the run ends. A project larger than the box's `/run` is not applied.
- A `linked` item is refused, as over SSH.
- Nothing but lusid reaches the box by that key: no shell, and no copy of a file. Keep another road to it for repairs, such as a console.
- Updating lusid means a new image, since the two versions must match.

**What a strict box does not stop:**

- A strict box with no list takes every change. Being strict says which worker runs, and the list says what it takes: write `listed = true` in the entry, so that a box whose list went missing is refused.
- A holder of the key can start runs, each held to the list, and can fill the box's `/run` for as long as its sessions last.
- A preview runs the plan's probes as the worker's user. A listed box refuses a `command` item, whose probe runs the plan's own words.
- Nothing here ends a session that goes quiet.

## What a list is not

- **It is no defense against the sender, on a machine that is not strict.** The worker that reads the list is one the sender stages on the machine. A sender who stages another worker gets past the list, and so does one who tells the worker its machine is not booted. The list holds a run of lusid's own worker, started as lusid starts it. [A strict box](#a-strict-box) starts its own worker, and has no word for a machine that is not booted.
- **The entry's `listed` and `kinds` are the sender's words.** A sender who takes them out of `lusid.toml` is held to the machine's list alone, and to nothing where the list is gone.
- **Nothing holds the file to an owner or a mode**, and whoever can write `/etc/lusid` can change it.

[What a list does not hold](../reference/list.md#what-a-list-does-not-hold) has the rest.
