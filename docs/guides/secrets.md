# Secrets

lusid's secrets system is age-encrypted, agenix-style: ciphertext lives in your repo, your SSH key decrypts it at apply time, and plaintext only reaches the target's filesystem through `@resource/secret`'s atomic write.

This page is a practical guide. For the full threat model, schema rules, and CLI reference, see the [secrets crate README](../../secrets/README.md).

## Setup

### 1. Use your existing SSH key

lusid uses `~/.ssh/id_ed25519` to decrypt project secrets. If you don't have one yet:

```sh
ssh-keygen -t ed25519
```

There is no separate lusid-managed key. The same private key authenticates your SSH sessions and decrypts your project secrets.

To override the default, pass `--identity <path>` or set `LUSID_IDENTITY`.

### 2. Declare yourself as an operator

Get your public key:

```sh
cat ~/.ssh/id_ed25519.pub
```

Create `secrets/lusid-secrets.toml` at your project root:

```toml
[operators]
mikey = "ssh-ed25519 AAAA... mikey@laptop"    # paste the line above

[machines]
# Add per-machine entries when you have remote targets.

[groups]
# Optional machine groups, referenced as @name in `[files].recipients`.

[files]
# Each *.age file gets an entry here.
```

The alias (`mikey`) is whatever you want to call yourself.

### 3. Add a machine recipient (optional)

For a machine reached over SSH (an entry with a `remote`), list the target's SSH host key:

```toml
[machines]
web-a = "ssh-ed25519 AAAA..."   # /etc/ssh/ssh_host_ed25519_key.pub on the target
```

Get the pubkey from the target: `cat /etc/ssh/ssh_host_ed25519_key.pub`.

On apply, lusid reads the matching **private** key at `/etc/ssh/ssh_host_ed25519_key` on the target to decrypt. That file is root-only, so an apply over SSH with a non-root SSH user needs passwordless sudo - see [apply modes](./apply-modes.md#remote).

### 4. Create a secret

```sh
lusid secrets edit api_token
```

Opens `$EDITOR` on a mode-`0600` tmpfile in `$XDG_RUNTIME_DIR`. Save and quit - lusid re-encrypts and writes `secrets/api_token.age`. The tmpfile is scrubbed even if your editor crashes.

You also need a `[files]` entry naming the recipients:

```toml
[files]
"api_token" = { recipients = ["web-a"] }
```

You (operator `mikey`) are an implicit recipient on every file. The `recipients` list is for *additional* recipients - machines that should be able to decrypt this on apply.

## Use in a plan

```yaml
- module: "@resource/secret"
  id: "api-token"
  params:
    name: "api_token"           # → secrets/api_token.age
    path: "/etc/myapp/token"    # where plaintext lands
    mode: 0o600                 # optional; default 0o600
    user: "myapp"               # optional
    group: "myapp"              # optional
```

That's it. On apply, lusid decrypts `secrets/api_token.age`, writes the plaintext to `/etc/myapp/token` atomically with mode `0o600`, and zeroes the in-memory plaintext.

## Where plaintext lives

- **In your repo:** never. `secrets/` is ciphertext only, but for a file you keep there as it is.
- **On the operator's filesystem:** never (except briefly via `lusid secrets edit`).
- **On the wire to dev/remote targets:** never. Bundles are re-encrypted to the destination's key alone before being SFTP'd.
- **Staged on a dev or a remote target:** as ciphertext, for one run. lusid puts the re-encrypted bundles in a directory of that run's own ([the CLI reference](../reference/cli.md#what-a-run-in-a-dev-vm-or-over-ssh-is-staged) says where), and in a dev VM the VM's own key beside them, which reads them. That holds for a dev VM that mounts the project too: the run reads the project in the mount, and its secrets in that directory.
  - The run's worker removes that directory at the run's end, however the run ended, with lusid there or not. lusid removes nothing of a run's.
  - A run that was killed removes nothing, and the next run to start on the machine removes what was staged for it.
  - A start that failed before its worker began removes its own directory. Where lusid was ended in the middle of a start, by a signal too, the directory is removed once lusid's connection to the machine has closed, the ciphertext with it. Where what held the directory on the machine was killed too, the next run to start there removes it.
  - What an earlier lusid staged was not for one run, and no run removes it: its `secrets`, and in the home of a dev VM's user the VM's private key, `identity`, beside them, which reads them. It stays until a person removes it ([lusid's README](../../lusid/README.md#reaching-a-machine) says where).
- **In a dev VM that mounts the project:** as ciphertext. The dev VM of an entry with no `remote` mounts the whole project, read-only, so its guest reads every file there, the sealed files of `secrets/` among them, which it cannot open. Your identity opens them, so it must lie outside the project: `--dev` is refused by name where it lies inside ([the CLI reference](../reference/cli.md#--dev)).
- **On the target:** at the `path` you declared, with the mode you set (default `0o600`).
- **A digest of it, on the target:** the SHA-256 and the length of each secret file lusid wrote, in `/var/lib/lusid/sets/<name>.secrets`, beside the machine's [managed set](../reference/lusid-toml.md). The file is root's, at mode `0600`: a guess at a short secret can be checked against its digest, so no other user reads it, and neither the set, a stream, a change set nor a record holds it. lusid keeps it to delete the file of a secret you drop from a plan only where that file is still the secret lusid wrote ([A type's undo](../reference/resources.md#a-types-undo)). It goes when the secret's file is removed or dropped from the set.
- **In RAM during apply:** wrapped in a zeroising container, lifespan = one atomic write.
- **The password `sudo` asks a run for** is no secret of the project's, and is held as one all the same. It is in no event, so in no record of a run, and in no line of the worker's log, at any level: no line a front end writes to a run is logged. The worker hands it to the one `sudo` that asked, on that `sudo`'s stdin, and never puts it on a command line, in the environment or in a file. It then holds the password `sudo` took until the run ends, in a zeroizing container of its own, and gives it to the helper of each later `sudo` of the run that asks, over a socket, and it is written to no file: a `sudo` whose grant has run out, and the `sudo` an AUR build starts. Who can ask, for as long as the run goes:
  - **What the run itself started can.** Whatever an AUR build runs is among it, and is handed where to ask.
  - **No other user can, and another program that runs as you is given nothing** where it only asks as the helper does. The run answers a program only where it runs as you and the run started it, which it tells one of two ways:
    - **By its session**, in a run on your own machine: the worker makes a session for itself as it starts, and a program is in a session only by being started in it. A program the run started that left for a session of its own, as one started under `setsid`, is given nothing.
    - **By its parents**, in a run whose worker could make no session, as in a dev VM whose login has a password: the run reads the program's parents up to its worker. This way is looser and stricter at once. Two kinds of program that run as you pass for the run's own: one that the login's shell started before it became the worker, as from a startup file that leaves a job behind, and one that enters a namespace of processes the run made and lets its own parent end. A helper of the run's whose parent has ended is given nothing, and neither is any helper where the machine hides other users' processes, as under `hidepid`.
  - **A sandboxed app or a container cannot reach the socket at all**, unless it was handed the directory the socket lies in. On Linux that is lusid's runtime directory, `$XDG_RUNTIME_DIR/lusid`, which is outside your home and outside `/tmp`. On macOS it is your own directory for temporary files.
  - **What is not shut out.** A program that runs as you can still read the worker's memory where the machine lets one process of a user trace another, as Debian's kernel does, and the password as it passes to `sudo`, from what the helper holds open. On a Mac, and on Linux before 6.5, a program that asks and ends at once can be taken for a process of the run that is given the same process id before the run has looked.

  [A step that needs root](../reference/cli.md#a-step-that-needs-root) has the rest. From the ask on the worker's limit on a core dump's size is 0, so a worker that crashes leaves none, unless the system pipes its cores to a program that ignores the limit. In RAM, the worker zeroes the buffers it reads the line through and the line it writes for `sudo`, as far as it holds them: a buffer that grew, and what the JSON reader copied for a password with an escape in it, are freed as they are, and so is the buffer a reading worker takes the line from its stdin through. One more copy stays for the rest of the run, in a zeroizing container: the run's redactor holds it, so a command that prints the password shows `<redacted>` on the stream, as it does for a secret sealed in `secrets/`. A wrong password that a run was given, which `sudo` asks for again, is held the same way, the redactor included: a mistyped password is often a letter from the real one. So a mistyped password of a letter or two has that text shown as `<redacted>` wherever a command of the run prints it, as any secret that short has.
- **The same password in `lusid`'s own memory**, where you type it in the TUI's box: in a zeroizing buffer that never grows, and in the one line `lusid` writes to the run, each zeroed as it is dropped. The screen draws a mark for each character and no character, and the password is in no line `lusid` logs and in no error. `lusid apply` on a terminal holds what you typed a little longer, from the preview's box to the apply's ask, and zeroes it once it has answered that ask, as the preview's screen is left where no apply follows, or as the apply's screen is left where the apply asked nothing. Not zeroed: each key as the terminal's reader hands it to the screen, a character at a time, and the buffers the line grew through as it was built, which are freed as they are. To a dev VM and over SSH the line also passes through the SSH library, which copies each write and zeroes no copy.
- **In the record of a run:** only where the run's stream holds it. The worker keeps every run's stream in a file on the machine it runs on, which only the user it ran as can read ([the CLI reference](../reference/cli.md#the-record-of-a-run) says where). A record is no more redacted than the stream:
  - A `@resource/secret` never puts its plaintext on the stream, so none of it is in a record.
  - What the stream holds of a secret file's content is its length, and nothing worked out from its bytes: no hash of it. So nobody who reads a stream, a record or a change set can check a guess at a short secret against it. The same holds for the file as the machine has it before a write.
    - A diff shows such a file's content as `<redacted: 7 bytes>`, on each side that holds one: a file that is not there yet is `(no file)`. A secret that changed is shown as a change, and one that did not as none: the worker tells them apart by the bytes themselves, on the machine.
    - A secret that changed to another of its length reads the same on both sides. So the change set of a preview says the same of both. An apply held to it writes a secret that was sealed again at that length since the preview, as approved. Where the preview found the file on the machine to differ from the secret, the apply also replaces a file that has changed since to other bytes of that length. Where the file's answer was a prediction, and something the run does before the write can write a file, it replaces the file whatever it has changed to: such a [predicted write](../reference/cli.md#--change-set-file) is held to what it leaves.
    - The length is given away. A `stat` of the file gives it too.
  - A file a plan sources from under the secrets directory is on the stream as its length alone too, by every way in: on this machine, in a dev VM, over SSH and inside a root. A run that is staged the project, over SSH or in the dev VM of an entry with a `remote`, stages a copy of that file in the run's own directory, as it is in the project, which the worker removes with the directory. The dev VM of an entry with no `remote` mounts the project, and the guest reads the file there. A run inside a root stages it on the run's own `/run`, which is gone with the run.
  - The output of an operation, such as a command a plan runs, is on the stream with every secret of the run replaced by `<redacted>`: every secret sealed in `secrets/` that the run decrypts.
    - A secret is replaced however short, so a secret of one byte blanks that byte wherever a command prints it.
    - A secret is looked for without the line ends it starts and ends with. An editor ends a file with a newline, and a command prints the secret without it, as in `password=<secret>;`.
    - No cut of the output hides a secret. A secret of two lines or more is replaced whole, and so is one that lies across the place a long line is cut by length. Secrets that overlap or stand side by side are replaced together.
    - A line whose last bytes may be the start of a secret of two lines or more reaches the stream late, and whole: once what the command prints next says whether it was one, or at the output's end. For a run that decrypts a JSON credential written over several lines, that is every line a command ends in `{`, which waits for the line after it.
    - What is still not replaced: a secret printed in another form than its own, as base64, URL-encoded, escaped in JSON, indented, or with `\r\n` where it has `\n`; a secret printed half on stdout and half on stderr; a file kept as it is under the secrets directory, which is no secret the run decrypts; and a credential lusid does not manage. Keeping those out of what a command prints is yours, as the plan's author: whatever a command prints of them is in the record, and in what an agent reads of it.
  - The stream holds a bounded part of what an operation prints: its start, and its end where it printed more ([the CLI reference](../reference/cli.md#the-record-of-a-run)). What it leaves out is in no record.
  - An error's message is on the stream with every secret of the run replaced by `<redacted>` too: the final event's, a failed operation's and a failed atom's. A message can hold what a command lusid itself ran wrote on its stderr, as a probe's `stat` or `git` does. It is redacted as an operation's output is, and what that leaves in the clear it leaves here. The worker's log on its stderr holds a failed run's error with the same message, and is not redacted otherwise.
  - The stream's version says which redaction wrote a record. A stream of version 30 or later is redacted as above. An older one holds a secret under 8 bytes, a secret a line end cut and a secret printed without its own last newline as they were printed, and lusid refuses to read it, by its version. A stream of version 34 or older holds the SHA-256 of a secret file's content beside its length, which checks a guess at a short secret, and is refused the same way: remove such a record where the secret is short and still in use. A stream of version 36 or older from a run that managed a project of the former `@resource/podman-compose` may hold a hash of the project's env file, or what `podman-compose` printed of it in the clear: remove such a record.
  - Anything else a plan holds is on the stream as it is: a file's content, a command's text, the params. So a secret you put there is in the record.
- **In what an agent reads of a run:** what the record holds, and no more. So an agent reads no secret the stream replaced, and whatever the stream did not replace.
  - [`operation_output`](../reference/cli.md#operation_output) returns what an operation printed, as the record holds it: a secret the run decrypted reads as `<redacted>` there wherever a command printed it in its own form, and the tool redacts nothing a second time. It returns both outputs side by side, so a secret printed half on each reads whole. So what the stream's redaction does not replace, listed above, is in a result where a command printed it, and from there in the agent's context, which leaves the machine. A credential lusid does not manage is yours to keep out of what a command prints.
  - A record of a stream of another version is refused, so no tool returns the output of a record from before the stream replaced every secret whole.
  - [`run_events`](../reference/cli.md#tools) returns a run's events, and counts what an operation printed without returning a byte of it.
  - A result holds the rest of the stream as text: a change, a command's text and an error's message, which is redacted as the record holds it.
  - An agent with a shell on the machine reads the record itself, as a person does, and so whatever the record holds.

Prefer a `/run/...` path when the consumer doesn't need plaintext to survive reboots - `/run` is tmpfs on every distro lusid targets, so the bytes never touch disk and never end up in backups.

## CLI reference

See [`secrets <subcommand>`](../reference/cli.md#secrets-subcommand) in the CLI reference for every subcommand.

## Drift behaviour

When the recipient set changes (you add an operator, replace a machine's SSH key, etc.), existing `*.age` files don't update themselves. `lusid secrets check` flags every file that drifts; `rekey` rewrites them.

**Removing an operator doesn't revoke their access to existing ciphertexts** - their key material is still in the header. Always `rekey` after removing someone you actually want to lock out.

## Threat model - short version

`@resource/secret` defends against:

- Same-host non-root processes (mode `0o600` by default).
- Reading the repo without an identity (it's all ciphertext).
- Wire interception during an apply in a dev VM or over SSH.

It does **not** defend against:

- Root on the target.
- Stolen disks / removed SD cards (use full-disk encryption, or write to a tmpfs path).
- Backups copying plaintext (exclude the path, or use tmpfs).
- Your SSH private key (`~/.ssh/id_ed25519`) leaking - it decrypts every project secret you have access to, in addition to the SSH access it already grants. Standard SSH-key hygiene applies.

See the [secrets crate README](../../secrets/README.md) for the full threat model and invariants.

## ⚠️ Don't put secrets in `params`

CLI `--params` JSON ends up in `/proc/<pid>/cmdline` of `lusid-apply`, visible to any UID on the target via `ps`. **Don't put secret values in `lusid.toml`'s `params`** - only in `secrets/*.age`, referenced by name from `@resource/secret`.
